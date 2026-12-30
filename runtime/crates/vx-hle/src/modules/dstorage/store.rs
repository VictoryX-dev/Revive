//! The decoded-result store: the bytes a BCPack request with a file source
//! decoded to, kept across runs so that the same request again is a read
//! of the store and a copy, with no inflate and no BCPack decode.
//!
//! An entry is keyed by what decides its bytes: the file as the title
//! opened it (its path, size and modification time), the source offset and
//! size, the size between the zlib and BCPack stages (with zlib), the
//! options' decoding bits and the destination size. A request from a
//! memory source is never served, and a decode that failed is never
//! stored.
//!
//! Two files in `dstorage` of the cache: `data.bin`, records appended one
//! after another (magic, path length, key, path, decoded bytes), and
//! `index.bin`, one fixed record per entry (key, where its data record
//! starts, its lengths, the decoded bytes' CRC-32, the record's own CRC-32),
//! written after the data record. Both start with the store's identity: a
//! magic and the BLAKE3 of the store's format, the BCPack decoder's source
//! and tables, and this module's sources; another identity empties both.
//! At the start the index is read whole: a record whose CRC fails or that
//! points past the data is ignored, a torn record at the end and data no
//! record names (a run killed while writing) are cut off. A hit reads the
//! record and checks its magic, key, path and CRC before it is served; one
//! that fails is dropped from the index and decoded again.
//!
//! Entries are written by one thread from a queue of at most 256 MiB of
//! decoded bytes; a result that does not fit is not stored (counted). One
//! result per key waits there: the same one again, or one the store has, is
//! not copied. The store stops taking entries at
//! `REVIVE_DSTORAGE_CACHE_GB` of data (256 by default).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::hash::{Hash, Hasher};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};

use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB};

/// `REVIVE_DSTORAGE_CACHE_CHECK=1`, diagnostics builds: a hit is decoded
/// as well and the two compared.
pub(crate) fn check() -> bool {
    static CHECK: OnceLock<bool> = OnceLock::new();
    cfg!(feature = "diagnostics")
        && *CHECK.get_or_init(|| std::env::var_os("REVIVE_DSTORAGE_CACHE_CHECK").is_some_and(|v| v == "1"))
}

const MAGIC: &[u8; 16] = b"larp dstorage\0\0\0";
/// The layout of the two files.
const FORMAT: u32 = 1;
/// Magic and identity.
const HEADER: u64 = 48;
const KEY: usize = 48;
/// Key, data offset, path length, decoded length, decoded CRC, own CRC.
const INDEX_RECORD: usize = KEY + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LDSR");
/// Magic, path length, key.
const RECORD_HEAD: usize = 4 + 4 + KEY;
/// Decoded bytes waiting for the writer.
const QUEUE_BYTES: u64 = 256 << 20;
const DEFAULT_CAP_GB: u64 = 256;
/// Largest thread-local read/write scratch buffer retained between requests.
const SCRATCH_RETAIN_CAP: usize = super::SCRATCH_RETAIN_MAX;
/// Payloads up to this size are merged with their record header into one write.
const WRITE_MERGE_MAX: usize = 64 << 10;
/// Maximum entries and payload bytes coalesced into one index write + index lock
/// (adapted from `skuza-oss/vodka` `#470`, GPL-3.0-or-later).
const WRITE_BATCH_MAX: usize = 32;
const WRITE_BATCH_BYTES: usize = 16 << 20;
/// Records read per chunk when loading `index.bin` at startup (~64 KiB).
const INDEX_CHUNK_RECORDS: usize = 910;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

/// Cache-line-isolated wrapper to prevent false sharing between read-mostly
/// state flags, the hot `PENDING` byte counter, and worker/writer counters.
#[repr(align(64))]
struct Aligned<T>(T);

impl<T> std::ops::Deref for Aligned<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

/// Not opened yet, being read, serving, or failed to open (nothing served
/// or stored). Read-mostly flags isolated from frequently mutated counters.
const OFF: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;
static STATE: Aligned<AtomicU8> = Aligned(AtomicU8::new(OFF));
static FULL: AtomicBool = AtomicBool::new(false);
/// Hot cross-thread queue depth shared between dstorage workers and writer.
static PENDING: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));

// Worker-updated counts since the last report, on their own cache line(s).
static HITS: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));
static HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static BAD: AtomicU64 = AtomicU64::new(0);
static MEMORY: AtomicU64 = AtomicU64::new(0);
static UNREADY: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_FILE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static OVER_CAP: AtomicU64 = AtomicU64::new(0);
static CHECKED: AtomicU64 = AtomicU64::new(0);
static DIFFERENT: AtomicU64 = AtomicU64::new(0);

// The writer's counts and the store size, isolated from the workers' hot
// counters (a worker adds to `DUPLICATES` only where it saves a copy).
static STORED: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));
static STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static DUPLICATES: AtomicU64 = AtomicU64::new(0);
static DATA_END: AtomicU64 = AtomicU64::new(0);

/// The keys whose results are held for the writer ([`Claim`]).
static CLAIMED: Mutex<rustc_hash::FxHashSet<Key>> =
    Mutex::new(rustc_hash::FxHashSet::with_hasher(rustc_hash::FxBuildHasher));

// A growing map only stalls readers of the same shard. Adapted from
// @fantastic-candy (`skuza-oss/vodka#2181`, GPL-3.0-or-later) for the batched writer.
const SHARD_BITS: u32 = 4;
const INDEX_SHARDS: usize = 1 << SHARD_BITS;
type IndexMap = rustc_hash::FxHashMap<Key, Loc>;

struct Store {
    data: PathBuf,
    cap: u64,
    /// By the exact 48-byte request key: where the entry's data record is,
    /// sharded across 16 locks so batch publication only stalls 1/16 of readers.
    index: [RwLock<IndexMap>; INDEX_SHARDS],
    entries: AtomicU64,
    #[cfg(test)]
    checksummed_bytes: AtomicU64,
    /// Cleared under the queue lock if startup or a write fails.
    writing: AtomicBool,
    queue: Mutex<VecDeque<Entry>>,
    wake: Condvar,
}

impl Store {
    fn new(dir: &Path, cap: u64) -> Self {
        Self {
            data: dir.join("data.bin"),
            cap,
            index: std::array::from_fn(|_| RwLock::new(IndexMap::default())),
            entries: AtomicU64::new(0),
            #[cfg(test)]
            checksummed_bytes: AtomicU64::new(0),
            writing: AtomicBool::new(true),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        }
    }

    fn shard(&self, key: &Key) -> &RwLock<IndexMap> {
        &self.index[key.shard()]
    }

    fn lookup(&self, key: &Key) -> Option<Loc> {
        self.shard(key)
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied()
    }

    fn evict(&self, key: &Key, bad: Loc) {
        let mut index = self.shard(key).write().unwrap_or_else(|e| e.into_inner());
        // A delayed failure must not remove a newer replacement.
        if index.get(key) == Some(&bad) {
            index.remove(key);
            self.entries.fetch_sub(1, Relaxed);
        }
    }

    fn payload_crc(&self, bytes: &[u8]) -> u32 {
        #[cfg(test)]
        self.checksummed_bytes
            .fetch_add(bytes.len() as u64, Relaxed);
        vx_formats::deflate::crc32(0, bytes)
    }

    fn enqueue(&self, entry: Entry) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        // The writer can stop between `keep` and `put`.
        if !self.writing.load(Acquire) {
            return;
        }
        queue.push_back(entry);
        drop(queue);
        self.wake.notify_one();
    }

    /// Workers can queue results while the index loads, even before a writer
    /// starts. Close admission and detach the queue in one critical section.
    fn stop_writing(&self) {
        let abandoned = {
            let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            self.writing.store(false, Release);
            std::mem::take(&mut *queue)
        };
        // Drop the payloads and give back their byte and key claims outside the lock.
        drop(abandoned);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Loc {
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(&self) -> u64 {
        (RECORD_HEAD + self.path_len as usize + self.len as usize) as u64
    }
}

struct Entry {
    key: Key,
    path: Box<str>,
    bytes: Kept,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn parse_cap_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        .saturating_mul(1 << 30)
}

/// Keeps decoded results in `dir` (a folder of the cache) across runs. The
/// store is read on a thread of its own; until it is, nothing is served.
pub(crate) fn open(dir: PathBuf) {
    let cap = parse_cap_bytes(std::env::var("REVIVE_DSTORAGE_CACHE_GB").ok().as_deref());
    let store = Store::new(&dir, cap);
    if STORE.set(store).is_err() {
        return;
    }
    let Some(store) = STORE.get() else { return };
    STATE.store(LOADING, Release);
    let started = std::thread::Builder::new()
        .name("dstorage store".into())
        .spawn(move || {
            #[cfg(windows)]
            // SAFETY: pseudo-handle is valid for the current thread; keep cache I/O below title threads.
            unsafe {
                windows_sys::Win32::System::Threading::SetThreadPriority(
                    windows_sys::Win32::System::Threading::GetCurrentThread(),
                    windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL,
                );
            }
            crate::modules::placement::background_thread();
            match load(store, &dir) {
                Ok(files) => {
                    STATE.store(READY, Release);
                    write(store, files);
                }
                Err(error) => {
                    store.stop_writing();
                    STATE.store(FAILED, Release);
                    tracing::warn!(dir = %dir.display(), %error, "dstorage store: cannot be opened; nothing is stored or served");
                }
            }
        });
    if started.is_err() {
        store.stop_writing();
        STATE.store(FAILED, Release);
    }
}

/// The store's identity: its format and the decoder (its source and
/// tables), which fix an entry's bytes. A change to what a key means or
/// to the stages before the decoder (`super::unpacked_source`) raises
/// [`FORMAT`].
fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&FORMAT.to_le_bytes());
    for part in vx_formats::bcpack::IDENTITY {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    // the A/B switch changes what the decoder writes for BC7
    hash.update(&[u8::from(vx_formats::bcpack::old_bc7_reading())]);
    *hash.finalize().as_bytes()
}

/// The open data and index files and where each ends.
struct Files {
    data: std::fs::File,
    index: std::fs::File,
    data_end: u64,
    index_end: u64,
}

fn read_all_at(file: &std::fs::File, mut out: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !out.is_empty() {
        match file.seek_read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

/// Opens the two files (emptied if another identity made them) and reads
/// the index.
fn load(store: &Store, dir: &Path) -> std::io::Result<Files> {
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            // A second process does not write the same store.
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(name))
    };
    let (data, index) = (open("data.bin")?, open("index.bin")?);
    let mut header = [0u8; HEADER as usize];
    header[..16].copy_from_slice(MAGIC);
    header[16..].copy_from_slice(&identity());
    let ours = |file: &std::fs::File| {
        let mut found = [0u8; HEADER as usize];
        read_all_at(file, &mut found, 0).is_ok() && found == header
    };
    if !(ours(&data) && ours(&index)) {
        let had = data.metadata()?.len();
        data.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&data, &header, 0)?;
        write_all_at(&index, &header, 0)?;
        tracing::info!(
            dir = %dir.display(),
            emptied_mb = had >> 20,
            "dstorage store: new (another decoder, format or none before)"
        );
        return Ok(Files {
            data,
            index,
            data_end: HEADER,
            index_end: HEADER,
        });
    }
    let data_len = data.metadata()?.len();
    let index_len = index.metadata()?.len();
    let whole = (index_len - HEADER) as usize / INDEX_RECORD;
    let mut maps: [IndexMap; INDEX_SHARDS] = std::array::from_fn(|_| {
        IndexMap::with_capacity_and_hasher(whole / INDEX_SHARDS, Default::default())
    });
    let (mut data_end, mut bad) = (HEADER, 0u64);
    let mut chunk = vec![0u8; INDEX_CHUNK_RECORDS.min(whole.max(1)) * INDEX_RECORD];
    let mut remaining = whole;
    let mut at = HEADER;
    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(&index, &mut chunk[..bytes], at)?;
        for record in chunk[..bytes].chunks_exact(INDEX_RECORD) {
            let word = |off: usize| u32::from_le_bytes(record[off..off + 4].try_into().unwrap_or_default());
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                offset: u64::from_le_bytes(record[KEY..KEY + 8].try_into().unwrap_or_default()),
                path_len: word(KEY + 8),
                len: word(KEY + 12),
                crc: word(KEY + 16),
            };
            if vx_formats::deflate::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < HEADER
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                bad += 1;
                continue;
            }
            let key = Key(record[..KEY].try_into().unwrap_or([0; KEY]));
            // A later record of a key (one stored again after a bad read) wins.
            maps[key.shard()].insert(key, loc);
            data_end = data_end.max(loc.offset + loc.record_len());
        }
        remaining -= take;
        at += bytes as u64;
    }
    let index_end = HEADER + (whole * INDEX_RECORD) as u64;
    if index_len > index_end {
        index.set_len(index_end)?;
    }
    if data_len > data_end {
        data.set_len(data_end)?;
    }
    let entries: usize = maps.iter().map(IndexMap::len).sum();
    store.entries.store(entries as u64, Relaxed);
    DATA_END.store(data_end, Relaxed);
    tracing::info!(
        dir = %dir.display(),
        entries,
        mb = data_end >> 20,
        cap_gb = store.cap >> 30,
        bad_records = bad,
        torn_index_bytes = index_len - index_end,
        unindexed_data_bytes = data_len - data_end,
        "dstorage store: read"
    );
    // `open()` publishes READY only after all shards are populated.
    for (shard, map) in store.index.iter().zip(maps) {
        *shard.write().unwrap_or_else(|e| e.into_inner()) = map;
    }
    Ok(Files {
        data,
        index,
        data_end,
        index_end,
    })
}

#[cfg(test)]
enum WriteOutcome {
    Stored,
    Duplicate,
}

/// Use the production batched writer for single-record round-trip fixtures too.
#[cfg(test)]
fn append_entry(
    store: &Store,
    files: &mut Files,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
) -> std::io::Result<WriteOutcome> {
    let before = files.index_end;
    append_batch(
        store,
        files,
        std::slice::from_ref(entry),
        write_buf,
        &mut Vec::new(),
    )?;
    assert!(store.lookup(&entry.key).is_some());
    Ok(if files.index_end == before {
        WriteOutcome::Duplicate
    } else {
        WriteOutcome::Stored
    })
}

/// Appends a batch of entries to `files` and publishes them into `store.index`
/// with one `index.bin` write and one write lock per affected shard, preserving
/// the exact on-disk format and crash-recovery ordering (`data.bin` records
/// always land before their `index.bin` records).
/// Adapted from `skuza-oss/vodka` `#470` / `#2181` / `#2260` (GPL-3.0-or-later).
fn append_batch(
    store: &Store,
    files: &mut Files,
    batch: &[Entry],
    write_buf: &mut Vec<u8>,
    index_buf: &mut Vec<u8>,
) -> std::io::Result<()> {
    let mut duplicates = 0u64;
    let mut over_cap = 0u64;
    let mut oversized = 0u64;
    let mut pending: Vec<&Entry> = Vec::with_capacity(batch.len());
    for entry in batch {
        if store.lookup(&entry.key).is_some()
            || pending.iter().any(|earlier| earlier.key == entry.key)
        {
            duplicates += 1;
        } else {
            pending.push(entry);
        }
    }
    if duplicates > 0 {
        DUPLICATES.fetch_add(duplicates, Relaxed);
    }
    if pending.is_empty() {
        return Ok(());
    }

    index_buf.clear();
    index_buf.reserve(pending.len() * INDEX_RECORD);
    let mut committed: Vec<(Key, Loc)> = Vec::with_capacity(pending.len());
    let mut next_data_end = files.data_end;
    let mut stored_bytes = 0u64;

    for entry in pending {
        let bytes = &entry.bytes.0;
        let (Ok(path_len), Ok(len)) = (u32::try_from(entry.path.len()), u32::try_from(bytes.len())) else {
            oversized += 1;
            continue;
        };
        let head_len = RECORD_HEAD + entry.path.len();
        // @hodenbaer (`skuza-oss/vodka#2260`): reject before scanning the
        // payload CRC-32, but keep trying smaller records in this batch.
        if next_data_end.saturating_add(head_len as u64 + u64::from(len)) > store.cap {
            over_cap += 1;
            continue;
        }
        let loc = Loc {
            offset: next_data_end,
            path_len,
            len,
            crc: store.payload_crc(bytes),
        };
        let merge = bytes.len() <= WRITE_MERGE_MAX;
        write_buf.clear();
        write_buf.reserve(if merge { head_len + bytes.len() } else { head_len });
        write_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
        write_buf.extend_from_slice(&loc.path_len.to_le_bytes());
        write_buf.extend_from_slice(&entry.key.0);
        write_buf.extend_from_slice(entry.path.as_bytes());
        if merge {
            write_buf.extend_from_slice(bytes);
            write_all_at(&files.data, write_buf, loc.offset)?;
        } else {
            write_all_at(&files.data, write_buf, loc.offset)?;
            write_all_at(&files.data, bytes, loc.offset + head_len as u64)?;
        }
        let mut record = [0u8; INDEX_RECORD];
        record[..KEY].copy_from_slice(&entry.key.0);
        record[KEY..KEY + 8].copy_from_slice(&loc.offset.to_le_bytes());
        record[KEY + 8..KEY + 12].copy_from_slice(&loc.path_len.to_le_bytes());
        record[KEY + 12..KEY + 16].copy_from_slice(&loc.len.to_le_bytes());
        record[KEY + 16..KEY + 20].copy_from_slice(&loc.crc.to_le_bytes());
        let own = vx_formats::deflate::crc32(0, &record[..INDEX_RECORD - 4]);
        record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());
        index_buf.extend_from_slice(&record);
        next_data_end += loc.record_len();
        stored_bytes += u64::from(loc.len);
        committed.push((entry.key, loc));
    }

    if write_buf.capacity() > SCRATCH_RETAIN_CAP {
        *write_buf = Vec::new();
    }
    if over_cap > 0 {
        if !FULL.swap(true, Relaxed) {
            tracing::debug!(
                cap_gb = store.cap >> 30,
                "dstorage store: full (REVIVE_DSTORAGE_CACHE_GB); nothing more is stored"
            );
        }
        OVER_CAP.fetch_add(over_cap, Relaxed);
    }
    if oversized > 0 {
        DROPPED.fetch_add(oversized, Relaxed);
    }
    if committed.is_empty() {
        return Ok(());
    }

    write_all_at(&files.index, index_buf, files.index_end)?;
    files.data_end = next_data_end;
    files.index_end += index_buf.len() as u64;
    let stored_count = committed.len() as u64;
    // Only reorder the in-memory publication, after both writes succeed.
    // Never hold two shard locks, including during a resize.
    committed.sort_unstable_by_key(|(key, _)| key.shard());
    for group in committed.chunk_by(|a, b| a.0.shard() == b.0.shard()) {
        let mut index = store
            .shard(&group[0].0)
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let before = index.len();
        index.extend(group.iter().copied());
        store
            .entries
            .fetch_add((index.len() - before) as u64, Relaxed);
    }
    STORED.fetch_add(stored_count, Relaxed);
    STORED_BYTES.fetch_add(stored_bytes, Relaxed);
    DATA_END.store(files.data_end, Relaxed);
    Ok(())
}

/// Drains a FIFO prefix of up to [`WRITE_BATCH_MAX`] entries / [`WRITE_BATCH_BYTES`]
/// bytes. A single entry larger than the budget still makes progress alone.
fn take_batch(queue: &mut VecDeque<Entry>, batch: &mut Vec<Entry>) {
    let mut bytes = 0usize;
    let mut count = 0usize;
    for entry in queue.iter().take(WRITE_BATCH_MAX) {
        let next = bytes + entry.bytes.0.len();
        if count != 0 && next > WRITE_BATCH_BYTES {
            break;
        }
        bytes = next;
        count += 1;
    }
    batch.extend(queue.drain(..count));
}

/// The writer: drains queued entries in batches, writes `data.bin` records
/// first, flushes all `index.bin` records in one write, then publishes them
/// under a single index write lock. Stops cleanly after any write error so
/// late-enqueued entries do not overwrite or spam logs.
fn write(store: &Store, mut files: Files) {
    let mut write_buf = Vec::new();
    let mut index_buf = Vec::new();
    let mut batch = Vec::with_capacity(WRITE_BATCH_MAX);
    loop {
        batch.clear();
        {
            let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !store.writing.load(Acquire) {
                    return;
                }
                if !queue.is_empty() {
                    take_batch(&mut queue, &mut batch);
                    break;
                }
                queue = store.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        }
        if let Err(error) = append_batch(store, &mut files, &batch, &mut write_buf, &mut index_buf) {
            tracing::warn!(%error, "dstorage store: a write failed; nothing more is stored in this run");
            store.stop_writing();
            return;
        }
    }
}

/// A file the title opened, as the store tells it apart: its path as the
/// title gave it (lower case), its size and its modification time.
pub(crate) struct FileId {
    path: Box<str>,
    path_hash: u64,
    size: u64,
    time: u64,
}

impl FileId {
    pub(crate) fn of(path: &str, file: &std::fs::File) -> Option<FileId> {
        let meta = file.metadata().ok()?;
        let path: Box<str> = path.to_lowercase().into();
        Some(FileId {
            path_hash: fnv(path.as_bytes()),
            path,
            size: meta.file_size(),
            time: meta.last_write_time(),
        })
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What decides a request's decoded bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY]);

impl Hash for Key {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for chunk in self.0.chunks_exact(8) {
            state.write_u64(u64::from_le_bytes(chunk.try_into().unwrap_or_default()));
        }
    }
}

impl Key {
    fn shard(&self) -> usize {
        // Mix path and aligned offset. The full key still decides equality.
        let path = u64::from_le_bytes(self.0[..8].try_into().unwrap());
        let offset = u64::from_le_bytes(self.0[24..32].try_into().unwrap());
        ((path ^ offset).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - SHARD_BITS)) as usize
    }

    fn of(file: &FileId, request: &Request) -> Key {
        let mut key = [0u8; KEY];
        let decoding = request.options & (ZLIB | BCPACK);
        let intermediate = if decoding & ZLIB != 0 { request.intermediate_size } else { 0 };
        let words = [file.path_hash, file.size, file.time, request.offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let small = [request.source_size, intermediate, request.destination_size, decoding as u32];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Key(key)
    }
}

/// A request the store could serve or keep.
pub(crate) struct Wanted<'a> {
    key: Key,
    file: &'a FileId,
}

/// The store's interest in a request: a BCPack request (with or without
/// zlib) from a file the store can tell apart, while the store is open.
/// zlib alone is not stored: its inflate is a small part of the requests'
/// time, and a hit would read more bytes than the source it saves.
pub(crate) fn wanted<'a>(request: &Request, file: Option<&'a FileId>) -> Option<Wanted<'a>> {
    if request.options & BCPACK == 0 {
        return None;
    }
    match STATE.load(Acquire) {
        LOADING | READY => {}
        _ => return None,
    }
    if request.options & MEMORY_SOURCE != 0 {
        MEMORY.fetch_add(1, Relaxed);
        return None;
    }
    let Some(file) = file else {
        UNKNOWN_FILE.fetch_add(1, Relaxed);
        return None;
    };
    Some(Wanted {
        key: Key::of(file, request),
        file,
    })
}

/// Per-thread reader handle and reusable scratch buffer for cache hits.
struct Reader {
    open: Option<(PathBuf, std::fs::File)>,
    scratch: Vec<u8>,
}

impl Reader {
    const fn new() -> Self {
        Self {
            open: None,
            scratch: Vec::new(),
        }
    }

    fn file_for(&mut self, path: &Path) -> Option<&std::fs::File> {
        let matches = self.open.as_ref().is_some_and(|(p, _)| p == path);
        if !matches {
            self.open = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(super::io::ASYNC_FILE_FLAGS)
                .open(path)
                .ok()
                .map(|file| (path.to_path_buf(), file));
        }
        self.open.as_ref().map(|(_, file)| file)
    }

    /// Cache reads are optional. Use the worker scratch growth policy, but
    /// treat an allocation failure as a transient miss.
    fn take_scratch(&mut self, need: usize) -> Result<Vec<u8>, Unread> {
        if self.scratch.len() >= need {
            return Ok(std::mem::take(&mut self.scratch));
        }
        let size = match super::grown_scratch(self.scratch.capacity(), need) {
            Some(size) => {
                self.scratch = Vec::new();
                size
            }
            None => need,
        };
        let mut buf = Vec::new();
        buf.try_reserve_exact(size).map_err(|_| Unread::Busy)?;
        buf.resize(size, 0);
        Ok(buf)
    }

    fn return_scratch(&mut self, buf: Vec<u8>) {
        if buf.capacity() <= SCRATCH_RETAIN_CAP && buf.capacity() > self.scratch.capacity() {
            self.scratch = buf;
        }
    }
}

thread_local! {
    static READER: RefCell<Reader> = const { RefCell::new(Reader::new()) };
}

/// A stored result read back: the thread-local scratch buffer returned on
/// drop, and the slice of decoded bytes inside it.
pub(crate) struct Stored {
    record: Vec<u8>,
    start: usize,
    end: usize,
}

impl Stored {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.record[self.start..self.end]
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.record);
        if buf.capacity() <= SCRATCH_RETAIN_CAP && !buf.is_empty() {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut() {
                    reader.return_scratch(buf);
                }
            });
        }
    }
}

/// Why a stored result was not served: this thread has no handle on the
/// data file, the read ran short of memory or system resources (the entry may
/// be good and stays), or the record did not check (dropped from the index).
enum Unread {
    NoReader,
    Busy,
    Bad,
}

impl Unread {
    /// Dropping an entry for a passing shortage would have it decoded,
    /// copied and appended a second time, just when memory is short.
    fn from_error(error: &std::io::Error) -> Self {
        if super::transient_read_error(error) { Unread::Busy } else { Unread::Bad }
    }
}

/// The one result of a key that may be held for the writer; given back when
/// dropped, which for a stored result is after its entry is in the index.
struct Claim(Key);

impl Claim {
    fn take(key: Key) -> Option<Claim> {
        // `then`, not `then_some`: a `Claim` made for a key already claimed
        // would give the other holder's claim back when dropped.
        CLAIMED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key)
            .then(|| Claim(key))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// Decoded bytes held for the writer; their room in its queue and their
/// key's claim are given back when they are dropped.
pub(crate) struct Kept(Vec<u8>, Option<Claim>);

impl Drop for Kept {
    fn drop(&mut self) {
        PENDING.fetch_sub(self.0.len() as u64, Relaxed);
        drop(self.1.take());
    }
}

impl Wanted<'_> {
    /// The stored result, checked, if there is one.
    pub(crate) fn get(&self) -> Option<Stored> {
        if STATE.load(Acquire) != READY {
            UNREADY.fetch_add(1, Relaxed);
            return None;
        }
        let store = STORE.get()?;
        self.get_from(store)
    }

    fn get_from(&self, store: &Store) -> Option<Stored> {
        let Some(loc) = store.lookup(&self.key) else {
            MISSES.fetch_add(1, Relaxed);
            return None;
        };
        match self.read(store, loc) {
            Ok(stored) => {
                HITS.fetch_add(1, Relaxed);
                HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
                Some(stored)
            }
            Err(why) => {
                self.unread(store, loc, &why);
                None
            }
        }
    }

    /// Counts a result that was not served, and drops a bad one's entry.
    fn unread(&self, store: &Store, loc: Loc, why: &Unread) {
        match why {
            Unread::NoReader | Unread::Busy => {
                UNREADY.fetch_add(1, Relaxed);
            }
            Unread::Bad => {
                BAD.fetch_add(1, Relaxed);
                store.evict(&self.key, loc);
            }
        }
    }

    /// Reads and checks the record at `loc`, through this thread's own
    /// handle on the data file and reusable scratch buffer.
    fn read(&self, store: &Store, loc: Loc) -> Result<Stored, Unread> {
        let need = loc.record_len() as usize;
        let (mut record, read) = READER.with(|cell| {
            let mut reader = cell.borrow_mut();
            let mut record = reader.take_scratch(need)?;
            let Some(file) = reader.file_for(&store.data) else {
                reader.return_scratch(record);
                return Err(Unread::NoReader);
            };
            let read = super::io::read_exact_at(file, &mut record[..need], loc.offset);
            Ok((record, read))
        })?;
        let start = RECORD_HEAD + loc.path_len as usize;
        let slice = &record[..need];
        let ok = read.is_ok()
            && slice[..4] == RECORD_MAGIC.to_le_bytes()
            && slice[4..8] == loc.path_len.to_le_bytes()
            && slice[8..RECORD_HEAD] == self.key.0
            && slice[RECORD_HEAD..start] == *self.file.path.as_bytes()
            && vx_formats::deflate::crc32(0, &slice[start..]) == loc.crc;
        if ok {
            Ok(Stored { record, start, end: need })
        } else {
            READER.with(|cell| cell.borrow_mut().return_scratch(std::mem::take(&mut record)));
            Err(read.err().map_or(Unread::Bad, |error| Unread::from_error(&error)))
        }
    }

    /// A copy of `bytes` for the writer, if its queue has room for them and
    /// neither it nor the store has this result already.
    pub(crate) fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        let store = STORE.get()?;
        if !store.writing.load(Acquire) {
            return None;
        }
        if FULL.load(Relaxed) {
            OVER_CAP.fetch_add(1, Relaxed);
            return None;
        }
        self.keep_in(store, bytes)
    }

    fn keep_in(&self, store: &Store, bytes: &[u8]) -> Option<Kept> {
        // Claimed before the lookup: the writer publishes an entry before its
        // claim is given back, so a result it has is seen by one or the other.
        let claim = Claim::take(self.key);
        if claim.is_none() || store.lookup(&self.key).is_some() {
            DUPLICATES.fetch_add(1, Relaxed);
            return None;
        }
        let n = bytes.len() as u64;
        if PENDING.fetch_add(n, Relaxed) + n > QUEUE_BYTES {
            PENDING.fetch_sub(n, Relaxed);
            DROPPED.fetch_add(1, Relaxed);
            return None;
        }
        // The copy is optional: with no memory for it the result is not
        // stored, instead of an abort.
        let mut copy = Vec::new();
        if copy.try_reserve_exact(bytes.len()).is_err() {
            PENDING.fetch_sub(n, Relaxed);
            DROPPED.fetch_add(1, Relaxed);
            return None;
        }
        copy.extend_from_slice(bytes);
        Some(Kept(copy, claim))
    }

    /// Hands a request's decoded bytes (its decode and destination done) to
    /// the writer.
    pub(crate) fn put(self, bytes: Kept) {
        let Some(store) = STORE.get() else { return };
        store.enqueue(Entry {
            key: self.key,
            path: self.file.path.clone(),
            bytes,
        });
    }

    /// The check's result: the stored bytes against a decode of the same
    /// request (`None`: the decode failed). The first mismatches are said.
    pub(crate) fn checked(&self, request: &Request, stored: &[u8], decoded: Option<&[u8]>) {
        CHECKED.fetch_add(1, Relaxed);
        if decoded == Some(stored) {
            return;
        }
        let n = DIFFERENT.fetch_add(1, Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            let first = decoded.map(|d| d.iter().zip(stored).position(|(a, b)| a != b));
            tracing::warn!(
                mismatches = n,
                path = &*self.file.path,
                offset = request.offset,
                source_size = request.source_size,
                destination_size = request.destination_size,
                options = format_args!("{:#x}", request.options),
                stored = stored.len(),
                decoded = ?decoded.map(<[u8]>::len),
                first_difference = ?first,
                "dstorage store: a stored result differs from its decode"
            );
        }
    }
}

/// The store's line of the diagnostics report.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    let state = match STATE.load(Acquire) {
        OFF => "off",
        LOADING => "being read",
        READY if FULL.load(Relaxed) => "full",
        READY if STORE.get().is_some_and(|s| !s.writing.load(Acquire)) => "on, not writing",
        READY => "on",
        _ => "failed",
    };
    let mb = |b: u64| b as f64 / 1e6;
    tracing::debug!(
        "dstorage store ({state}): BCPack requests served {} ({:.1} MB), not found {}, bad entries {}, \
         not looked up: memory source {}, store not readable {}, file not known {}; stored {} ({:.1} MB), \
         already stored or queued {}, not stored: no room for the writer's copy {}, over the cap {}; in the store {} entries, \
         {:.2} GB; checked {}, different {}",
        take(&HITS),
        mb(take(&HIT_BYTES)),
        take(&MISSES),
        take(&BAD),
        take(&MEMORY),
        take(&UNREADY),
        take(&UNKNOWN_FILE),
        take(&STORED),
        mb(take(&STORED_BYTES)),
        take(&DUPLICATES),
        take(&DROPPED),
        take(&OVER_CAP),
        STORE.get().map_or(0, |s| s.entries.load(Relaxed)),
        DATA_END.load(Relaxed) as f64 / 1e9,
        take(&CHECKED),
        take(&DIFFERENT),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "vx-dstorage-store-{label}-{}-{stamp}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut()
                    && reader.open.as_ref().is_some_and(|(p, _)| p.starts_with(&self.0))
                {
                    reader.open = None;
                }
            });
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fake_file(path: &str) -> FileId {
        let lower: Box<str> = path.to_lowercase().into();
        FileId {
            path_hash: fnv(lower.as_bytes()),
            path: lower,
            size: 123_456,
            time: 789_012,
        }
    }

    fn fake_key(file: &FileId, offset: u64, len: u32) -> Key {
        let req = Request {
            options: BCPACK,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: len,
            source: std::ptr::null(),
            offset,
            source_size: len / 2,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        Key::of(file, &req)
    }

    fn make_entry(file: &FileId, offset: u64, payload: Vec<u8>) -> Entry {
        let key = fake_key(file, offset, payload.len() as u32);
        PENDING.fetch_add(payload.len() as u64, Relaxed);
        Entry {
            key,
            path: file.path.clone(),
            bytes: Kept(payload, None),
        }
    }

    #[test]
    fn cap_parsing_saturates_without_overflow() {
        assert_eq!(parse_cap_bytes(None), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("0")), 0);
        assert_eq!(parse_cap_bytes(Some(" 64 ")), 64 << 30);
        assert_eq!(parse_cap_bytes(Some("not-a-number")), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("18446744073709551615")), u64::MAX);
    }

    #[test]
    fn roundtrip_write_reload_and_read_small_and_large_entries() {
        let dir = TempDir::new("roundtrip");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("G:\\data\\textures.pak");

        let small: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(31) & 0xff) as u8).collect();
        let large: Vec<u8> = (0..(WRITE_MERGE_MAX + 8192))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();

        let e_small = make_entry(&file, 0x1000, small.clone());
        // Same archive and offset share a shard; sizes still distinguish keys.
        let e_large = make_entry(&file, 0x1000, large.clone());
        let mut write_buf = Vec::new();
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("write small"),
            WriteOutcome::Stored
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("dup small"),
            WriteOutcome::Duplicate
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_large, &mut write_buf).expect("write large"),
            WriteOutcome::Stored
        ));

        let w_small = Wanted { key: e_small.key, file: &file };
        let w_large = Wanted { key: e_large.key, file: &file };
        assert_eq!(w_small.get_from(&store).expect("hit small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&store).expect("hit large").bytes(), large.as_slice());

        // Append torn trailing bytes to both files and verify reload truncates cleanly.
        write_all_at(&files.index, &[0xAB; 13], files.index_end).expect("torn index");
        write_all_at(&files.data, &[0xCD; 77], files.data_end).expect("unindexed data");
        let expected_index_end = files.index_end;
        let expected_data_end = files.data_end;
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let reloaded_files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded_files.index_end, expected_index_end);
        assert_eq!(reloaded_files.data_end, expected_data_end);
        assert_eq!(w_small.get_from(&reloaded).expect("reloaded small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&reloaded).expect("reloaded large").bytes(), large.as_slice());
    }

    #[test]
    fn reader_scratch_buffer_reused_and_outlier_not_retained() {
        let dir = TempDir::new("scratch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\mips.pak");

        let normal = vec![0x5Au8; 256 << 10];
        let outlier = vec![0xA5u8; SCRATCH_RETAIN_CAP + 4096];
        let e_normal = make_entry(&file, 0x100, normal.clone());
        let e_outlier = make_entry(&file, 0x200, outlier.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_normal, &mut write_buf).expect("write normal");
        append_entry(&store, &mut files, &e_outlier, &mut write_buf).expect("write outlier");

        READER.with(|c| c.borrow_mut().scratch.clear());
        READER.with(|c| c.borrow_mut().scratch.shrink_to_fit());

        let w_normal = Wanted { key: e_normal.key, file: &file };
        let first_ptr = {
            let s = w_normal.get_from(&store).expect("first read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        let second_ptr = {
            let s = w_normal.get_from(&store).expect("second read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        assert_eq!(first_ptr, second_ptr, "steady-state cache hits must reuse the scratch buffer");

        let w_outlier = Wanted { key: e_outlier.key, file: &file };
        {
            let s = w_outlier.get_from(&store).expect("outlier read");
            assert_eq!(s.bytes(), outlier.as_slice());
            assert!(s.record.capacity() > SCRATCH_RETAIN_CAP);
        }
        let retained_cap = READER.with(|c| c.borrow().scratch.capacity());
        assert!(
            retained_cap <= SCRATCH_RETAIN_CAP,
            "oversized buffer ({retained_cap}) must not be retained in TLS"
        );
    }

    #[test]
    fn reader_allocation_failure_is_busy_and_preserves_normal_scratch() {
        let mut reader = Reader::new();
        reader.scratch = vec![0; 4096];
        let held = reader.scratch.as_ptr();
        // An impossible capacity reliably exercises the failure path without
        // exhausting the machine's memory.
        assert!(matches!(reader.take_scratch(usize::MAX), Err(Unread::Busy)));
        let normal = reader.take_scratch(2048).ok().expect("reuse normal scratch");
        assert_eq!(normal.as_ptr(), held);
    }

    #[test]
    fn reader_recovers_after_transient_open_failure() {
        let dir = TempDir::new("recover");
        let store = Store::new(&dir.0, 16 << 20);
        let file = fake_file("G:\\data\\transient.pak");
        let payload = vec![0x33u8; 4096];
        let entry = make_entry(&file, 0x400, payload.clone());
        let wanted = Wanted { key: entry.key, file: &file };

        // Before `data.bin` exists, `read` returns `NoReader` without permanently
        // poisoning the thread-local reader handle.
        let dummy_loc = Loc {
            offset: HEADER,
            path_len: file.path.len() as u32,
            len: payload.len() as u32,
            crc: vx_formats::deflate::crc32(0, &payload),
        };
        assert!(matches!(wanted.read(&store, dummy_loc), Err(Unread::NoReader)));

        // Once the store is created, the same thread immediately succeeds.
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("write entry");
        let stored = wanted.get_from(&store).expect("reader must recover and hit");
        assert_eq!(stored.bytes(), payload.as_slice());
    }

    #[test]
    fn corrupt_record_evicted_without_affecting_other_keys() {
        let dir = TempDir::new("corrupt");
        let store = Store::new(&dir.0, 16 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\crc.pak");

        let a = vec![0x11u8; 1024];
        let b = vec![0x22u8; 1024];
        let e_a = make_entry(&file, 0x10, a);
        let e_b = make_entry(&file, 0x20, b.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_a, &mut write_buf).expect("write a");
        append_entry(&store, &mut files, &e_b, &mut write_buf).expect("write b");

        // Flip one byte inside `a`'s payload.
        let loc_a = store.lookup(&e_a.key).unwrap();
        let payload_at = loc_a.offset + (RECORD_HEAD + loc_a.path_len as usize) as u64;
        write_all_at(&files.data, &[0xFF], payload_at).expect("corrupt a");

        let w_a = Wanted { key: e_a.key, file: &file };
        let w_b = Wanted { key: e_b.key, file: &file };
        assert!(w_a.get_from(&store).is_none());
        assert!(store.lookup(&e_a.key).is_none());
        assert_eq!(w_b.get_from(&store).expect("b intact").bytes(), b.as_slice());
    }

    #[test]
    fn a_result_is_copied_once_until_stored_and_again_after_eviction() {
        let dir = TempDir::new("claim");
        let store = Store::new(&dir.0, 1 << 20);
        let mut files = load(&store, &dir.0).unwrap();
        // Claims are the process's: a path no other test uses.
        let file = fake_file("claimed-once.pak");
        let payload = vec![0x44u8; 4096];
        let wanted = Wanted { key: fake_key(&file, 0x100, 4096), file: &file };
        let other = Wanted { key: fake_key(&file, 0x200, 4096), file: &file };

        let first = wanted.keep_in(&store, &payload).expect("first copy");
        assert!(wanted.keep_in(&store, &payload).is_none(), "already held");
        assert!(wanted.keep_in(&store, &payload).is_none(), "a refusal leaves the holder's claim");
        assert!(other.keep_in(&store, &payload).is_some(), "another key is not held back");
        // A request that fails after its copy does not keep the key.
        drop(first);
        let bytes = wanted.keep_in(&store, &payload).expect("claim given back");

        let entry = Entry { key: wanted.key, path: file.path.clone(), bytes };
        append_entry(&store, &mut files, &entry, &mut Vec::new()).unwrap();
        assert!(wanted.keep_in(&store, &payload).is_none(), "stored, still held");
        drop(entry);
        assert!(wanted.keep_in(&store, &payload).is_none(), "stored");
        assert_eq!(wanted.get_from(&store).unwrap().bytes(), payload.as_slice());

        store.evict(&wanted.key, store.lookup(&wanted.key).unwrap());
        assert!(wanted.keep_in(&store, &payload).is_some(), "an evicted result is stored again");
    }

    #[test]
    fn failed_startup_releases_queued_racing_and_late_results() {
        let store = Store::new(Path::new("unused"), 1 << 20);
        let file = fake_file("failed-startup.pak");
        let held = |offset| {
            let key = fake_key(&file, offset, 64);
            let wanted = Wanted { key, file: &file };
            let bytes = wanted.keep_in(&store, &[7; 64]).expect("held during load");
            Entry { key, path: file.path.clone(), bytes }
        };
        let (queued, racing, late) = (held(0), held(64), held(128));
        let keys = [queued.key, racing.key, late.key];
        store.enqueue(queued);
        assert!(Claim::take(keys[0]).is_none());
        std::thread::scope(|scope| {
            scope.spawn(|| store.enqueue(racing));
            store.stop_writing();
        });
        assert!(!store.writing.load(Acquire));
        assert!(Claim::take(keys[2]).is_none(), "late producer still owns its copy");
        store.enqueue(late);
        assert!(store.queue.lock().unwrap().is_empty());
        // Kept::drop returns PENDING bytes before releasing each key. Other
        // tests also use PENDING, so check only these requests' claims.
        for key in keys {
            assert!(Claim::take(key).is_some(), "a failed store retained a copy");
        }
    }

    #[test]
    fn a_resource_shortage_keeps_the_entry_and_a_short_file_drops_it() {
        let dir = TempDir::new("shortage");
        let store = Store::new(&dir.0, 1 << 20);
        let mut files = load(&store, &dir.0).unwrap();
        let file = fake_file("shortage.pak");
        let payload = vec![0x66u8; 4096];
        let entry = make_entry(&file, 0x100, payload.clone());
        append_entry(&store, &mut files, &entry, &mut Vec::new()).unwrap();
        let wanted = Wanted { key: entry.key, file: &file };
        let loc = store.lookup(&entry.key).unwrap();

        // ERROR_NO_SYSTEM_RESOURCES, ERROR_COMMITMENT_LIMIT.
        for code in [1450, 1455] {
            let why = Unread::from_error(&std::io::Error::from_raw_os_error(code));
            assert!(matches!(why, Unread::Busy));
            wanted.unread(&store, loc, &why);
        }
        assert_eq!(wanted.get_from(&store).expect("still served").bytes(), payload.as_slice());

        // ERROR_CRC is no passing shortage.
        assert!(matches!(
            Unread::from_error(&std::io::Error::from_raw_os_error(23)),
            Unread::Bad
        ));
        files.data.set_len(loc.offset + loc.record_len() - 1).unwrap();
        assert!(wanted.get_from(&store).is_none());
        assert!(store.lookup(&entry.key).is_none());
    }

    #[test]
    fn over_cap_skips_payload_crc_and_keeps_later_exact_fit() {
        let dir = TempDir::new("batch-cap");
        let file = fake_file("batch.pak");
        let batch = [
            make_entry(&file, 0x100, vec![1; 4096]),
            make_entry(&file, 0x200, vec![7; 64]),
        ];
        let cap = HEADER + (RECORD_HEAD + file.path.len() + 64) as u64;
        let store = Store::new(&dir.0, cap);
        let mut files = load(&store, &dir.0).unwrap();
        append_batch(&store, &mut files, &batch, &mut Vec::new(), &mut Vec::new()).unwrap();
        assert_eq!(files.data_end, cap);
        assert_eq!(store.checksummed_bytes.load(Relaxed), 64);
        assert_eq!(store.entries.load(Relaxed), 1);
        assert!(store.lookup(&batch[0].key).is_none());
        let hit = Wanted {
            key: batch[1].key,
            file: &file,
        };
        assert_eq!(hit.get_from(&store).unwrap().bytes(), &[7; 64]);
    }

    #[test]
    fn reads_legacy_format_one_with_unchanged_decoder_identity() {
        assert_eq!(FORMAT, 1);
        let mut hash = blake3::Hasher::new();
        hash.update(&1u32.to_le_bytes());
        for part in vx_formats::bcpack::IDENTITY {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part);
        }
        hash.update(&[u8::from(vx_formats::bcpack::old_bc7_reading())]);
        let decoder = hash.finalize();
        assert_eq!(&identity(), decoder.as_bytes());

        // Build a v1 pair independently of the current writer and shard layout.
        let dir = TempDir::new("legacy");
        let file = fake_file("v1.pak");
        let key = fake_key(&file, 0x1000, 4);
        let mut header = b"larp dstorage\0\0\0".to_vec();
        header.extend_from_slice(decoder.as_bytes());
        let mut data = header.clone();
        data.extend_from_slice(b"LDSR");
        data.extend_from_slice(&6u32.to_le_bytes());
        data.extend_from_slice(&key.0);
        data.extend_from_slice(b"v1.pakabcd");
        let mut record = key.0.to_vec();
        record.extend_from_slice(&48u64.to_le_bytes());
        record.extend_from_slice(&6u32.to_le_bytes());
        record.extend_from_slice(&4u32.to_le_bytes());
        record.extend_from_slice(&vx_formats::deflate::crc32(0, b"abcd").to_le_bytes());
        record.extend_from_slice(&vx_formats::deflate::crc32(0, &record).to_le_bytes());
        header.extend_from_slice(&record);
        std::fs::write(dir.0.join("data.bin"), &data).unwrap();
        std::fs::write(dir.0.join("index.bin"), &header).unwrap();
        let store = Store::new(&dir.0, 1 << 20);
        let files = load(&store, &dir.0).unwrap();
        assert_eq!(files.data_end, data.len() as u64);
        assert_eq!(files.index_end, header.len() as u64);
        let wanted = Wanted { key, file: &file };
        assert_eq!(wanted.get_from(&store).unwrap().bytes(), b"abcd");
    }

    #[test]
    fn shard_writes_allow_unrelated_hits_and_stale_evictions_cannot_remove_replacements() {
        let dir = TempDir::new("shards");
        let file = fake_file("aligned.pak");
        let store = Store::new(&dir.0, 1 << 20);
        let mut files = load(&store, &dir.0).unwrap();
        assert_eq!(store.index.len(), 16);
        let batch: Vec<_> = (0..16)
            .map(|shard| {
                let offset = (0..1024)
                    .map(|i| i * 65536)
                    .find(|&off| fake_key(&file, off, 64).shard() == shard)
                    .unwrap();
                make_entry(&file, offset, vec![shard as u8; 64])
            })
            .collect();
        let mut write = Vec::new();
        let mut index = Vec::new();
        append_batch(&store, &mut files, &batch, &mut write, &mut index).unwrap();
        assert_eq!(store.entries.load(Relaxed), 16);
        let key = batch[1].key;
        let replacement = make_entry(
            &file,
            u64::from_le_bytes(key.0[24..32].try_into().unwrap()),
            vec![9; 64],
        );
        let old = store.lookup(&key).unwrap();
        std::thread::scope(|scope| {
            let busy = store.index[0].write().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let store = &store;
            let file = &file;
            let files = &mut files;
            scope.spawn(move || {
                let wanted = Wanted { key, file };
                assert_eq!(wanted.get_from(store).unwrap().bytes(), &[1; 64]);
                store.evict(&key, old);
                assert_eq!(store.entries.load(Relaxed), 15);
                append_batch(store, files, &[replacement], &mut write, &mut index).unwrap();
                tx.send(()).unwrap();
            });
            let progress = rx.recv_timeout(std::time::Duration::from_secs(5));
            drop(busy);
            progress.expect("unrelated shard blocked");
            store.evict(&key, old);
        });
        assert_eq!(store.entries.load(Relaxed), 16);
        let wanted = Wanted { key, file: &file };
        assert_eq!(wanted.get_from(&store).unwrap().bytes(), &[9; 64]);
    }

    #[test]
    fn batches_stop_before_crossing_16_mib_and_drain_an_oversized_entry_alone() {
        let file = fake_file("G:\\data\\batch.pak");
        let mib = 1 << 20;
        let payload = vec![0u8; 16 * mib + 1];
        let mut queue: VecDeque<_> = [15 * mib, mib + 1, 15 * mib - 1, 16 * mib + 1, 1]
            .into_iter()
            .enumerate()
            .map(|(i, len)| make_entry(&file, i as u64, payload[..len].to_vec()))
            .collect();
        let mut batch = Vec::new();
        for expected in [&[15 * mib][..], &[mib + 1, 15 * mib - 1], &[16 * mib + 1], &[1]] {
            batch.clear();
            take_batch(&mut queue, &mut batch);
            assert_eq!(
                batch.iter().map(|entry| entry.bytes.0.len()).collect::<Vec<_>>(),
                expected
            );
        }
        assert!(queue.is_empty());
    }

    #[test]
    fn batched_write_deduplicates_and_reloads_cleanly() {
        let dir = TempDir::new("batch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\batch.pak");

        let a: Vec<u8> = (0..8192u32).map(|i| ((i * 13) & 0xff) as u8).collect();
        let b: Vec<u8> = (0..(WRITE_MERGE_MAX + 4096))
            .map(|i| ((i * 29) & 0xff) as u8)
            .collect();
        let batch = vec![
            make_entry(&file, 0x100, a.clone()),
            make_entry(&file, 0x100, a.clone()), // intra-batch duplicate
            make_entry(&file, 0x200, b.clone()),
        ];
        let mut write_buf = Vec::new();
        let mut index_buf = Vec::new();
        append_batch(&store, &mut files, &batch, &mut write_buf, &mut index_buf)
            .expect("append batch");
        assert_eq!(store.entries.load(Relaxed), 2);
        assert_eq!(files.index_end, HEADER + 2 * INDEX_RECORD as u64);

        let w_a = Wanted { key: batch[0].key, file: &file };
        let w_b = Wanted { key: batch[2].key, file: &file };
        assert_eq!(w_a.get_from(&store).expect("hit a").bytes(), a.as_slice());
        assert_eq!(w_b.get_from(&store).expect("hit b").bytes(), b.as_slice());

        drop(files);
        READER.with(|c| c.borrow_mut().open = None);
        let reloaded = Store::new(&dir.0, 64 << 20);
        let reloaded_files = load(&reloaded, &dir.0).expect("reload batched store");
        assert_eq!(reloaded_files.index_end, HEADER + 2 * INDEX_RECORD as u64);
        assert_eq!(w_a.get_from(&reloaded).expect("reloaded a").bytes(), a.as_slice());
        assert_eq!(w_b.get_from(&reloaded).expect("reloaded b").bytes(), b.as_slice());
    }

    #[test]
    fn streaming_index_load_spans_multiple_chunks() {
        let dir = TempDir::new("chunks");
        let count = INDEX_CHUNK_RECORDS + 37;
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\many.pak");
        let mut write_buf = Vec::new();
        let mut keys = Vec::with_capacity(count);
        for i in 0..count {
            let payload = vec![(i & 0xff) as u8; 64];
            let entry = make_entry(&file, (i as u64) * 64, payload);
            keys.push(entry.key);
            append_entry(&store, &mut files, &entry, &mut write_buf).expect("write");
        }
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let _files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded.entries.load(Relaxed), count as u64);
        for &idx in &[0, INDEX_CHUNK_RECORDS - 1, INDEX_CHUNK_RECORDS, count - 1] {
            let w = Wanted { key: keys[idx], file: &file };
            let got = w.get_from(&reloaded).expect("entry present");
            assert_eq!(got.bytes(), vec![(idx & 0xff) as u8; 64].as_slice());
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_read_and_write_throughput() {
        use std::time::Instant;

        let dir = TempDir::new("bench");
        let store = Store::new(&dir.0, 256 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\bench.pak");

        // 1. Read benchmark: 512 KiB entry, 1,000 hits (512 MiB total).
        let payload_len = 512 << 10;
        let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
        let entry = make_entry(&file, 0x1000, payload);
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("seed");
        let loc = store.lookup(&entry.key).unwrap();
        let wanted = Wanted { key: entry.key, file: &file };
        let iters = 1000usize;

        // Baseline read (old implementation: fresh `vec![0u8; need]` every hit).
        let reader_file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&store.data)
            .expect("open data");
        let start = RECORD_HEAD + loc.path_len as usize;
        let need = loc.record_len() as usize;
        let t0 = Instant::now();
        let mut sink = 0u64;
        for _ in 0..iters {
            let mut record = vec![0u8; need];
            read_all_at(&reader_file, &mut record, loc.offset).unwrap();
            assert_eq!(vx_formats::deflate::crc32(0, &record[start..]), loc.crc);
            sink = sink.wrapping_add(u64::from(record[start]));
        }
        let old_read = t0.elapsed();

        // Optimized read (reused thread-local scratch buffer).
        let _ = wanted.get_from(&store).expect("warmup");
        let t1 = Instant::now();
        for _ in 0..iters {
            let s = wanted.get_from(&store).expect("hit");
            sink = sink.wrapping_add(u64::from(s.bytes()[0]));
        }
        let new_read = t1.elapsed();

        // 1b. Concurrent read benchmark: 8 worker threads x 250 hits x 512 KiB (1000 MiB total).
        let threads = 8usize;
        let per_thread = 250usize;
        let t_mt_old = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let f = OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                        .open(&store.data)
                        .expect("open data");
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let mut record = vec![0u8; need];
                        read_all_at(&f, &mut record, loc.offset).unwrap();
                        assert_eq!(vx_formats::deflate::crc32(0, &record[start..]), loc.crc);
                        local = local.wrapping_add(u64::from(record[start]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let old_mt_read = t_mt_old.elapsed();

        let t_mt_new = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let w = Wanted { key: entry.key, file: &file };
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let st = w.get_from(&store).expect("hit");
                        local = local.wrapping_add(u64::from(st.bytes()[0]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let new_mt_read = t_mt_new.elapsed();

        // 2. Fair write benchmark (including index insert in both): 500 x 64 KiB + 1000 x 4 KiB.
        let run_write_bench = |label: &str, count: usize, bytes_len: usize| {
            let chunk = vec![0x42u8; bytes_len];
            let dir_old = TempDir::new(&format!("bench-old-{label}"));
            let store_old = Store::new(&dir_old.0, 256 << 20);
            let mut files_old = load(&store_old, &dir_old.0).expect("load old");
            let mut old_index: rustc_hash::FxHashMap<u64, Loc> = Default::default();
            let t2 = Instant::now();
            for i in 0..count {
                let key = fake_key(&file, (i as u64 + 1) * 0x10000, chunk.len() as u32);
                let h = fnv(&key.0);
                let loc = Loc {
                    offset: files_old.data_end,
                    path_len: file.path.len() as u32,
                    len: chunk.len() as u32,
                    crc: vx_formats::deflate::crc32(0, &chunk),
                };
                let mut head = Vec::with_capacity(RECORD_HEAD + file.path.len());
                head.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
                head.extend_from_slice(&loc.path_len.to_le_bytes());
                head.extend_from_slice(&key.0);
                head.extend_from_slice(file.path.as_bytes());
                let mut rec = Vec::with_capacity(INDEX_RECORD);
                rec.extend_from_slice(&key.0);
                rec.extend_from_slice(&loc.offset.to_le_bytes());
                for w in [loc.path_len, loc.len, loc.crc] {
                    rec.extend_from_slice(&w.to_le_bytes());
                }
                rec.extend_from_slice(&vx_formats::deflate::crc32(0, &rec).to_le_bytes());
                write_all_at(&files_old.data, &head, loc.offset).unwrap();
                write_all_at(&files_old.data, &chunk, loc.offset + head.len() as u64).unwrap();
                write_all_at(&files_old.index, &rec, files_old.index_end).unwrap();
                files_old.data_end += loc.record_len();
                files_old.index_end += INDEX_RECORD as u64;
                old_index.insert(h, loc);
            }
            let old_write = t2.elapsed();

            let dir_new = TempDir::new(&format!("bench-new-{label}"));
            let store_new = Store::new(&dir_new.0, 256 << 20);
            let mut files_new = load(&store_new, &dir_new.0).expect("load new");
            let entries_new: Vec<Entry> = (0..count)
                .map(|i| make_entry(&file, (i as u64 + 1) * 0x10000, chunk.clone()))
                .collect();
            let mut wbuf = Vec::new();
            let t3 = Instant::now();
            for e in &entries_new {
                append_entry(&store_new, &mut files_new, e, &mut wbuf).unwrap();
            }
            let single_write = t3.elapsed();

            let dir_batch = TempDir::new(&format!("bench-batch-{label}"));
            let store_batch = Store::new(&dir_batch.0, 256 << 20);
            let mut files_batch = load(&store_batch, &dir_batch.0).expect("load batch");
            let entries_batch: Vec<Entry> = (0..count)
                .map(|i| make_entry(&file, (i as u64 + 1) * 0x10000, chunk.clone()))
                .collect();
            let mut wbuf_b = Vec::new();
            let mut ibuf_b = Vec::new();
            let t4 = Instant::now();
            for group in entries_batch.chunks(WRITE_BATCH_MAX) {
                append_batch(&store_batch, &mut files_batch, group, &mut wbuf_b, &mut ibuf_b).unwrap();
            }
            let batch_write = t4.elapsed();

            let mb = (count * bytes_len) as f64 / (1024.0 * 1024.0);
            eprintln!(
                "write {label} ({mb:.1} MiB): single={:.2} ms ({:.0} MiB/s) -> batch32={:.2} ms ({:.0} MiB/s), speedup={:.2}x (vs unmerged old={:.2} ms)",
                single_write.as_secs_f64() * 1e3,
                mb / single_write.as_secs_f64(),
                batch_write.as_secs_f64() * 1e3,
                mb / batch_write.as_secs_f64(),
                single_write.as_secs_f64() / batch_write.as_secs_f64(),
                old_write.as_secs_f64() * 1e3,
            );
        };

        let read_mb = (iters * payload_len) as f64 / (1024.0 * 1024.0);
        let mt_read_mb = (threads * per_thread * payload_len) as f64 / (1024.0 * 1024.0);
        eprintln!(
            "sink={sink}\n\
             read 1T ({read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x\n\
             read 8T ({mt_read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
            old_read.as_secs_f64() * 1e3,
            read_mb / old_read.as_secs_f64(),
            new_read.as_secs_f64() * 1e3,
            read_mb / new_read.as_secs_f64(),
            old_read.as_secs_f64() / new_read.as_secs_f64(),
            old_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / old_mt_read.as_secs_f64(),
            new_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / new_mt_read.as_secs_f64(),
            old_mt_read.as_secs_f64() / new_mt_read.as_secs_f64(),
        );
        run_write_bench("4K", 1000, 4 << 10);
        run_write_bench("64K", 500, 64 << 10);
    }
}
