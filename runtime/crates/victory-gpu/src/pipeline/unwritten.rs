//! Device methods 0x1c8 and 0x218: pipeline creations that are not written
//! (`crate::device::unknown_pipeline`). The title calls them some 28,000
//! times while it loads (25,450 and 2,689 in every run of 2026-12-02) and
//! goes without each pipeline, silently. What that costs the picture is not
//! known, and neither is what the descriptions hold: both methods are the
//! console's own, past the last method of PC's `ID3D12Device`, so the public
//! headers do not name them.
//!
//! What the runs' logs show of the descriptions (64-bit words):
//! - both begin with a root signature of ours, as PC's descriptions do;
//! - then `(address, size)` pairs. 0x218: four of them, then two addresses
//!   and a word that looks like a hash; its descriptions lie 0x60 bytes
//!   apart. 0x1c8: two, then two for each of several stages, absent stages
//!   as zeros;
//! - the first two pairs and every second one after them lie one behind the
//!   other in one block of memory; the others lie apart, at addresses that
//!   are multiples of 0x100, in sizes that are multiples of 0x40.
//!
//! So 0x218 looks like a compute pipeline and 0x1c8 like a graphics
//! pipeline, each from pieces made ahead (a stage's code and something that
//! describes it) instead of shader containers. That is a reading of
//! addresses and sizes, not an identification: no byte of any piece has been
//! seen. This module is what a run needs to see them and to count what the
//! title does with such pipelines:
//!
//! - `VICTORY_PIPELINE_METHODS_TRACE=1`: one line for each distinct
//!   description, with each piece's size and hash ([`describe`]); no byte
//!   of a piece goes into a log.
//! - `VICTORY_PIPELINE_METHODS_SAVE=<folder>`: the pieces themselves, as
//!   files, for the first [`SAVED_MOST`] distinct descriptions and at most
//!   512 MB (`VICTORY_PIPELINE_METHODS_SAVE_MB`); the folder must be on a
//!   local drive, named from the drive letter down. They are
//!   the title's own bytes: written into that folder and nowhere else, for
//!   reading on this PC only, never to be committed, packaged or shared.
//! - `VICTORY_PIPELINE_METHODS=stub`: the creation succeeds with a pipeline
//!   that has no shaders. A refused creation leaves the title a null
//!   pointer, which tells nothing apart; a stub is an object of ours, so
//!   every draw and dispatch recorded with one is counted, per frame and by
//!   description ([`line`]), and dropped. A diagnostic, not a fix: whatever
//!   the title draws with those pipelines is not drawn, and if it has
//!   another way to them when the creation fails (the runs so far dropped no
//!   draw for want of a bound pipeline), it does not take that way.
//!
//! With none of them set nothing here runs: the creations are refused as
//! before.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The slot of a method's counters: 0x1c8's first, 0x218's second.
fn at(slot: usize) -> usize {
    usize::from(slot == 0x218)
}

/// What a creation through one of the two methods is answered with
/// (`VICTORY_PIPELINE_METHODS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `E_NOTIMPL` and a null pipeline, as before.
    Refuse,
    /// A pipeline without shaders, whose draws are counted.
    Stub,
}

/// The mode `value` asks for; `Err` with a value that names none.
fn parse_mode(value: Option<&str>) -> Result<Mode, String> {
    match value.map(str::trim) {
        None | Some("" | "0") => Ok(Mode::Refuse),
        Some("stub") => Ok(Mode::Stub),
        Some(other) => Err(other.to_owned()),
    }
}

pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match parse_mode(std::env::var("VICTORY_PIPELINE_METHODS").ok().as_deref()) {
        Ok(Mode::Stub) => {
            tracing::warn!(
                "VICTORY_PIPELINE_METHODS=stub: device methods 0x1c8 and 0x218 hand out pipelines without shaders; draws and dispatches with them are counted and dropped (a diagnostic: the picture may lose what they draw)"
            );
            Mode::Stub
        }
        Ok(mode) => mode,
        Err(value) => {
            tracing::warn!(
                value,
                "VICTORY_PIPELINE_METHODS: only `stub` is known (the methods themselves are not written); the creations are refused as before"
            );
            Mode::Refuse
        }
    })
}

/// Whether each distinct description gets a line
/// (`VICTORY_PIPELINE_METHODS_TRACE=1`).
pub(crate) fn trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PIPELINE_METHODS_TRACE"))
}

/// Where the descriptions' pieces are written, and how many bytes at most.
#[derive(Debug, PartialEq, Eq)]
struct Save {
    folder: std::path::PathBuf,
    most_bytes: u64,
}

/// The megabytes of pieces written unless `VICTORY_PIPELINE_METHODS_SAVE_MB`
/// says another number.
const SAVE_MB: u64 = 512;

/// Why `folder` is not taken for the save, if it is not. Only a folder
/// named from a drive letter down, with no `..` in it, is: a relative one
/// would land wherever the title was started from, and a network or device
/// path (`\\server\share`, `\\?\UNC\..`, `\\.\..`) would put the title's
/// bytes on a share. (What the path says only: a drive letter mapped to a
/// share is told by [`on_network_drive`]; links inside the folder are not
/// followed up.)
fn folder_refused(folder: &std::path::Path) -> Option<&'static str> {
    use std::path::{Component, Prefix};
    let mut parts = folder.components();
    match parts.next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) => {}
        Some(Component::Prefix(_)) => return Some("a network or device path"),
        _ => return Some("not an absolute folder on a drive"),
    }
    if !folder.is_absolute() {
        return Some("not an absolute folder on a drive");
    }
    // (In a `\\?\` path a `..` is a name, not a step up: refused all the
    // same.)
    parts.any(|part| part.as_os_str() == "..").then_some("it holds a '..'")
}

/// Whether the drive `folder` names by its letter is a network drive.
fn on_network_drive(folder: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(prefix)) = folder.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: a terminated string of ours; the call only reads it.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

/// The megabytes `VICTORY_PIPELINE_METHODS_SAVE_MB` asks for ([`SAVE_MB`]
/// when unset); `Err` with the value if it is not a number.
fn save_megabytes(value: Option<&str>) -> Result<u64, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(SAVE_MB),
        Some(v) => v.parse().map_err(|_| v.to_owned()),
    }
}

/// What `VICTORY_PIPELINE_METHODS_SAVE=<folder>` asks for, with at most
/// `megabytes` to write: nothing unless a folder is given; `Err` with the
/// folder and why for one that is not taken ([`folder_refused`]).
fn save_target(folder: Option<&std::ffi::OsStr>, megabytes: u64) -> Result<Option<Save>, String> {
    let Some(folder) = folder.filter(|v| !v.is_empty() && v.to_str() != Some("0")) else {
        return Ok(None);
    };
    let folder = std::path::PathBuf::from(folder);
    if let Some(why) = folder_refused(&folder) {
        return Err(format!("{}: {why}", folder.display()));
    }
    Ok(Some(Save { folder, most_bytes: megabytes.saturating_mul(1 << 20) }))
}

fn save_to() -> Option<&'static Save> {
    static TO: OnceLock<Option<Save>> = OnceLock::new();
    TO.get_or_init(|| {
        let folder = std::env::var_os("VICTORY_PIPELINE_METHODS_SAVE");
        let megabytes = std::env::var("VICTORY_PIPELINE_METHODS_SAVE_MB").ok();
        let to = save_target(folder.as_deref(), 0).and_then(|to| match to {
            Some(to) if on_network_drive(&to.folder) => Err(format!("{}: a network drive", to.folder.display())),
            to => Ok(to),
        });
        match to {
            Ok(None) => None,
            Ok(Some(to)) => {
                // (Once: this runs once.)
                let megabytes = save_megabytes(megabytes.as_deref()).unwrap_or_else(|value| {
                    tracing::warn!(
                        value = %value,
                        "VICTORY_PIPELINE_METHODS_SAVE_MB is not a number of megabytes: {SAVE_MB} is taken"
                    );
                    SAVE_MB
                });
                let to = Save { most_bytes: megabytes.saturating_mul(1 << 20), ..to };
                tracing::warn!(
                    folder = %to.folder.display(),
                    megabytes,
                    "VICTORY_PIPELINE_METHODS_SAVE: pieces of the descriptions passed to device methods 0x1c8 and 0x218 are written to this folder; they are the title's own bytes, for reading on this PC only, never to be committed, packaged or shared"
                );
                Some(to)
            }
            Err(folder) => {
                tracing::warn!(
                    folder = %folder,
                    "VICTORY_PIPELINE_METHODS_SAVE takes a folder on a local drive, from the drive letter down and without '..': nothing is saved"
                );
                None
            }
        }
    })
    .as_ref()
}

/// Whether the descriptions are looked at at all.
pub(crate) fn watched() -> bool {
    mode() != Mode::Refuse || trace() || save_to().is_some()
}

/// Words read of a description: more than either method was seen to use
/// (0x218: 12; 0x1c8: 17 or more).
pub(crate) const WORDS: usize = 40;
/// Pairs looked for in a description of 0x1c8: two blocks and two for each
/// of eight stages.
const PAIRS_MOST: usize = 18;
/// A piece larger than this is not read (the largest seen: 0x1f9c0 bytes).
const PIECE_MOST: u64 = 1 << 20;
/// Distinct descriptions whose pieces are saved.
const SAVED_MOST: u64 = 4000;
/// Distinct descriptions kept in the book: more than twice what a run
/// passes (28,139 creations on 2026-12-02, not all distinct). Those past it
/// are counted together, by method.
const BOOK_MOST: usize = 65_536;

/// A description as the logs let it be read: the word a root signature is
/// at, the `(address, size)` pairs after it, and what follows them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Fields {
    pub(crate) signature: u64,
    pub(crate) pairs: Vec<(u64, u64)>,
    pub(crate) tail: Vec<u64>,
}

/// Whether `(address, size)` can be a piece: an address of user space and a
/// size worth reading.
fn plausible((address, size): (u64, u64)) -> bool {
    (0x1_0000..1 << 47).contains(&address) && (1..=PIECE_MOST).contains(&size)
}

/// The fields of the description `words` begin, for the method at `slot`.
/// 0x218: four pairs and three words. 0x1c8, whose length is not known: the
/// pairs up to the first that cannot be one, without the absent ones at the
/// end.
pub(crate) fn fields(slot: usize, words: &[u64]) -> Fields {
    let signature = words.first().copied().unwrap_or(0);
    let pair = |i: usize| Some((*words.get(1 + 2 * i)?, *words.get(2 + 2 * i)?));
    if slot == 0x218 {
        return Fields {
            signature,
            pairs: (0..4).map_while(pair).collect(),
            tail: words.get(9..12).unwrap_or_default().to_vec(),
        };
    }
    let mut pairs: Vec<(u64, u64)> =
        (0..PAIRS_MOST).map_while(pair).take_while(|&p| p == (0, 0) || plausible(p)).collect();
    while pairs.last() == Some(&(0, 0)) {
        pairs.pop();
    }
    Fields { signature, pairs, tail: Vec::new() }
}

/// What the pair `i` of a description is called in the lines and the saved
/// files' names: the two blocks, then each stage's code (the piece that lies
/// apart) and data.
fn piece_name(i: usize) -> String {
    match i {
        0 => "block-a".to_owned(),
        1 => "block-b".to_owned(),
        i => format!("stage{}-{}", (i - 2) / 2, if i % 2 == 0 { "code" } else { "data" }),
    }
}

/// A piece of a description that was read.
pub(crate) struct Piece {
    pub(crate) name: String,
    /// The first 8 bytes of its BLAKE3, as shader containers are named.
    pub(crate) hash: String,
    pub(crate) bytes: Vec<u8>,
}

/// A description looked at: what tells it from the others (its pieces'
/// contents, not their addresses), a line of what it holds, and the pieces.
pub(crate) struct Described {
    pub(crate) key: [u8; 32],
    pub(crate) what: String,
    pub(crate) pieces: Vec<Piece>,
}

/// Looks at the description `words` begin. `read` copies title memory at an
/// address (false: not all there); `signature_of` gives the size and hash of
/// a root signature of ours at an address; `known` names the shader
/// container with a full hash, if the title has passed one with these bytes
/// to a creation method that is written.
pub(crate) fn describe(
    slot: usize,
    words: &[u64],
    read: &dyn Fn(u64, &mut [u8]) -> bool,
    signature_of: &dyn Fn(u64) -> Option<(usize, String)>,
    known: &dyn Fn(&[u8; 32]) -> Option<String>,
) -> Described {
    let f = fields(slot, words);
    let mut key = blake3::Hasher::new();
    key.update(&(slot as u64).to_le_bytes());
    let mut what = String::new();
    match signature_of(f.signature) {
        Some((size, hash)) => {
            key.update(hash.as_bytes());
            let _ = write!(what, "root signature {hash} ({size} bytes)");
        }
        None => {
            let _ = write!(what, "first word {:#x} (no root signature of ours)", f.signature);
        }
    }
    let mut pieces = Vec::new();
    for (i, &(address, size)) in f.pairs.iter().enumerate() {
        let name = piece_name(i);
        key.update(&size.to_le_bytes());
        if (address, size) == (0, 0) {
            let _ = write!(what, "; {name}: none");
            continue;
        }
        let mut bytes = if plausible((address, size)) { vec![0u8; size as usize] } else { Vec::new() };
        if bytes.is_empty() || !read(address, &mut bytes) {
            key.update(b"not read");
            let _ = write!(what, "; {name}: {size:#x} bytes at {address:#x}, not read");
            continue;
        }
        let full = blake3::hash(&bytes);
        key.update(full.as_bytes());
        let hash = full.to_hex()[..16].to_owned();
        // (Its hash and size, never its bytes: those go to the folder of
        // `VICTORY_PIPELINE_METHODS_SAVE` alone, not into a log.)
        let _ = write!(what, "; {name}: {size:#x} bytes at {address:#x}, hash {hash}");
        if let Ok(container) = victory_shader::Container::parse(&bytes) {
            let parts: Vec<String> = container.parts.iter().map(|p| p.fourcc.to_string()).collect();
            let _ = write!(what, " (a shader container: {})", parts.join(" "));
        }
        if let Some(known) = known(full.as_bytes()) {
            let _ = write!(what, " (passed as a container too: {known})");
        }
        pieces.push(Piece { name, hash, bytes });
    }
    if let Some(last) = f.tail.last() {
        // (The words before it are addresses; this one looks like a hash.)
        key.update(&last.to_le_bytes());
        let _ = write!(what, "; then {:x?}", f.tail);
    }
    Described { key: *key.finalize().as_bytes(), what, pieces }
}

/// A distinct description the title passed to one of the two methods.
pub(crate) struct Seen {
    /// Its number, in the order they were first seen (both methods count
    /// together).
    id: u32,
    slot: usize,
    what: String,
    /// Creations with it.
    calls: AtomicU32,
    /// Draws and dispatches recorded with a stub of it since the last
    /// [`line`], and whether there was ever one.
    drawn: AtomicU64,
    drawn_ever: AtomicBool,
}

impl Seen {
    /// As the lines name it.
    pub(crate) fn label(&self) -> String {
        format!("#{} of {:#x}", self.id, self.slot)
    }

    /// What stands in for a pipeline key (`make::Pending::key`); never one
    /// of the library's.
    pub(crate) fn key(&self) -> String {
        format!("unwritten-{:x}-{}", self.slot, self.id)
    }

    /// Tests: what it holds, its creations, and the draws counted since the
    /// last line.
    #[cfg(test)]
    pub(crate) fn counted(&self) -> (&str, u32, u64) {
        (&self.what, self.calls.load(Ordering::Relaxed), self.drawn.load(Ordering::Relaxed))
    }

    /// A draw or dispatch was recorded with a stub of it; the first one is
    /// logged with what the description holds and `bound`, what the title
    /// had bound to draw into.
    pub(crate) fn drew(&self, bound: impl FnOnce() -> String) {
        self.drawn.fetch_add(1, Ordering::Relaxed);
        if !self.drawn_ever.load(Ordering::Relaxed) && !self.drawn_ever.swap(true, Ordering::Relaxed) {
            tracing::info!(
                frame = crate::frame::current(),
                description = %self.label(),
                into = %bound(),
                holds = %self.what,
                "the title's first draw or dispatch with a pipeline of a creation method that is not written (VICTORY_PIPELINE_METHODS=stub: counted and dropped)"
            );
        }
    }
}

#[derive(Default)]
struct Book {
    by_key: HashMap<[u8; 32], Arc<Seen>>,
    all: Vec<Arc<Seen>>,
    /// Each method's record of the descriptions past the cap, together.
    past: [Option<Arc<Seen>>; 2],
}

impl Book {
    /// The record of `described`, and whether it is new; a creation is
    /// counted. With `most` distinct descriptions kept already, a new one
    /// gets its method's record of all such (never "new": it is one
    /// description to nobody).
    fn note(&mut self, most: usize, slot: usize, described: &Described) -> (Arc<Seen>, bool) {
        let record = |id: usize, what: String| {
            Arc::new(Seen {
                id: id as u32 + 1,
                slot,
                what,
                calls: AtomicU32::new(1),
                drawn: AtomicU64::new(0),
                drawn_ever: AtomicBool::new(false),
            })
        };
        if let Some(seen) = self.by_key.get(&described.key) {
            seen.calls.fetch_add(1, Ordering::Relaxed);
            return (seen.clone(), false);
        }
        let id = self.all.len();
        if self.by_key.len() >= most {
            PAST.fetch_add(1, Ordering::Relaxed);
            if let Some(seen) = &self.past[at(slot)] {
                seen.calls.fetch_add(1, Ordering::Relaxed);
                return (seen.clone(), false);
            }
            let seen = record(id, format!("the descriptions past the first {most} distinct ones, not told apart"));
            self.past[at(slot)] = Some(seen.clone());
            self.all.push(seen.clone());
            return (seen, false);
        }
        let seen = record(id, described.what.clone());
        self.by_key.insert(described.key, seen.clone());
        self.all.push(seen.clone());
        (seen, true)
    }
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);
/// Stubs handed out, by method.
static STUBS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// Creations with a description that was new past the book's cap.
static PAST: AtomicU64 = AtomicU64::new(0);
/// Of the save: descriptions written whole, files and bytes written, and
/// descriptions left out in whole or in part.
static SAVED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The kinds of call a stub's drop is counted by ([`DROPPED_AS`]).
pub(crate) mod kind {
    pub(crate) const DRAW: usize = 0;
    pub(crate) const INDEXED: usize = 1;
    pub(crate) const RECTANGLES: usize = 2;
    pub(crate) const DISPATCH: usize = 3;
    pub(crate) const MESH: usize = 4;
    pub(crate) const INDIRECT_DRAW: usize = 5;
    pub(crate) const INDIRECT_DISPATCH: usize = 6;
    pub(crate) const INDIRECT_MESH: usize = 7;
    /// An indirect execution whose signature names another argument, more
    /// than one, or was never brought here.
    pub(crate) const INDIRECT_OTHER: usize = 8;
}

/// Since the start: the calls recorded with a stub and dropped, by kind
/// ([`kind`]). The descriptions' own counts take draws and dispatches
/// together, so that "nothing drawn" could not be told from "only
/// dispatched"; these tell them apart. Counted only where a call found a
/// stub bound, after it had found no host pipeline.
static DROPPED_AS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// A call of `kind` ([`kind`]) recorded with a stub was dropped.
pub(crate) fn dropped_as(kind: usize) {
    DROPPED_AS[kind].fetch_add(1, Ordering::Relaxed);
}

/// The line's last part: [`DROPPED_AS`] as text.
fn by_kind_text(n: [u64; 9]) -> String {
    format!(
        "; dropped with stubs since the start by kind: draws {}, indexed draws {}, indexed rectangles {}, dispatches {}, mesh dispatches {}, indirect draws {}, indirect dispatches {}, indirect mesh dispatches {}, other indirect executions {} (a stub set on a list and never drawn with is not counted: telling a stub at the set would cost every set a look)",
        n[kind::DRAW],
        n[kind::INDEXED],
        n[kind::RECTANGLES],
        n[kind::DISPATCH],
        n[kind::MESH],
        n[kind::INDIRECT_DRAW],
        n[kind::INDIRECT_DISPATCH],
        n[kind::INDIRECT_MESH],
        n[kind::INDIRECT_OTHER]
    )
}

/// A stub was handed out for the method at `slot`.
pub(crate) fn stub_handed(slot: usize) {
    STUBS[at(slot)].fetch_add(1, Ordering::Relaxed);
}

/// Looks at the description at `desc` the title passed to the method at
/// `slot`: its record, logged and saved the first time if asked. Every
/// address in it is read through the kernel, as none is known to be mapped.
pub(crate) fn look(slot: usize, desc: usize) -> Arc<Seen> {
    // (A description near the end of its page: fewer words are there.)
    let mut bytes = [0u8; WORDS * 8];
    let there = [WORDS * 8, 136, 96]
        .into_iter()
        .find(|&n| desc != 0 && crate::host::read_into(desc as *const u8, &mut bytes[..n]))
        .unwrap_or(0);
    let words: Vec<u64> = bytes[..there].as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
    let mut described = describe(
        slot,
        &words,
        &|address, into| crate::host::read_into(address as *const u8, into),
        &|address| crate::root::describe(address as usize),
        &super::known_container,
    );
    if words.is_empty() {
        described.what = "the description is not readable".to_owned();
    }
    let (seen, new) = BOOK.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Book::default).note(
        BOOK_MOST,
        slot,
        &described,
    );
    if new {
        if trace() {
            tracing::info!(
                description = %seen.label(),
                holds = %seen.what,
                "a description passed to a pipeline creation method that is not written (VICTORY_PIPELINE_METHODS_TRACE=1: once for each distinct one)"
            );
        }
        if let Some(to) = save_to() {
            save(to, &seen, &described.pieces);
        }
    }
    seen
}

/// Writes the pieces of a new description into the save's folder and
/// nowhere else (the names are made here, of the method, the piece and its
/// hash), each as `<method>-<piece>-<hash>.bin` (one file for the same
/// bytes), and a line of `descriptions.txt` that says which description
/// holds which (hashes and sizes, as in the log). A piece is written under
/// a temporary name and renamed, so a `.bin` is whole or absent, and is
/// counted only when that worked; one of the right size is there already
/// and left (a `.bin` of another size, of a build before this, is written
/// anew). Not past [`SAVED_MOST`]
/// descriptions, and no piece that would take the bytes written past the
/// save's cap (threads that create at once can pass it by a piece each):
/// such descriptions are counted as left out. The files are written on the
/// thread that creates, while the title loads.
fn save(to: &Save, seen: &Seen, pieces: &[Piece]) {
    use std::io::Write;
    let count = |i: usize, n: u64| SAVED[i].fetch_add(n, Ordering::Relaxed);
    if SAVED[0].load(Ordering::Relaxed) + SAVED[3].load(Ordering::Relaxed) >= SAVED_MOST {
        count(3, 1);
        return;
    }
    let _ = std::fs::create_dir_all(&to.folder);
    let mut left_out = false;
    for piece in pieces {
        static TEMPORARY: AtomicU64 = AtomicU64::new(0);
        let name = format!("{:x}-{}-{}.bin", seen.slot, piece.name, piece.hash);
        let path = to.folder.join(&name);
        let bytes = piece.bytes.len() as u64;
        if std::fs::metadata(&path).is_ok_and(|there| there.len() == bytes) {
            continue;
        }
        if SAVED[2].load(Ordering::Relaxed) + bytes > to.most_bytes {
            left_out = true;
            continue;
        }
        // (A name of this process and write: threads create at once.)
        let part = format!("{name}.{}-{}.part", std::process::id(), TEMPORARY.fetch_add(1, Ordering::Relaxed));
        let part = to.folder.join(part);
        if std::fs::write(&part, &piece.bytes).and_then(|()| std::fs::rename(&part, &path)).is_err() {
            let _ = std::fs::remove_file(&part);
            left_out = true;
            continue;
        }
        count(1, 1);
        count(2, bytes);
    }
    let list = std::fs::OpenOptions::new().create(true).append(true).open(to.folder.join("descriptions.txt"));
    if let Ok(mut list) = list {
        let note = if left_out { " (pieces left out)" } else { "" };
        let _ = writeln!(list, "{}{note}: {}", seen.label(), seen.what);
    }
    count(if left_out { 3 } else { 0 }, 1);
}

/// What the line says besides the draws: creations past the book's cap, and
/// the save's counts ([`SAVED`]) with its cap in bytes, if it is on.
#[derive(Default)]
struct Besides {
    past: u64,
    saved: Option<([u64; 4], u64)>,
}

/// The companion of the drop line, every time it is due, once a description
/// was looked at: the creations and distinct descriptions of each method,
/// the stubs handed out, and the draws and dispatches recorded with stubs
/// per frame over `frames` frames, by method and for the descriptions with
/// the most; then what was left out of the book and what was saved; and last,
/// with stubs, the calls dropped since the start by kind ([`DROPPED_AS`]).
/// `None` while nothing is watched.
pub(crate) fn line(frames: f64) -> Option<String> {
    let book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let stubs = STUBS.each_ref().map(|n| n.load(Ordering::Relaxed));
    let besides = Besides {
        past: PAST.load(Ordering::Relaxed),
        saved: save_to().map(|to| (SAVED.each_ref().map(|n| n.load(Ordering::Relaxed)), to.most_bytes)),
    };
    let mut text = line_of(mode(), &book.as_ref()?.all, stubs, frames, &besides)?;
    if mode() == Mode::Stub {
        text.push_str(&by_kind_text(DROPPED_AS.each_ref().map(|n| n.load(Ordering::Relaxed))));
    }
    Some(text)
}

fn line_of(mode: Mode, all: &[Arc<Seen>], stubs: [u32; 2], frames: f64, besides: &Besides) -> Option<String> {
    if all.is_empty() {
        return None;
    }
    let frames = frames.max(1.0);
    // By method: creations, distinct descriptions, draws, descriptions drawn
    // with in these frames.
    let mut by = [(0u64, 0u64, 0u64, 0u64); 2];
    let mut ever = 0;
    let mut most: Vec<(u64, &Seen)> = Vec::new();
    for seen in all {
        let of = &mut by[at(seen.slot)];
        let drawn = seen.drawn.swap(0, Ordering::Relaxed);
        of.0 += u64::from(seen.calls.load(Ordering::Relaxed));
        of.1 += 1;
        of.2 += drawn;
        of.3 += u64::from(drawn > 0);
        ever += u64::from(seen.drawn_ever.load(Ordering::Relaxed));
        if drawn > 0 {
            most.push((drawn, &**seen));
        }
    }
    let mut text = format!(
        "pipelines of the creation methods that are not written (VICTORY_PIPELINE_METHODS={}): device 0x1c8 {} creations of {} distinct descriptions, 0x218 {} of {}",
        if mode == Mode::Stub { "stub" } else { "0" },
        by[0].0,
        by[0].1,
        by[1].0,
        by[1].1
    );
    if mode == Mode::Stub {
        let _ = write!(
            text,
            "; handed out as stubs {} + {}; draws and dispatches recorded with them per frame, indirect ones too: {:.1} with 0x1c8's ({} descriptions), {:.1} with 0x218's ({}); {ever} descriptions drawn with since the start",
            stubs[0],
            stubs[1],
            by[0].2 as f64 / frames,
            by[0].3,
            by[1].2 as f64 / frames,
            by[1].3
        );
    } else {
        text.push_str(
            "; refused, so the title has no pipeline of them to draw with (a draw that binds none is in the drop line as no pipeline bound by the title)",
        );
    }
    if besides.past > 0 {
        let _ = write!(
            text,
            "; {} creations with descriptions past the first {BOOK_MOST} distinct ones, counted together by method",
            besides.past
        );
    }
    if let Some(([whole, files, bytes, left_out], most_bytes)) = besides.saved {
        let _ = write!(
            text,
            "; saved (VICTORY_PIPELINE_METHODS_SAVE): {whole} descriptions whole, {files} files, {:.1} MB of at most {} MB; {left_out} descriptions left out in whole or in part (past the bytes, past the first {SAVED_MOST}, or a file not written)",
            bytes as f64 / (1 << 20) as f64,
            most_bytes >> 20
        );
    }
    most.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.id.cmp(&b.1.id)));
    if !most.is_empty() {
        let most: Vec<String> =
            most.iter().take(12).map(|(n, seen)| format!("{} {:.1}", seen.label(), *n as f64 / frames)).collect();
        let _ = write!(text, "; most: {}", most.join(", "));
    }
    Some(text)
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Descriptions as the run of 2026-12-02 11:13 logged them: 0x218's
    /// first, and 0x1c8's first and 16,384th (sixteen words each).
    const COMPUTE: [u64; 16] = [
        0x2a9011fa980, 0x904b147c0, 0x1c, 0x904b147dc, 0x14, 0x948a20000, 0x180, 0x904b147f0, 0x118, 0x90729a6e0,
        0x907269de0, 0xd7e7b1a22f0c3802, 0, 0x904b147c0, 0x1c, 0x904b14908,
    ];
    const GRAPHICS: [u64; 16] = [
        0x2a7fe1c3c50, 0x904b186f4, 0x184, 0x904b18878, 0xbc, 0x948a27300, 0x200, 0x904b18934, 0xd0, 0x948a27500,
        0x200, 0x904b18a04, 0xb0, 0, 0, 0,
    ];
    const GRAPHICS_LATE: [u64; 16] = [
        0x2a90319e940, 0x90646d8c0, 0x200, 0x90646dac0, 0x50, 0x955040500, 0x4a40, 0x9063b2d04, 0x5b0, 0, 0, 0, 0,
        0x955045000, 0xd80, 0x9063b32b4,
    ];

    #[test]
    fn the_mode_is_refuse_unless_stub_is_asked() {
        assert_eq!(parse_mode(None), Ok(Mode::Refuse));
        assert_eq!(parse_mode(Some("0")), Ok(Mode::Refuse));
        assert_eq!(parse_mode(Some("")), Ok(Mode::Refuse));
        assert_eq!(parse_mode(Some(" stub ")), Ok(Mode::Stub));
        // (`1` is kept for the methods themselves, which are not written.)
        assert_eq!(parse_mode(Some("1")), Err("1".to_owned()));
    }

    #[test]
    fn a_compute_description_is_four_pairs_and_three_words() {
        let f = fields(0x218, &COMPUTE);
        assert_eq!(f.signature, 0x2a9011fa980);
        assert_eq!(
            f.pairs,
            [(0x904b147c0, 0x1c), (0x904b147dc, 0x14), (0x948a20000, 0x180), (0x904b147f0, 0x118)]
        );
        assert_eq!(f.tail, [0x90729a6e0, 0x907269de0, 0xd7e7b1a22f0c3802]);
        // The pieces that are not code lie one behind the other.
        assert_eq!(f.pairs[0].0 + f.pairs[0].1, f.pairs[1].0);
        assert_eq!(f.pairs[1].0 + f.pairs[1].1, f.pairs[3].0);
    }

    #[test]
    fn a_graphics_description_is_two_blocks_and_two_pairs_a_stage() {
        let f = fields(0x1c8, &GRAPHICS);
        assert_eq!(f.pairs.len(), 6);
        assert_eq!(f.pairs[2], (0x948a27300, 0x200));
        assert!(f.tail.is_empty());
        // A stage left out in the middle stays, as zeros; the last pair's
        // size is past the words read, so the pair is not taken.
        let f = fields(0x1c8, &GRAPHICS_LATE);
        assert_eq!(f.pairs.len(), 7);
        assert_eq!(f.pairs[4..], [(0, 0), (0, 0), (0x955045000, 0xd80)]);
        // What follows a description is not taken for a pair.
        let mut longer = GRAPHICS.to_vec();
        longer.extend([0, 0, 0, 0x2a7fe1c3c50, 0x904b186f4]);
        assert_eq!(fields(0x1c8, &longer).pairs.len(), 6);
        assert_eq!(
            (0..8).map(piece_name).collect::<Vec<_>>(),
            ["block-a", "block-b", "stage0-code", "stage0-data", "stage1-code", "stage1-data", "stage2-code", "stage2-data"]
        );
    }

    /// Title memory for [`describe`]: pieces by address.
    fn memory(pieces: &[(u64, Vec<u8>)]) -> impl Fn(u64, &mut [u8]) -> bool + '_ {
        move |address, into| {
            pieces.iter().find(|(a, bytes)| *a == address && bytes.len() >= into.len()).is_some_and(|(_, bytes)| {
                into.copy_from_slice(&bytes[..into.len()]);
                true
            })
        }
    }

    #[test]
    fn descriptions_are_told_apart_by_what_their_pieces_hold() {
        let signature = |at: u64| (at == 0x5000_0000).then(|| (0x518usize, "00112233aabbccdd".to_owned()));
        let known = |_: &[u8; 32]| None::<String>;
        let words = |code: u64| [0x5000_0000, 0x10_0000, 4, 0x10_0004, 4, code, 0x40, 0x10_0008, 8, 1, 2, 0xabcd];
        let pieces = vec![
            (0x10_0000, vec![1; 4]),
            (0x10_0004, vec![2; 4]),
            (0x20_0000, vec![3; 0x40]),
            (0x20_0100, vec![3; 0x40]),
            (0x20_0200, vec![4; 0x40]),
            (0x10_0008, vec![5; 8]),
        ];
        let read = memory(&pieces);
        let first = describe(0x218, &words(0x20_0000), &read, &signature, &known);
        assert_eq!(first.pieces.len(), 4);
        assert_eq!(first.pieces[2].name, "stage0-code");
        assert!(first.what.starts_with("root signature 00112233aabbccdd (1304 bytes); block-a: 0x4 bytes"), "{}", first.what);
        assert!(first.what.contains("stage0-code: 0x40 bytes at 0x200000, hash "), "{}", first.what);
        // No byte of a piece is in the line: its hash and size only.
        assert!(!first.what.contains("begins") && !first.what.contains("0303030303"), "{}", first.what);
        assert!(first.what.ends_with("; then [1, 2, abcd]"), "{}", first.what);
        // The same bytes elsewhere: the same description. Other code:
        // another.
        assert_eq!(describe(0x218, &words(0x20_0100), &read, &signature, &known).key, first.key);
        assert_ne!(describe(0x218, &words(0x20_0200), &read, &signature, &known).key, first.key);
        // The other method's are never the same.
        assert_ne!(describe(0x1c8, &words(0x20_0000), &read, &signature, &known).key, first.key);
        // A piece that is not there is said so, and a known container named.
        let gone = describe(0x218, &words(0x30_0000), &read, &signature, &|_| Some("compute 0123".to_owned()));
        assert!(gone.what.contains("stage0-code: 0x40 bytes at 0x300000, not read"), "{}", gone.what);
        assert!(gone.what.contains("(passed as a container too: compute 0123)"), "{}", gone.what);
        assert_eq!(gone.pieces.len(), 3);
        let other = describe(0x218, &words(0x20_0000), &read, &|_| None::<(usize, String)>, &known);
        assert!(other.what.starts_with("first word 0x50000000 (no root signature of ours)"), "{}", other.what);
    }

    fn seen(id: u32, slot: usize, calls: u32, drawn: u64) -> Arc<Seen> {
        Arc::new(Seen {
            id,
            slot,
            what: String::new(),
            calls: AtomicU32::new(calls),
            drawn: AtomicU64::new(drawn),
            drawn_ever: AtomicBool::new(drawn > 0),
        })
    }

    #[test]
    fn the_drops_by_kind_are_said_each_under_its_name() {
        let text = by_kind_text([1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert!(text.starts_with("; dropped with stubs since the start by kind: draws 1, indexed draws 2, indexed rectangles 3, dispatches 4, mesh dispatches 5,"), "{text}");
        assert!(text.contains("indirect draws 6, indirect dispatches 7, indirect mesh dispatches 8, other indirect executions 9 ("), "{text}");
    }

    #[test]
    fn the_line_counts_draws_per_frame_by_method_and_description() {
        assert_eq!(line_of(Mode::Stub, &[], [0, 0], 10.0, &Besides::default()), None);
        let all = [seen(1, 0x1c8, 3, 0), seen(2, 0x218, 1, 20), seen(3, 0x1c8, 2, 405), seen(4, 0x1c8, 1, 5)];
        let text = line_of(Mode::Stub, &all, [6, 1], 10.0, &Besides::default()).unwrap();
        assert!(text.contains("device 0x1c8 6 creations of 3 distinct descriptions, 0x218 1 of 1"), "{text}");
        assert!(text.contains("handed out as stubs 6 + 1"), "{text}");
        assert!(text.contains("41.0 with 0x1c8's (2 descriptions), 2.0 with 0x218's (1)"), "{text}");
        assert!(text.contains("3 descriptions drawn with since the start"), "{text}");
        assert!(text.ends_with("most: #3 of 0x1c8 40.5, #2 of 0x218 2.0, #4 of 0x1c8 0.5"), "{text}");
        // Taken: the next line starts from nothing, and still says which
        // were ever drawn with.
        let text = line_of(Mode::Stub, &all, [6, 1], 10.0, &Besides::default()).unwrap();
        assert!(text.contains("0.0 with 0x1c8's (0 descriptions)"), "{text}");
        assert!(text.ends_with("3 descriptions drawn with since the start"), "{text}");
        // Refused: nothing can be drawn with.
        let text = line_of(Mode::Refuse, &all, [0, 0], 10.0, &Besides::default()).unwrap();
        assert!(text.contains("(VICTORY_PIPELINE_METHODS=0)"), "{text}");
        assert!(text.contains("refused, so the title has no pipeline of them to draw with"), "{text}");
        assert!(!text.contains("saved") && !text.contains("past the first"), "{text}");
        // What was left out of the book and what the save wrote are said.
        let besides = Besides { past: 5, saved: Some(([3, 9, 3 << 20, 2], 512 << 20)) };
        let text = line_of(Mode::Stub, &all, [6, 1], 10.0, &besides).unwrap();
        assert!(text.contains("; 5 creations with descriptions past the first 65536 distinct ones"), "{text}");
        assert!(
            text.contains("; saved (VICTORY_PIPELINE_METHODS_SAVE): 3 descriptions whole, 9 files, 3.0 MB of at most 512 MB; 2 descriptions left out"),
            "{text}"
        );
    }

    #[test]
    fn a_description_seen_again_is_the_same_record_and_the_book_is_capped() {
        let described = |code: u8| Described { key: [code; 32], what: format!("code {code}"), pieces: Vec::new() };
        let mut book = Book::default();
        let (first, new) = book.note(2, 0x218, &described(0xe1));
        assert!(new);
        let (again, new) = book.note(2, 0x218, &described(0xe1));
        assert!(!new && Arc::ptr_eq(&first, &again));
        assert_eq!(first.calls.load(Ordering::Relaxed), 2);
        let (other, new) = book.note(2, 0x1c8, &described(0xe2));
        assert!(new && other.id != first.id);
        assert_eq!(first.key(), format!("unwritten-218-{}", first.id));
        assert_eq!(first.label(), format!("#{} of 0x218", first.id));
        // Two are kept: more are counted together, by method, and are new
        // to nobody (no line, no files).
        let past = PAST.load(Ordering::Relaxed);
        let (third, new) = book.note(2, 0x218, &described(0xe3));
        assert!(!new && third.what.starts_with("the descriptions past the first 2 distinct ones"));
        let (fourth, new) = book.note(2, 0x218, &described(0xe4));
        assert!(!new && Arc::ptr_eq(&third, &fourth));
        let (fifth, new) = book.note(2, 0x1c8, &described(0xe5));
        assert!(!new && !Arc::ptr_eq(&third, &fifth));
        assert_eq!((third.calls.load(Ordering::Relaxed), fifth.calls.load(Ordering::Relaxed)), (2, 1));
        assert_eq!(PAST.load(Ordering::Relaxed) - past, 3);
        assert_eq!((book.by_key.len(), book.all.len()), (2, 4));
        let ids: std::collections::HashSet<u32> = book.all.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 4);
        // One kept before is still itself.
        assert!(Arc::ptr_eq(&book.note(2, 0x218, &described(0xe1)).0, &first));
    }

    #[test]
    fn the_save_takes_a_folder_on_a_drive_and_a_cap() {
        use std::ffi::OsStr;
        assert_eq!(save_target(None, 512), Ok(None));
        assert_eq!(save_target(Some(OsStr::new("0")), 512), Ok(None));
        assert_eq!(save_target(Some(OsStr::new("")), 8), Ok(None));
        let refused = |folder: &str| save_target(Some(OsStr::new(folder)), 512).unwrap_err();
        // A relative folder would land wherever the title was started.
        assert_eq!(refused("pieces"), "pieces: not an absolute folder on a drive");
        assert!(refused(r"C:pieces").ends_with(": not an absolute folder on a drive"));
        assert!(refused(r"\pieces").ends_with(": not an absolute folder on a drive"));
        // The title's bytes do not go to a share, however it is named.
        for share in [r"\\server\share\pieces", r"\\?\UNC\server\share\pieces", r"\\.\pipe\pieces"] {
            assert!(refused(share).ends_with(": a network or device path"), "{share}");
        }
        // (With other slashes too, whichever of the two reasons it gets.)
        assert!(refused("//server/share/pieces").starts_with("//server/share/pieces: "));
        for up in [r"C:\pieces\..\..\elsewhere", r"C:\pieces\..", r"\\?\C:\pieces\..\x", "C:/pieces/../x"] {
            assert!(refused(up).ends_with(": it holds a '..'"), "{up}");
        }
        for taken in [r"C:\pieces", r"D:\a\b.c\d", r"\\?\C:\pieces", "C:/pieces/deeper"] {
            let to = save_target(Some(OsStr::new(taken)), 8).unwrap().unwrap();
            assert_eq!(to, Save { folder: taken.into(), most_bytes: 8 << 20 });
        }
        // The drive this runs from is no network drive, and a path with no
        // drive letter is on none.
        assert!(!on_network_drive(std::path::Path::new(r"\\server\share")));

        assert_eq!(save_megabytes(None), Ok(512));
        assert_eq!(save_megabytes(Some("")), Ok(512));
        assert_eq!(save_megabytes(Some(" 8 ")), Ok(8));
        // Not a number: said (`save_to` warns), not taken silently as 512.
        assert_eq!(save_megabytes(Some("many")), Err("many".to_owned()));
        assert_eq!(save_megabytes(Some("-1")), Err("-1".to_owned()));
    }

    /// The save writes into its folder alone, each piece once, and stops at
    /// its bytes: a description with a piece past them is left out in part,
    /// and said so.
    #[test]
    fn the_save_stops_at_its_bytes() {
        let folder = std::env::temp_dir().join(format!("victory-unwritten-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let piece = |name: &str, hash: &str, bytes: usize| Piece {
            name: name.to_owned(),
            hash: hash.to_owned(),
            bytes: vec![9; bytes],
        };
        let counts = || SAVED.each_ref().map(|n| n.load(Ordering::Relaxed));
        let before = counts();
        let to = Save { folder: folder.clone(), most_bytes: before[2] + 100 };
        let record = seen(7, 0x218, 1, 0);
        save(&to, &record, &[piece("block-a", "aa", 60), piece("stage0-code", "bb", 30)]);
        // The same first piece (there already) and other code, 30 bytes
        // past the cap.
        save(&to, &record, &[piece("block-a", "aa", 60), piece("stage0-code", "cc", 30)]);
        let after = counts();
        assert_eq!([0, 1, 2, 3].map(|i| after[i] - before[i]), [1, 2, 90, 1]);
        assert_eq!(std::fs::read(folder.join("218-block-a-aa.bin")).unwrap(), vec![9; 60]);
        assert!(folder.join("218-stage0-code-bb.bin").exists() && !folder.join("218-stage0-code-cc.bin").exists());
        let list = std::fs::read_to_string(folder.join("descriptions.txt")).unwrap();
        let lines: Vec<&str> = list.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("#7 of 0x218: ") && lines[1].starts_with("#7 of 0x218 (pieces left out): "), "{list}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
        // A file of the name but not the size is a write that was cut: it
        // is written anew, whole, and counted; nothing temporary is left.
        std::fs::write(folder.join("218-block-b-dd.bin"), [1, 2, 3]).unwrap();
        let to = Save { folder: folder.clone(), most_bytes: u64::MAX };
        save(&to, &record, &[piece("block-b", "dd", 40)]);
        assert_eq!(std::fs::read(folder.join("218-block-b-dd.bin")).unwrap(), vec![9; 40]);
        let last = counts();
        assert_eq!([0, 1, 2, 3].map(|i| last[i] - after[i]), [1, 1, 40, 0]);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 4);
        // A file that cannot be written is not counted as saved.
        std::fs::create_dir(folder.join("218-block-b-ee.bin")).unwrap();
        save(&to, &record, &[piece("block-b", "ee", 40)]);
        let failed = counts();
        assert_eq!([0, 1, 2, 3].map(|i| failed[i] - last[i]), [0, 0, 0, 1]);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 5);
        let _ = std::fs::remove_dir_all(&folder);
    }
}