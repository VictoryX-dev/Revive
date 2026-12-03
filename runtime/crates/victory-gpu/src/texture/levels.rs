//! Which subresources of a title texture the card wrote by a copy or a
//! resolve, decided at the submission of the list that wrote them
//! (`VICTORY_CARD_LEVELS`: `1`, the default; `2`; `3`; `0`: as before).
//!
//! What a copy writes is on the host copy only: title memory keeps what it
//! had, so an upload from it over those subresources undoes the copy. Before,
//! a copy marked the whole texture when it was recorded
//! ([`super::host_written`]), and only an upload asked for after that was
//! left out ([`super::upload_from`]). An upload a list had asked for before
//! the copy was recorded still ran at that list's submission, after the copy
//! if the copy's list went first.
//!
//! Now each list keeps the subresources its copies and resolves write
//! ([`crate::host::HostList::card_wrote`]), and they become the card's when
//! the list is submitted, after its own uploads were decided (those run
//! before it, on its prelude: [`publish`]). An upload decided after that
//! ([`super::PreludeUpload::finish_refresh`]):
//!
//! - `1`: is left out whole once any subresource of the texture is the
//!   card's, as an upload asked for after the copy always was. The others are
//!   not brought up from title memory: where a copy does not write, title
//!   memory may be another texture's (`crate::list` `copy_texture_region`:
//!   specks on a forehead, an atlas over a face).
//! - `2`: leaves out the card's subresources and brings up the others from
//!   title memory ([`written`]): right where the title writes those levels
//!   itself, wrong where it never does. Until a gameplay A/B shows no
//!   foreign bytes it is not the default.
//! - `3`: as `1`, except a level the card did not write that the title
//!   showed it has put there: a view of it made after the texture's first
//!   view showed only levels above it ([`widened`]). That is how a title
//!   grows a texture on the card: the small levels copied from the one it
//!   had, the large ones streamed into title memory, and its view written
//!   again with them when they are there (the reload). A bake target or a
//!   texture the title only copies into is viewed whole from its first
//!   view, so what title memory holds under it stays out, as at `1`.
//!
//! Once the card's, a subresource stays so until the title releases the
//! texture (as the whole texture did): title memory never held what the card
//! wrote there.
//!
//! Only plane 0 is uploaded, so subresources of other planes are kept and
//! never asked. The indices are those the copy gave the host, which are
//! those the uploads use; a host copy the card wrote is not replaced by one
//! of more levels (`crate::resource::want_level`), so they keep their meaning.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// `VICTORY_CARD_LEVELS`: `0` (off: the whole texture at the record, as
/// before), `1` (the default: the whole texture, at the submission), `2`
/// (subresource by subresource, at the submission), `3` (as `1`, but the
/// levels the title showed it put in its memory: [`widened`]).
#[inline]
pub(crate) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_CARD_LEVELS").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        // (Diagnostics builds only: the levels a title's view shows are
        // noted there alone, `notes_views`; a release build takes it as `1`.)
        Ok("3") if cfg!(feature = "diagnostics") => 3,
        Ok("3") => {
            tracing::warn!("VICTORY_CARD_LEVELS=3 is in diagnostics builds only: this build takes it as 1");
            1
        }
        _ => 1,
    })
}

/// Whether the levels a title's view shows are noted where it writes the
/// view (`crate::descriptor` `create_srv`, `resource::note_shown`): at
/// [`mode`] `3`, which decides by them, and at `1` in diagnostics builds,
/// for the count of levels left out although a view showed them
/// ([`PARTLY`], [`ASKED`]). Otherwise the view path pays one test of a
/// value read once: no call, no read of the texture. Not in release
/// builds, whose view path has neither note nor test (`3` is `1` there);
/// in their tests, false.
#[cfg(any(test, feature = "diagnostics"))]
#[inline(always)]
pub(crate) fn notes_views() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    // (0: not read yet; 1: no; 2: yes. One relaxed load in the steady state.)
    match NOTES.load(Relaxed) {
        1 => false,
        2 => true,
        _ => notes_views_first(),
    }
}

/// [`notes_views`]'s value, read once.
#[cfg(any(test, feature = "diagnostics"))]
static NOTES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// [`notes_views`] the first time: from [`mode`].
#[cfg(any(test, feature = "diagnostics"))]
#[cold]
#[inline(never)]
fn notes_views_first() -> bool {
    let on = match mode() {
        3 => true,
        1 => cfg!(feature = "diagnostics"),
        _ => false,
    };
    NOTES.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    on
}

/// Whether the card's writes are kept by submission ([`mode`] `1`, `2` or
/// `3`).
pub(crate) fn on() -> bool {
    mode() != 0
}

/// Subresources the card wrote: all of them, or a bit each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Levels {
    all: bool,
    bits: Vec<u64>,
}

impl Levels {
    /// Adds subresource `sub` (`None`: every one).
    fn add(&mut self, sub: Option<u32>) {
        let Some(sub) = sub else {
            self.all = true;
            self.bits = Vec::new();
            return;
        };
        if self.all {
            return;
        }
        let word = (sub / 64) as usize;
        if self.bits.len() <= word {
            self.bits.resize(word + 1, 0);
        }
        self.bits[word] |= 1 << (sub % 64);
    }

    /// Whether the card wrote subresource `sub`.
    pub(crate) fn has(&self, sub: u32) -> bool {
        self.all || self.bits.get((sub / 64) as usize).is_some_and(|w| w >> (sub % 64) & 1 != 0)
    }

    /// Every subresource.
    pub(crate) fn whole() -> Self {
        Self { all: true, bits: Vec::new() }
    }

    /// Whether it wrote every one of `subs`.
    pub(crate) fn all_of(&self, mut subs: std::ops::Range<u32>) -> bool {
        self.all || subs.all(|s| self.has(s))
    }

    /// Whether it wrote any of `subs`.
    pub(crate) fn any_of(&self, mut subs: std::ops::Range<u32>) -> bool {
        self.all || subs.any(|s| self.has(s))
    }
}

/// By title texture: the subresources the card wrote in lists submitted so
/// far, and how many subresources its plane 0 has (0: not known).
static WRITTEN: Mutex<Option<HashMap<usize, (Levels, u32)>>> = Mutex::new(None);

/// The subresources of plane 0 of `resource`'s host copy.
fn plane_subresources(resource: usize) -> u32 {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let Some(texture) = crate::resource::host_resource(resource as crate::object::This) else {
        return 0;
    };
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize) };
    u32::from(d.MipLevels) * layers
}

/// Adds `writes` (title texture, subresource or `None` for all) to the
/// card's: at the submission of the list that recorded them, once its own
/// uploads were decided.
pub(crate) fn publish(writes: &[(usize, Option<u32>)]) {
    if writes.is_empty() {
        return;
    }
    // Asked before the table is locked (the host copy's lock).
    let counts: Vec<u32> = writes.iter().map(|&(resource, sub)| if sub.is_some() { plane_subresources(resource) } else { 0 }).collect();
    let mut map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    for (&(resource, sub), &count) in writes.iter().zip(&counts) {
        insert(map, resource, sub, count);
    }
}

fn insert(map: &mut HashMap<usize, (Levels, u32)>, resource: usize, sub: Option<u32>, count: u32) {
    let (levels, known) = map.entry(resource).or_default();
    levels.add(sub);
    if count != 0 {
        *known = count;
    }
    // Every subresource of plane 0 written one by one: all of them, which
    // is what the record-time look asks ([`wholly`]).
    if !levels.all && *known != 0 && levels.all_of(0..*known) {
        levels.add(None);
    }
}

/// The card wrote `resource` whole, now, outside any list (an output a
/// producer recorded on the host's list, `crate::external`).
pub(crate) fn publish_now(resource: usize) {
    publish(&[(resource, None)]);
}

/// The subresources of `resource` the card wrote in lists submitted so far.
pub(crate) fn written(resource: usize) -> Option<Levels> {
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref()?.get(&resource).map(|(levels, _)| levels.clone())
}

/// Whether the card wrote any of `resource` in lists submitted so far
/// ([`written`] without its copy).
pub(crate) fn any(resource: usize) -> bool {
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref().is_some_and(|map| map.contains_key(&resource))
}

/// Whether the card wrote all of the subresources `subs` of `resource` in
/// lists submitted so far ([`written`] without its copy).
pub(crate) fn covers(resource: usize, subs: std::ops::Range<u32>) -> bool {
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref().and_then(|map| map.get(&resource)).is_some_and(|(levels, _)| levels.all_of(subs))
}

/// Whether the card wrote every subresource of `resource` in lists
/// submitted so far: no upload of it is asked for any more.
pub(crate) fn wholly(resource: usize) -> bool {
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref().and_then(|map| map.get(&resource)).is_some_and(|(levels, _)| levels.all)
}

/// The levels of title texture `resource` the title showed it has put in
/// its memory: those from the lowest level any view of it showed up to,
/// not including, the first level its first view showed (`None`: no view
/// showed more than the first did). A view of fewer levels says nothing.
pub(crate) fn widened(resource: usize) -> Option<(u32, u32)> {
    let (first, lowest) = crate::resource::shown_levels(resource as crate::object::This)?;
    (lowest < first).then_some((lowest, first))
}

/// Whether level `level` is in [`widened`]'s range `widened`.
fn shown_there(widened: Option<(u32, u32)>, level: u32) -> bool {
    widened.is_some_and(|(lowest, first)| lowest <= level && level < first)
}

/// Mode `3`: the subresources of `subs` of `resource`'s host copy left out
/// of an upload: those the card wrote in lists submitted so far, and those
/// of a level (`level_of`) the title did not show it put there
/// ([`widened`]). `None`: the card wrote none of the texture.
pub(crate) fn leaving(resource: usize, subs: std::ops::Range<u32>, level_of: impl Fn(u32) -> u32) -> Option<Levels> {
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let (card, _) = map.as_ref()?.get(&resource)?;
    if card.all {
        return Some(card.clone());
    }
    // (Read with its entry found and the lock held: [`forget`] takes it out
    // under this lock before the texture is freed. Not before: an upload
    // names a texture the title may have released since its record.)
    let widened = widened(resource);
    let mut left = card.clone();
    for sub in subs {
        if !card.has(sub) && !shown_there(widened, level_of(sub)) {
            left.add(Some(sub));
        }
    }
    Some(left)
}

/// Mode `3`: whether [`leaving`] leaves out all of `subs` (no copy made).
pub(crate) fn leaves_all(resource: usize, subs: std::ops::Range<u32>, level_of: impl Fn(u32) -> u32) -> bool {
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    // (As in [`leaving`]: the texture is read only with its entry found.)
    map.as_ref().and_then(|map| map.get(&resource)).is_some_and(|(card, _)| {
        card.all || {
            let widened = widened(resource);
            subs.clone().all(|sub| card.has(sub) || !shown_there(widened, level_of(sub)))
        }
    })
}

/// Since the start, uploads (or parts of them) of textures the card wrote
/// only in part, counted at their submission, once an upload, by what became of the subresources it did not write: left
/// out with no sign the title put their bytes in its memory ([`widened`]);
/// left out although it did (mode `1`); brought up from title memory with no
/// such sign (mode `2`, where what lies there may be another texture's).
/// On the card's line; nothing is counted at `0`.
pub(crate) static PARTLY: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Since the start, the same for uploads asked for while a list is recorded
/// and left out then ([`count_partly_asked`], once a list a texture): with
/// no view showing the title put levels in its memory, and with one (the
/// upload goes on, to be decided at the submission, at `3`; at `1` it is
/// left out). [`PARTLY`] counts uploads at their submission.
pub(crate) static ASKED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`PARTLY`] for an upload of `subs` of `resource` of which those in
/// `left` are left out (`None`: none; all of them: the whole upload),
/// whatever the mode. Not counted if the card wrote all of `subs`, or none.
pub(crate) fn count_partly(resource: usize, subs: std::ops::Range<u32>, left: Option<&Levels>, level_of: impl Fn(u32) -> u32) {
    use std::sync::atomic::Ordering::Relaxed;
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some((card, _)) = map.as_ref().and_then(|map| map.get(&resource)) else { return };
    if card.all_of(subs.clone()) {
        return;
    }
    // (As in [`leaving`]: the texture is read only with its entry found.)
    let widened = widened(resource);
    let (mut out_bare, mut out_shown, mut up_bare) = (false, false, false);
    for sub in subs.filter(|&sub| !card.has(sub)) {
        let shown = shown_there(widened, level_of(sub));
        match (left.is_some_and(|left| left.has(sub)), shown) {
            (true, false) => out_bare = true,
            (true, true) => out_shown = true,
            (false, false) => up_bare = true,
            (false, true) => {}
        }
    }
    for (n, on) in PARTLY.iter().zip([out_bare, out_shown, up_bare]) {
        n.fetch_add(u64::from(on), Relaxed);
    }
}

/// Now: the textures the card wrote only in part, and of them those a view
/// showed the title put levels in its memory ([`widened`]): what mode `3`
/// can act on, whether or not an upload of them came. On the card's line.
pub(crate) fn partly_now() -> [u64; 2] {
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let mut n = [0; 2];
    // (As in [`count_partly_asked`]: a texture is read with its entry found.)
    for (&resource, (card, _)) in map.iter().flatten() {
        if !card.all {
            n[0] += 1;
            n[1] += u64::from(widened(resource).is_some());
        }
    }
    n
}

/// [`ASKED`] for an upload of title texture `resource` left out when it
/// is asked for ([`super::upload_from`]: the card wrote it), once a list:
/// counted if the card wrote it only in part, by whether a view showed the
/// title put any level in its memory ([`widened`]).
pub(crate) fn count_partly_asked(resource: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if map.as_ref().and_then(|map| map.get(&resource)).is_some_and(|(card, _)| !card.all) {
        ASKED[usize::from(widened(resource).is_some())].fetch_add(1, Relaxed);
    }
}

/// The title released `resource`.
pub(crate) fn forget(resource: usize) {
    let mut map = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = map.as_mut() {
        map.remove(&resource);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Subresources past 64 and the whole texture; one by one they become
    /// "all" once every subresource of plane 0 is in; another plane's
    /// subresource is kept and changes nothing of plane 0.
    #[test]
    fn levels_by_subresource() {
        let mut map = HashMap::new();
        insert(&mut map, 1, Some(70), 72);
        insert(&mut map, 1, Some(3), 72);
        let (l, _) = &map[&1];
        assert!(l.has(70) && l.has(3) && !l.has(69) && !l.has(71) && !l.has(4) && !l.has(200));
        assert!(l.any_of(60..72) && !l.any_of(4..70) && !l.all_of(0..72) && l.all_of(70..71));
        // A depth texture's stencil plane (subresources from 72): not plane 0.
        insert(&mut map, 1, Some(100), 72);
        assert!(!map[&1].0.all);
        for sub in 0..72 {
            insert(&mut map, 1, Some(sub), 72);
        }
        assert!(map[&1].0.all, "every subresource of plane 0 one by one: all");
        insert(&mut map, 2, None, 0);
        assert!(map[&2].0.all && map[&2].0.has(5000) && map[&2].0.all_of(0..9));
        assert!(Levels::default().all_of(0..0) && !Levels::default().any_of(0..64));
    }

    /// What the bookkeeping costs (printed): the look an upload makes at its
    /// submission, for a texture the card never wrote and for one it wrote
    /// a level of; a copy's entry at its list's submission. Its own table.
    #[test]
    fn bookkeeping_cost() {
        const N: u32 = 200_000;
        let table: Mutex<Option<HashMap<usize, (Levels, u32)>>> = Mutex::new(Some(HashMap::new()));
        let look = |resource: usize| {
            let map = table.lock().unwrap();
            map.as_ref().unwrap().get(&resource).map(|(l, _)| l.clone())
        };
        {
            let mut map = table.lock().unwrap();
            let map = map.as_mut().unwrap();
            for r in 0..4096usize {
                insert(map, r << 12, Some(2), 9);
            }
        }
        let time = |f: &dyn Fn(u32)| {
            let started = std::time::Instant::now();
            for i in 0..N {
                f(i);
            }
            started.elapsed().as_nanos() as f64 / f64::from(N)
        };
        let absent = time(&|i| assert!(std::hint::black_box(look((i as usize) << 12 | 1)).is_none()));
        let present = time(&|i| {
            let l = std::hint::black_box(look(((i % 4096) as usize) << 12)).unwrap();
            assert!(l.any_of(0..9) && !l.all_of(0..9));
        });
        // Mode 1's question (`left_out`): a record or not, no copy of it.
        let presence = time(&|i| {
            let map = table.lock().unwrap();
            assert!(std::hint::black_box(map.as_ref().unwrap().contains_key(&(((i % 4096) as usize) << 12))));
        });
        let entry = time(&|i| {
            let mut map = table.lock().unwrap();
            insert(map.as_mut().unwrap(), ((i % 4096) as usize) << 12, Some(i % 9), 9);
        });
        eprintln!(
            "CARD_LEVELS cost per call (ns, 4096 textures written): an upload's look, not written {absent:.0}; written {present:.0}; written, presence only (mode 1) {presence:.0}; a copy's entry {entry:.0}"
        );
    }
}
