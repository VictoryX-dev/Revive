//! Diagnostics: the textures behind two picture faults, named where the
//! other lines only total them. Counts
//! only; nothing here changes what is drawn.
//!
//! - Texture views stages bind (the table and list entries a stage names,
//!   `crate::draw` `readable`) whose host texture lacks the bytes of a
//!   level inside the view's level range: for a texture of
//!   `crate::texevents`' registry, its levels from the one its last read
//!   found all there ([`bound`]); for a texture object whose host copy
//!   the title's events feed, whether pages were missing at its last fill.
//!   By texture, most bound first. Programs that pick textures by an
//!   index they compute read the heap without a bind: they are not seen
//!   here.
//! - Host slots made at once to show a registry texture while a list that
//!   may run before its first copy was unfinished (what the hold of
//!   `crate::texevents::hold` does not cover), by what the slot showed, and
//!   of them those a list of a submission not finished then had bound
//!   through a table entry ([`bind`], [`submitted`], [`in_flight`]): a
//!   draw that read the new texture before its copy.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// How a bound texture view stands. Registry textures: every viewed level's
/// bytes there at its last read; its first copy not drained at the bind
/// (its bytes read at the drain, which runs before the list); no read of
/// it ever had bytes (its uploads dropped); pages of a viewed level not
/// there at its last read (zeros shown). Texture objects the title's
/// events feed: fed; fed, with pages not there at its last fill.
pub(crate) const FULL: usize = 0;
pub(crate) const NOT_DRAINED: usize = 1;
pub(crate) const NEVER: usize = 2;
pub(crate) const MISSING: usize = 3;
pub(crate) const OBJ_FED: usize = 4;
pub(crate) const OBJ_MISSING: usize = 5;
/// A texture's first level with all bytes there at its last read
/// (`crate::texevents`' `present`): no read of it went into a copy yet.
pub(crate) const NEVER_READ: u32 = u32::MAX;
/// Its last read found not even the smallest level's bytes all there.
pub(crate) const NONE_THERE: u32 = u32::MAX - 1;

/// Not a kind of its own: a registry view whose first level is finer than
/// the host texture holds (the view is clamped to the levels held, so the
/// texture is drawn coarser than the title shows it).
const CLAMPED: usize = 6;
const KINDS: usize = 7;
const KIND_NAMES: [&str; KINDS] = [
    "all there",
    "first copy not drained",
    "no bytes ever copied",
    "pages of a viewed level not there at its read",
    "fed",
    "fed, pages not there at its last fill",
    "viewed finer than held",
];

/// Whether a bind of this kind names its texture in the line's table.
fn lacking(kind: usize) -> bool {
    matches!(kind, NEVER | MISSING | OBJ_MISSING)
}

/// A texture as the line names it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Tex {
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) width: u64,
    pub(crate) height: u32,
    pub(crate) slices: u32,
    pub(crate) mips: u32,
    pub(crate) format: u32,
    /// A registry texture (else a texture object).
    pub(crate) registry: bool,
}

/// What the binds of one texture found, since the last line.
#[derive(Default)]
struct Row {
    binds: [u64; KINDS],
    /// The last bind's viewed levels (first, end), the first level the
    /// host texture holds, and the first whose bytes were there (registry;
    /// [`NEVER_READ`], [`NONE_THERE`]).
    viewed: (u32, u32),
    held: u32,
    present: u32,
}

static BOUND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static ROWS: Mutex<Option<HashMap<Tex, Row>>> = Mutex::new(None);

/// A stage bound a view of `tex` (made only if it is named) of the title
/// levels `viewed` (first, end), found as `kind`; `clamped`: the view's
/// first level is finer than `held`, the first the host texture holds.
/// `present`: the first level whose bytes were all there at the texture's
/// last read (registry; [`NEVER_READ`], [`NONE_THERE`]; 0 for objects).
pub(crate) fn bound(kind: usize, clamped: bool, tex: impl FnOnce() -> Tex, viewed: (u32, u32), held: u32, present: u32) {
    BOUND[kind.min(KINDS - 1)].fetch_add(1, Relaxed);
    if clamped {
        BOUND[CLAMPED].fetch_add(1, Relaxed);
    }
    if !lacking(kind) && !clamped {
        return;
    }
    let tex = tex();
    let mut rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
    let row = rows.get_or_insert_with(HashMap::new).entry(tex).or_default();
    row.binds[kind.min(KINDS - 1)] += 1;
    if clamped {
        row.binds[CLAMPED] += 1;
    }
    (row.viewed, row.held, row.present) = (viewed, held, present);
}

/// What the slot showed when it was made at once from a registry record
/// while a list that may run before the new texture's copy was unfinished
/// (as `crate::texevents`' `SHOWED_` classes): the same texture, nothing,
/// a texture with the record copied into the slot, another texture, the
/// same texture at other levels in place, at another address (the last two
/// are held, not made at once).
const CLASSES: usize = 6;
const CLASS_NAMES: [&str; CLASSES] = [
    "the same texture",
    "nothing",
    "a texture, the record copied",
    "another texture",
    "the same texture at other levels in place",
    "at another address",
];
/// For a slot that showed nothing of the registry: whether the record is
/// the slot's own (the title's view slot a texture event wrote: a first
/// appearance, or the slot again after its texture was released) or a
/// record copied into it.
pub(crate) const BEFORE_OWN: u8 = 0;
pub(crate) const BEFORE_COPIED: u8 = 1;
const BEFORES: usize = 2;
const BEFORE_NAMES: [&str; BEFORES] = ["the slot's own record (an event's)", "a record copied into it"];

/// Since the last line: makings at once while exposed, by class, and of
/// them bound by a list in flight ([0], [1]); holds begun while exposed,
/// and of them bound in flight (the reads the hold kept on the old
/// texture); of "another texture", those whose view is the slot's old one
/// but for its address (the same description and first level: a fresh
/// range's swap-in or drop as the title writes it), and of those the ones
/// whose old texture is still in the registry (it could have stood in);
/// of "nothing", by what the slot was made from before.
static AT_ONCE: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];
static HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the holds begun so exposed, those of a slot whose old view is the new
/// one but for its address (a fresh range's swap-in), and of them bound in
/// flight.
static HELD_SAME_LEVELS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static MOVED: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
static NOTHING_BEFORE: [[AtomicU64; 2]; BEFORES] = [const { [const { AtomicU64::new(0) }; 2] }; BEFORES];
/// Since the start: makings at once bound in flight, for the first named.
static NAMED: AtomicU64 = AtomicU64::new(0);

/// A host slot was made at once (`held` false) or held (`held` true) from
/// a registry record while a list that may run before the new texture's
/// copy was unfinished. `class`: what it showed; `moved`: the slot's old
/// view is the new one but for its address, and (the value) its old
/// texture is still in the registry; `before`: for
/// "nothing", what it was made from before; `in_flight`: a list of a
/// submission not finished at the write bound the slot ([`in_flight`]).
/// The first 16 made at once and bound in flight are named (`name`).
pub(crate) fn exposed(class: usize, held: bool, moved: Option<bool>, before: u8, in_flight: bool, name: impl FnOnce() -> String) {
    let i = usize::from(in_flight);
    if held {
        HELD[0].fetch_add(1, Relaxed);
        HELD[1].fetch_add(i as u64, Relaxed);
        if moved.is_some() {
            HELD_SAME_LEVELS[0].fetch_add(1, Relaxed);
            HELD_SAME_LEVELS[1].fetch_add(i as u64, Relaxed);
        }
        return;
    }
    let class = class.min(CLASSES - 1);
    AT_ONCE[class][0].fetch_add(1, Relaxed);
    AT_ONCE[class][1].fetch_add(i as u64, Relaxed);
    if let Some(alive) = moved {
        MOVED[0][0].fetch_add(1, Relaxed);
        MOVED[0][1].fetch_add(i as u64, Relaxed);
        if alive {
            MOVED[1][0].fetch_add(1, Relaxed);
            MOVED[1][1].fetch_add(i as u64, Relaxed);
        }
    }
    if class == 1 {
        let b = usize::from(before).min(BEFORES - 1);
        NOTHING_BEFORE[b][0].fetch_add(1, Relaxed);
        NOTHING_BEFORE[b][1].fetch_add(i as u64, Relaxed);
    }
    if in_flight && NAMED.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            showed = CLASS_NAMES[class],
            texture = %name(),
            "texture events: a slot was made at once to show a texture whose copy had not run, and a list of a \
             submission not finished then had bound it (a draw read the texture before its bytes)"
        );
    }
}

/// By title slot (its record's handle): the last two submissions whose
/// lists bound it through a table entry, newest first.
static STAMPS: Mutex<Option<HashMap<u64, [u64; 2]>>> = Mutex::new(None);
/// By host list (its address): the title slots of texture views its
/// table entries bound since its reset.
static BINDS: Mutex<Option<HashMap<usize, Vec<u64>>>> = Mutex::new(None);

/// A draw of the list `list` bound the title slot `handle`, a texture
/// view, through a table entry: its host slot, which the list reads when it
/// runs. (A list entry is a slot of the list's own, made at the bind: a
/// later write to the title's slot does not reach it.)
pub(crate) fn bind(list: usize, handle: u64) {
    let mut binds = BINDS.lock().unwrap_or_else(|e| e.into_inner());
    let v = binds.get_or_insert_with(HashMap::new).entry(list).or_default();
    if v.last() != Some(&handle) {
        v.push(handle);
    }
}

/// The list `list` was reset: its binds are forgotten.
pub(crate) fn reset(list: usize) {
    if let Some(b) = BINDS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        b.remove(&list);
    }
}

/// The list `list` runs in submission `number`: the slots its table entries
/// bound are stamped with it.
pub(crate) fn submitted(list: usize, number: u64) {
    let handles = BINDS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|b| b.get(&list).cloned());
    let Some(handles) = handles.filter(|h| !h.is_empty()) else { return };
    let mut stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    let stamps = stamps.get_or_insert_with(HashMap::new);
    for h in handles {
        let s = stamps.entry(h).or_default();
        if s[0] != number {
            *s = [number, s[0]];
        }
    }
}

/// Whether a list of a submission after the last finished and before
/// `before` (the first submission whose lists the new texture's copy goes
/// ahead of) bound the title slot `handle`.
pub(crate) fn in_flight(handle: u64, before: u64) -> bool {
    let finished = crate::host::finished();
    let stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    stamps.as_ref().and_then(|s| s.get(&handle)).is_some_and(|s| s.iter().any(|&n| n > finished && n < before))
}

/// The three lines, per frame.
pub(crate) fn report(frames: f64) {
    let per = |n: u64| n as f64 / frames;
    let b = BOUND.each_ref().map(|n| n.swap(0, Relaxed));
    let mut rows: Vec<(Tex, Row)> =
        ROWS.lock().unwrap_or_else(|e| e.into_inner()).take().map(|r| r.into_iter().collect()).unwrap_or_default();
    let total = |r: &Row| r.binds.iter().sum::<u64>();
    rows.sort_unstable_by(|a, b| total(&b.1).cmp(&total(&a.1)).then_with(|| a.0.address.cmp(&b.0.address)));
    let level = |l: u32| match l {
        NEVER_READ => "(no read copied)".to_owned(),
        NONE_THERE => "none".to_owned(),
        l => l.to_string(),
    };
    let top: Vec<String> = rows
        .iter()
        .take(16)
        .map(|(t, r)| {
            let why: Vec<String> = (0..KINDS)
                .filter(|&k| r.binds[k] > 0 && (lacking(k) || k == CLAMPED))
                .map(|k| format!("{} {:.1}", KIND_NAMES[k], per(r.binds[k])))
                .collect();
            format!(
                "{} {:#x}+{:#x} {}x{}x{} format {} levels {}: viewed {}-{}, held from {}, bytes there from {}: {}",
                if t.registry { "placed" } else { "object" },
                t.address,
                t.bytes,
                t.width,
                t.height,
                t.slices,
                t.format,
                t.mips,
                r.viewed.0,
                r.viewed.1.saturating_sub(1),
                r.held,
                level(r.present),
                why.join(", "),
            )
        })
        .collect();
    tracing::debug!(
        "  texture views stages bound lacking levels, per frame (table and list entries a stage names; programs \
         that pick textures by index are not seen): registry textures with every viewed level's bytes there {:.1}, \
         their first copy not drained at the bind (it runs before the list) {:.1}; lacking the bytes of a viewed \
         level: no bytes ever copied (uploads dropped) {:.2}, pages of a viewed level not there at the last read \
         (zeros) {:.2}; viewed from a level finer than the host texture holds (clamped, drawn coarser) {:.2}; texture \
         objects fed by the title's events {:.1}, fed with pages not there at the last fill {:.2}; by texture, most \
         bound first ({} textures) [{}]",
        per(b[FULL]),
        per(b[NOT_DRAINED]),
        per(b[NEVER]),
        per(b[MISSING]),
        per(b[CLAMPED]),
        per(b[OBJ_FED]),
        per(b[OBJ_MISSING]),
        rows.len(),
        top.join("; "),
    );
    let two = |a: &[AtomicU64; 2]| {
        let [n, f] = a.each_ref().map(|n| n.swap(0, Relaxed));
        format!("{:.2} ({:.2})", per(n), per(f))
    };
    let at_once: Vec<String> = (0..CLASSES).map(|c| format!("{} {}", CLASS_NAMES[c], two(&AT_ONCE[c]))).collect();
    let before: Vec<String> = (0..BEFORES).map(|c| format!("{} {}", BEFORE_NAMES[c], two(&NOTHING_BEFORE[c]))).collect();
    tracing::debug!(
        "  texture events per frame, slots made at once to show a registry texture while a list that may run before \
         its copy was unfinished (what holds do not cover), and in brackets of them those a list of a submission not \
         finished at the write had bound through a table entry (a draw read the texture before its copy; \
         programs that pick by index are not seen), by what the slot showed: [{}]; of \"another texture\", the slot's \
         old view but for its address (same description and first level: a fresh range's swap-in, held now, so \
         0) {}, of them with the old texture still in the registry {}; of \"nothing\", by whose the record is: \
         [{}]; holds begun while so exposed {} (in brackets: reads the hold kept on the old texture), of them of \
         the slot's old view but for its address {}",
        at_once.join(", "),
        two(&MOVED[0]),
        two(&MOVED[1]),
        before.join(", "),
        two(&HELD),
        two(&HELD_SAME_LEVELS),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed as R;

    static LOCK: Mutex<()> = Mutex::new(());

    fn clear() {
        for a in &BOUND {
            a.store(0, R);
        }
        *ROWS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        for a in &AT_ONCE {
            for n in a {
                n.store(0, R);
            }
        }
        for a in &HELD {
            a.store(0, R);
        }
        for a in &HELD_SAME_LEVELS {
            a.store(0, R);
        }
        for a in &MOVED {
            for n in a {
                n.store(0, R);
            }
        }
        for a in &NOTHING_BEFORE {
            for n in a {
                n.store(0, R);
            }
        }
        NAMED.store(0, R);
        *STAMPS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *BINDS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn locked() -> std::sync::MutexGuard<'static, ()> {
        let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        g
    }

    fn tex(address: u64) -> Tex {
        Tex {
            address,
            bytes: 64,
            width: 4,
            height: 4,
            slices: 1,
            mips: 2,
            format: 28,
            registry: true,
        }
    }

    fn count(a: &AtomicU64) -> u64 {
        a.load(R)
    }

    #[test]
    fn lacking_names_only_the_lacking_kinds() {
        for kind in 0..KINDS {
            assert_eq!(
                lacking(kind),
                matches!(kind, NEVER | MISSING | OBJ_MISSING),
                "kind {kind}"
            );
        }
        assert!(!lacking(CLAMPED));
    }

    #[test]
    fn bound_counts_and_records_only_lacking_or_clamped_views() {
        let _g = locked();
        let t = tex(0x1000);
        bound(
            FULL,
            false,
            || panic!("a full view is not named"),
            (0, 2),
            0,
            0,
        );
        assert_eq!(count(&BOUND[FULL]), 1);
        assert!(ROWS.lock().unwrap_or_else(|e| e.into_inner()).is_none());

        bound(NEVER, false, || t, (1, 5), 0, 3);
        assert_eq!(count(&BOUND[NEVER]), 1);
        {
            let rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
            let row = rows
                .as_ref()
                .and_then(|r| r.get(&t))
                .expect("never-viewed texture named");
            assert_eq!(row.binds[NEVER], 1);
            assert_eq!(row.viewed, (1, 5));
            assert_eq!(row.held, 0);
            assert_eq!(row.present, 3);
        }

        bound(MISSING, false, || t, (0, 2), 1, NEVER_READ);
        {
            let rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
            let row = rows.as_ref().and_then(|r| r.get(&t)).expect("row");
            assert_eq!((row.binds[NEVER], row.binds[MISSING]), (1, 1));
            assert_eq!(row.viewed, (0, 2));
            assert_eq!(row.held, 1);
            assert_eq!(row.present, NEVER_READ);
        }

        let obj = tex(0x2000);
        bound(OBJ_FED, true, || obj, (0, 1), 0, 0);
        assert_eq!((count(&BOUND[OBJ_FED]), count(&BOUND[CLAMPED])), (1, 1));
        {
            let rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
            let row = rows
                .as_ref()
                .and_then(|r| r.get(&obj))
                .expect("clamped object named");
            assert_eq!((row.binds[OBJ_FED], row.binds[CLAMPED]), (1, 1));
        }

        let clamped_full = tex(0x3000);
        bound(FULL, true, || clamped_full, (0, 1), 0, 0);
        assert_eq!((count(&BOUND[FULL]), count(&BOUND[CLAMPED])), (2, 2));
        {
            let rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
            let row = rows
                .as_ref()
                .and_then(|r| r.get(&clamped_full))
                .expect("clamped full named");
            assert_eq!((row.binds[FULL], row.binds[CLAMPED]), (1, 1));
        }
    }

    #[test]
    fn exposed_sorts_at_once_holds_moved_and_nothing_by_class() {
        let _g = locked();
        exposed(1, false, None, BEFORE_COPIED, false, || {
            panic!("not in flight: no name")
        });
        assert_eq!((count(&AT_ONCE[1][0]), count(&AT_ONCE[1][1])), (1, 0));
        assert_eq!(
            (
                count(&NOTHING_BEFORE[BEFORE_COPIED as usize][0]),
                count(&NOTHING_BEFORE[BEFORE_COPIED as usize][1])
            ),
            (1, 0)
        );
        assert_eq!(count(&NAMED), 0);

        exposed(1, false, Some(true), BEFORE_OWN, true, || {
            String::from("tex")
        });
        assert_eq!((count(&AT_ONCE[1][0]), count(&AT_ONCE[1][1])), (2, 1));
        assert_eq!((count(&MOVED[0][0]), count(&MOVED[0][1])), (1, 1));
        assert_eq!((count(&MOVED[1][0]), count(&MOVED[1][1])), (1, 1));
        assert_eq!(
            (
                count(&NOTHING_BEFORE[BEFORE_OWN as usize][0]),
                count(&NOTHING_BEFORE[BEFORE_OWN as usize][1])
            ),
            (1, 1)
        );
        assert_eq!(count(&NAMED), 1);

        exposed(3, true, Some(false), 0, true, || {
            panic!("a hold is not named")
        });
        assert_eq!((count(&HELD[0]), count(&HELD[1])), (1, 1));
        assert_eq!(
            (count(&HELD_SAME_LEVELS[0]), count(&HELD_SAME_LEVELS[1])),
            (1, 1)
        );
        assert_eq!((count(&MOVED[0][0]), count(&MOVED[1][0])), (1, 1));
        assert_eq!(count(&AT_ONCE[3][0]), 0);

        exposed(2, true, None, 0, false, || panic!("a hold is not named"));
        assert_eq!((count(&HELD[0]), count(&HELD[1])), (2, 1));
        assert_eq!(
            (count(&HELD_SAME_LEVELS[0]), count(&HELD_SAME_LEVELS[1])),
            (1, 1)
        );

        exposed(99, false, None, 0, false, || {
            panic!("not in flight: no name")
        });
        assert_eq!(count(&AT_ONCE[CLASSES - 1][0]), 1);
        assert_eq!(count(&AT_ONCE[0][0]), 0);
    }

    #[test]
    fn bind_dedupes_and_reset_forgets_the_list() {
        let _g = locked();
        bind(0x100, 7);
        bind(0x100, 7);
        bind(0x100, 8);
        bind(0x200, 9);
        {
            let binds = BINDS.lock().unwrap_or_else(|e| e.into_inner());
            let b = binds.as_ref().expect("binds");
            assert_eq!(b.get(&0x100).map(Vec::as_slice), Some([7, 8].as_slice()));
            assert_eq!(b.get(&0x200).map(Vec::as_slice), Some([9].as_slice()));
        }

        submitted(0x100, 5);
        submitted(0x100, 5);
        {
            let stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
            let s = stamps.as_ref().expect("stamps");
            assert_eq!(s.get(&7).copied(), Some([5, 0]));
            assert_eq!(s.get(&8).copied(), Some([5, 0]));
            assert_eq!(s.get(&9), None);
        }
        submitted(0x100, 6);
        {
            let stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
            let s = stamps.as_ref().expect("stamps");
            assert_eq!(s.get(&7).copied(), Some([6, 5]));
        }
        submitted(0x100, 7);
        submitted(0x300, 8);
        {
            let stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
            let s = stamps.as_ref().expect("stamps");
            assert_eq!(s.get(&7).copied(), Some([7, 6]));
            assert_eq!(s.get(&8).copied(), Some([7, 6]));
            assert_eq!(s.get(&9), None);
        }
        assert!(!in_flight(7, 0));

        reset(0x100);
        {
            let binds = BINDS.lock().unwrap_or_else(|e| e.into_inner());
            let b = binds.as_ref().expect("binds");
            assert_eq!(b.get(&0x100), None);
            assert_eq!(b.get(&0x200).map(Vec::as_slice), Some([9].as_slice()));
        }
        submitted(0x100, 9);
        {
            let stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
            let s = stamps.as_ref().expect("stamps");
            assert_eq!(s.get(&7).copied(), Some([7, 6]));
            assert_eq!(s.get(&8).copied(), Some([7, 6]));
        }
    }

    #[test]
    fn report_takes_and_returns_the_period_counters() {
        let _g = locked();
        let t = tex(0x4000);
        bound(NEVER, false, || t, (0, 2), 0, NEVER_READ);
        exposed(1, false, Some(true), 0, true, || String::from("t"));
        bind(0x50, 3);
        report(2.0);
        for kind in 0..KINDS {
            assert_eq!(count(&BOUND[kind]), 0, "bound {kind}");
        }
        assert!(ROWS.lock().unwrap_or_else(|e| e.into_inner()).is_none());
        for a in &AT_ONCE {
            assert_eq!((a[0].load(R), a[1].load(R)), (0, 0));
        }
        // `MOVED`/`HELD`/`HELD_SAME_LEVELS` are swapped inline in `tracing::debug!`
        // arguments, which without a subscriber are not evaluated; they are not asserted.
        for a in &NOTHING_BEFORE {
            assert_eq!((a[0].load(R), a[1].load(R)), (0, 0));
        }
    }
}
