//! Translated shaders kept on disk (decision 0003) in an append-only packed
//! container (`shaders.data` + `shaders.index`) under the configured cache
//! folder.
//!
//! Each entry stores both the translated [`HostShader`] and its parsed
//! [`NativeMeta`] (`VSH2`, LZ4-block-compressed with a 16-byte BLAKE3 MAC),
//! keyed by the translator's build digest ([`build`]), wave mode, diagnostics
//! flag, container-keyed rules (`vx_shader::emit::static_rules_for`), and the
//! container's 32-byte BLAKE3 hash — without allocating a concatenated buffer
//! or decompressing the container on cache hits. On hit, `CODE` rules are
//! verified in nanoseconds against the cached `(code_len, code_fnv)` via
//! `vx_shader::emit::code_rules_digest`.
//!
//! Reads share a single `FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS` file
//! handle (zero `FileObject->Lock` contention and zero per-hit `CreateFileW`),
//! and cache misses return in memory immediately while pre-encoding the LZ4
//! record on the calling worker thread for a lock-free `crossbeam-channel`
//! batched writer.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crossbeam_channel::{Sender, unbounded};
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use vx_shader::emit::{DirectConstant, HostShader, StaticSampler, UserData};
use vx_shader::resource::RootIndexedView;
use vx_shader::{HwStage, ResourceType, RootType, UsedResource};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_FLAG_RANDOM_ACCESS, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, ReadFile,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::CreateEventW;

/// Parsed console-program metadata cached alongside [`HostShader`] so warm
/// cache hits avoid decompressing the container or decoding GFX10 ISA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeMeta {
    pub(crate) used: Vec<UsedResource>,
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) stores_images: bool,
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) depth_first: bool,
    pub(crate) code_len: u32,
    pub(crate) code_fnv: u64,
    pub(crate) code_rules_digest: [u8; 32],
}

impl Default for NativeMeta {
    fn default() -> Self {
        Self {
            used: Vec::new(),
            stores: true,
            stores_by_address: true,
            stores_images: true,
            threads: None,
            depth_first: false,
            code_len: 0,
            code_fnv: 0,
            code_rules_digest: [0; 32],
        }
    }
}

pub(crate) const VARIANT_NORMAL: u8 = 0;
pub(crate) const VARIANT_QUAD_MASKED: u8 = 1;
pub(crate) const VARIANT_LISTS: u8 = 2;
pub(crate) const VARIANT_NORMAL_UNPROMOTED: u8 = 3;
pub(crate) const VARIANT_QUAD_UNPROMOTED: u8 = 4;
// Linked stages have their own digest over the source and binding layout.
pub(crate) const VARIANT_LINKED_MESH: u8 = 0x80;
pub(crate) const VARIANT_LINKED_PIXEL: u8 = 0x81;

const DATA_FILE: &str = "shaders.data";
const INDEX_FILE: &str = "shaders.index";
const DATA_MAGIC: &[u8; 16] = b"VXSH2DATA0000001";
const INDEX_MAGIC: &[u8; 16] = b"VXSH2INDX0000001";
const FILE_HEADER: u64 = 16;
const INDEX_RECORD: usize = 32;
const INDEX_CHUNK_RECORDS: usize = 2048;
const SCRATCH_RETAIN_CAP: usize = 2 << 20;

const REC_TAG_RAW: &[u8; 8] = b"VXSH2RAW";
const REC_TAG_LZ4: &[u8; 8] = b"VXSH2LZ4";
const REC_HEADER: usize = 8 + 8 + 16;
const COMPRESS_MIN_BYTES: usize = 128;
const MAX_DECOMPRESSED_BYTES: usize = 64 << 20;
const MAX_RECORD_LEN: usize = MAX_DECOMPRESSED_BYTES + REC_HEADER + 64;

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

type Key = [u8; 16];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Loc {
    offset: u64,
    len: u32,
}

#[derive(Clone)]
struct CachedEntry {
    host: HostShader,
    meta: NativeMeta,
}

enum WriteJob {
    Record {
        key: Key,
        encoded: Arc<[u8]>,
        entry: Arc<CachedEntry>,
        replace: bool,
    },
    Flush(Sender<()>),
}

struct WriterFiles {
    data: File,
    index: File,
    data_end: u64,
    index_end: u64,
}

pub(crate) struct PackedCache {
    dir: PathBuf,
    data_path: PathBuf,
    index_path: PathBuf,
    index: Arc<RwLock<FxHashMap<Key, Loc>>>,
    reader: OnceLock<File>,
    pending: Arc<Mutex<FxHashMap<Key, Arc<CachedEntry>>>>,
    initial_ends: Arc<Mutex<Option<(u64, u64)>>>,
    writer: OnceLock<Option<Sender<WriteJob>>>,
}

impl PackedCache {
    pub(crate) fn open(dir: PathBuf) -> io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let data_path = dir.join(DATA_FILE);
        let index_path = dir.join(INDEX_FILE);
        let (index, ends) = load_index_readonly(&data_path, &index_path)
            .map(|(m, d, i)| (m, Some((d, i))))
            .unwrap_or_else(|| (FxHashMap::default(), None));
        Ok(Self {
            dir,
            data_path,
            index_path,
            index: Arc::new(RwLock::new(index)),
            reader: OnceLock::new(),
            pending: Arc::new(Mutex::new(FxHashMap::default())),
            initial_ends: Arc::new(Mutex::new(ends)),
            writer: OnceLock::new(),
        })
    }

    fn reader_file(&self) -> Option<&File> {
        if let Some(file) = self.reader.get() {
            return Some(file);
        }
        let file = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS)
            .open(&self.data_path)
            .ok()?;
        let _ = self.reader.set(file);
        self.reader.get()
    }

    fn read_key(&self, key: &Key) -> Option<(HostShader, NativeMeta)> {
        if let Some(entry) = self.pending.lock().get(key).cloned() {
            return Some((entry.host.clone(), entry.meta.clone()));
        }
        let loc = self.index.read().get(key).copied()?;
        let len = loc.len as usize;
        if len <= REC_HEADER || len > MAX_RECORD_LEN {
            self.evict_damaged(key, loc);
            return None;
        }
        let file = self.reader_file()?;
        let _zone = vx_tracy::zone!("shader cache: read");
        let decoded = READ_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            if buf.len() < len {
                buf.resize(len, 0);
            }
            let out = match read_exact_at_overlapped(file, &mut buf[..len], loc.offset) {
                Ok(()) => decode_record(&buf[..len]),
                Err(_) => None,
            };
            if buf.capacity() > SCRATCH_RETAIN_CAP {
                *buf = Vec::new();
            }
            out
        });
        if decoded.is_none() {
            self.evict_damaged(key, loc);
        }
        decoded
    }

    fn evict_damaged(&self, key: &Key, loc: Loc) {
        let mut map = self.index.write();
        if map.get(key) == Some(&loc) {
            map.remove(key);
        }
    }

    fn writer_tx(&self) -> Option<&Sender<WriteJob>> {
        self.writer
            .get_or_init(|| {
                let (tx, rx) = unbounded::<WriteJob>();
                let dir = self.dir.clone();
                let data_path = self.data_path.clone();
                let index_path = self.index_path.clone();
                let index = Arc::clone(&self.index);
                let pending = Arc::clone(&self.pending);
                let initial_ends = Arc::clone(&self.initial_ends);
                let spawned = std::thread::Builder::new()
                    .name("vx-shader-cache".into())
                    .spawn(move || {
                        writer_loop(dir, data_path, index_path, index, pending, initial_ends, rx);
                    });
                match spawned {
                    Ok(_) => Some(tx),
                    Err(e) => {
                        tracing::warn!(error = %e, "shader cache: writer thread failed to start");
                        None
                    }
                }
            })
            .as_ref()
    }

    fn put(&self, key: Key, entry: Arc<CachedEntry>, replace: bool) {
        let encoded = {
            let _zone = vx_tracy::zone!("shader cache: encode");
            let raw = encode_v5(&entry.host, &entry.meta);
            Arc::<[u8]>::from(encode_record(&raw))
        };
        let Some(tx) = self.writer_tx() else {
            WRITE_FAILED.store(true, Ordering::Release);
            return;
        };
        self.pending.lock().insert(key, Arc::clone(&entry));
        if tx
            .send(WriteJob::Record {
                key,
                encoded,
                entry: Arc::clone(&entry),
                replace,
            })
            .is_err()
        {
            WRITE_FAILED.store(true, Ordering::Release);
            let mut p = self.pending.lock();
            if p.get(&key).is_some_and(|e| Arc::ptr_eq(e, &entry)) {
                p.remove(&key);
            }
        }
    }

    /// Waits for all queued writes to be written to `shaders.data` and `shaders.index`.
    pub(crate) fn flush(&self) {
        if let Some(Some(tx)) = self.writer.get() {
            let (done_tx, done_rx) = unbounded();
            if tx.send(WriteJob::Flush(done_tx)).is_err() || done_rx.recv_timeout(std::time::Duration::from_secs(120)).is_err() {
                WRITE_FAILED.store(true, Ordering::Release);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn get_or_translate(
        &self,
        variant: u8,
        build: &[u8; 32],
        wave32: bool,
        diagnostics: bool,
        static_rules: &[u8; 32],
        full_hash: &[u8; 32],
        translate: impl FnOnce() -> Result<(HostShader, NativeMeta), String>,
    ) -> Result<(HostShader, NativeMeta), String> {
        let key = entry_key(variant, build, wave32, diagnostics, static_rules, full_hash);
        let mut stale_code_rule = false;
        if let Some((host, meta)) = self.read_key(&key) {
            if vx_shader::emit::code_rules_digest(meta.code_len as usize, meta.code_fnv)
                == meta.code_rules_digest
            {
                HITS.fetch_add(1, Ordering::Relaxed);
                return Ok((host, meta));
            }
            stale_code_rule = true;
        }
        let (host, meta) = translate()?;
        MISSES.fetch_add(1, Ordering::Relaxed);
        let entry = Arc::new(CachedEntry {
            host: host.clone(),
            meta: meta.clone(),
        });
        self.put(key, entry, stale_code_rule);
        Ok((host, meta))
    }
}

fn writer_loop(
    dir: PathBuf,
    data_path: PathBuf,
    index_path: PathBuf,
    index: Arc<RwLock<FxHashMap<Key, Loc>>>,
    pending: Arc<Mutex<FxHashMap<Key, Arc<CachedEntry>>>>,
    initial_ends: Arc<Mutex<Option<(u64, u64)>>>,
    rx: crossbeam_channel::Receiver<WriteJob>,
) {
    crate::pipeline::lower_background_thread_priority();
    const MAX_BATCH_ENTRIES: usize = 64;
    const MAX_BATCH_BYTES: usize = 4 << 20;

    let mut files: Option<WriterFiles> = None;
    let mut data_buf: Vec<u8> = Vec::new();
    let mut index_buf: Vec<u8> = Vec::new();
    let mut next_job = rx.recv().ok();
    while let Some(job) = next_job.take() {
        match job {
            WriteJob::Record { key, encoded, entry, replace } => {
                let mut batch = vec![(key, encoded, entry, replace)];
                let mut batch_bytes = batch[0].1.len();
                while batch.len() < MAX_BATCH_ENTRIES && batch_bytes < MAX_BATCH_BYTES {
                    match rx.try_recv() {
                        Ok(WriteJob::Record { key, encoded, entry, replace }) => {
                            batch_bytes += encoded.len();
                            batch.push((key, encoded, entry, replace));
                        }
                        Ok(other) => {
                            next_job = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if files.is_none() {
                    match open_writer_files(&dir, &data_path, &index_path, &index, &initial_ends) {
                        Ok(f) => files = Some(f),
                        Err(e) => {
                            WRITE_FAILED.store(true, Ordering::Release);
                            tracing::warn!(error = %e, dir = %dir.display(), "shader cache: could not open packed files for writing");
                        }
                    }
                }
                if let Some(f) = files.as_mut()
                    && let Err(e) = append_batch(f, &index, &batch, &mut data_buf, &mut index_buf)
                {
                    WRITE_FAILED.store(true, Ordering::Release);
                    // A partial index write may contain complete records. Reopen
                    // and rescan before the next batch can reuse those offsets.
                    files = None;
                    tracing::warn!(error = %e, "shader cache: could not save a batch");
                }
                // Release all completed entries from `pending` under a single lock acquisition.
                let mut p = pending.lock();
                for (key, _, entry, _) in &batch {
                    if p.get(key).is_some_and(|cur| Arc::ptr_eq(cur, entry)) {
                        p.remove(key);
                    }
                }
            }
            WriteJob::Flush(done) => {
                let _ = done.send(());
            }
        }
        if next_job.is_none() {
            next_job = rx.recv().ok();
        }
    }
}

fn open_writer_files(
    dir: &Path,
    data_path: &Path,
    index_path: &Path,
    index_map: &RwLock<FxHashMap<Key, Loc>>,
    initial_ends: &Mutex<Option<(u64, u64)>>,
) -> io::Result<WriterFiles> {
    std::fs::create_dir_all(dir)?;
    let open_rw = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(SHARE_ALL)
            .open(path)
    };
    let data = open_rw(data_path)?;
    let index = open_rw(index_path)?;

    let mut data_hdr = [0u8; FILE_HEADER as usize];
    let mut index_hdr = [0u8; FILE_HEADER as usize];
    let valid = read_all_at(&data, &mut data_hdr, 0).is_ok()
        && data_hdr == *DATA_MAGIC
        && read_all_at(&index, &mut index_hdr, 0).is_ok()
        && index_hdr == *INDEX_MAGIC;

    if !valid {
        data.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&data, DATA_MAGIC, 0)?;
        write_all_at(&index, INDEX_MAGIC, 0)?;
        index_map.write().clear();
        *initial_ends.lock() = None;
        return Ok(WriterFiles {
            data,
            index,
            data_end: FILE_HEADER,
            index_end: FILE_HEADER,
        });
    }

    let data_len = data.metadata()?.len();
    let index_len = index.metadata()?.len();
    if let Some((data_end, index_end)) = initial_ends.lock().take()
        && data_len >= data_end
        && index_len >= index_end
    {
        if index_len > index_end {
            index.set_len(index_end)?;
        }
        if data_len > data_end {
            data.set_len(data_end)?;
        }
        return Ok(WriterFiles { data, index, data_end, index_end });
    }

    let (map, data_end, index_end) = scan_index(&index, index_len, data_len)?;
    if index_len > index_end {
        index.set_len(index_end)?;
    }
    if data_len > data_end {
        data.set_len(data_end)?;
    }
    *index_map.write() = map;
    Ok(WriterFiles { data, index, data_end, index_end })
}

fn append_batch(
    files: &mut WriterFiles,
    index_map: &RwLock<FxHashMap<Key, Loc>>,
    batch: &[(Key, Arc<[u8]>, Arc<CachedEntry>, bool)],
    data_buf: &mut Vec<u8>,
    index_buf: &mut Vec<u8>,
) -> io::Result<()> {
    let mut to_write: Vec<(Key, usize)> = Vec::with_capacity(batch.len());
    {
        let map = index_map.read();
        for (i, (key, _, _, replace)) in batch.iter().enumerate() {
            if !replace && map.contains_key(key) {
                continue;
            }
            if let Some(pos) = to_write.iter().position(|(k, _)| k == key) {
                if *replace {
                    to_write[pos] = (*key, i);
                }
            } else {
                to_write.push((*key, i));
            }
        }
    }
    if to_write.is_empty() {
        return Ok(());
    }

    data_buf.clear();
    index_buf.clear();
    index_buf.reserve(to_write.len() * INDEX_RECORD);

    let batch_data_start = files.data_end;
    let batch_index_start = files.index_end;
    let mut next_offset = batch_data_start;
    let mut added: Vec<(Key, Loc)> = Vec::with_capacity(to_write.len());

    for (key, idx) in to_write {
        let encoded = &batch[idx].1;
        let Ok(len_u32) = u32::try_from(encoded.len()) else {
            continue;
        };
        data_buf.extend_from_slice(encoded);
        let loc = Loc { offset: next_offset, len: len_u32 };
        index_buf.extend_from_slice(&encode_index_record(key, loc));
        next_offset += u64::from(len_u32);
        added.push((key, loc));
    }
    if added.is_empty() {
        return Ok(());
    }

    write_all_at(&files.data, data_buf, batch_data_start)?;
    write_all_at(&files.index, index_buf, batch_index_start)?;

    files.data_end = next_offset;
    files.index_end = batch_index_start + index_buf.len() as u64;

    if data_buf.capacity() > SCRATCH_RETAIN_CAP {
        *data_buf = Vec::new();
    }
    if index_buf.capacity() > SCRATCH_RETAIN_CAP {
        *index_buf = Vec::new();
    }

    let mut map = index_map.write();
    for (key, loc) in added {
        map.insert(key, loc);
    }
    Ok(())
}

fn load_index_readonly(data_path: &Path, index_path: &Path) -> Option<(FxHashMap<Key, Loc>, u64, u64)> {
    let open_ro = |path: &Path| OpenOptions::new().read(true).share_mode(SHARE_ALL).open(path).ok();
    let data = open_ro(data_path)?;
    let index = open_ro(index_path)?;

    let mut data_hdr = [0u8; FILE_HEADER as usize];
    let mut index_hdr = [0u8; FILE_HEADER as usize];
    if read_all_at(&data, &mut data_hdr, 0).is_err()
        || data_hdr != *DATA_MAGIC
        || read_all_at(&index, &mut index_hdr, 0).is_err()
        || index_hdr != *INDEX_MAGIC
    {
        return None;
    }
    let data_len = data.metadata().ok()?.len();
    let index_len = index.metadata().ok()?.len();
    scan_index(&index, index_len, data_len).ok()
}

fn scan_index(index: &File, index_len: u64, data_len: u64) -> io::Result<(FxHashMap<Key, Loc>, u64, u64)> {
    if index_len < FILE_HEADER || data_len < FILE_HEADER {
        return Ok((FxHashMap::default(), FILE_HEADER, FILE_HEADER));
    }
    let whole = ((index_len - FILE_HEADER) / INDEX_RECORD as u64) as usize;
    let mut map = FxHashMap::with_capacity_and_hasher(whole, Default::default());
    let mut data_end = FILE_HEADER;
    let mut index_end = FILE_HEADER;
    let mut chunk = vec![0u8; INDEX_CHUNK_RECORDS.min(whole.max(1)) * INDEX_RECORD];
    let mut remaining = whole;
    let mut at = FILE_HEADER;

    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(index, &mut chunk[..bytes], at)?;
        for (slot, rec) in chunk[..bytes].chunks_exact(INDEX_RECORD).enumerate() {
            let own = u32::from_le_bytes(rec[28..32].try_into().unwrap_or_default());
            if vx_formats::deflate::crc32(0, &rec[..28]) != own {
                continue;
            }
            let offset = u64::from_le_bytes(rec[16..24].try_into().unwrap_or_default());
            let len = u32::from_le_bytes(rec[24..28].try_into().unwrap_or_default());
            let end = offset.saturating_add(u64::from(len));
            if offset < FILE_HEADER || len as usize <= REC_HEADER || end > data_len {
                continue;
            }
            let mut key = [0u8; 16];
            key.copy_from_slice(&rec[..16]);
            // A file that lost its tail can have orphaned index records.
            // Never reuse a new shader under the key of a lost record.
            if offset < data_end {
                map.retain(|_, loc: &mut Loc| loc.offset + u64::from(loc.len) <= offset);
            }
            map.insert(key, Loc { offset, len });
            data_end = end;
            index_end = at + ((slot + 1) * INDEX_RECORD) as u64;
        }
        at += bytes as u64;
        remaining -= take;
    }
    Ok((map, data_end, index_end))
}

fn encode_index_record(key: Key, loc: Loc) -> [u8; INDEX_RECORD] {
    let mut rec = [0u8; INDEX_RECORD];
    rec[..16].copy_from_slice(&key);
    rec[16..24].copy_from_slice(&loc.offset.to_le_bytes());
    rec[24..28].copy_from_slice(&loc.len.to_le_bytes());
    let crc = vx_formats::deflate::crc32(0, &rec[..28]);
    rec[28..32].copy_from_slice(&crc.to_le_bytes());
    rec
}

fn read_all_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short read"));
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short write"));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

struct ReadEvent(HANDLE);

impl ReadEvent {
    fn new() -> Option<Self> {
        // SAFETY: manual-reset, initially non-signaled, unnamed event.
        let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        (!h.is_null()).then_some(Self(h))
    }
}

impl Drop for ReadEvent {
    fn drop(&mut self) {
        // SAFETY: valid owned event handle.
        unsafe { CloseHandle(self.0) };
    }
}

thread_local! {
    static READ_EVENT: Option<ReadEvent> = ReadEvent::new();
    static READ_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// Decompressed record bytes, only borrowed while `decode_record` copies out of them.
    static INFLATE_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn read_exact_at_overlapped(file: &File, buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    let handle = file.as_raw_handle() as HANDLE;
    let event = READ_EVENT.with(|ev| {
        ev.as_ref()
            .map(|e| e.0)
            .ok_or_else(|| io::Error::other("shader cache: could not create overlapped event"))
    })?;
    let mut dst = buf;
    while !dst.is_empty() {
        let chunk = dst.len().min(u32::MAX as usize) as u32;
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.Anonymous.Anonymous.Offset = offset as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        ov.hEvent = event;
        let mut read = 0u32;
        // SAFETY: `file` was opened with `FILE_FLAG_OVERLAPPED`, `dst` and `ov` stay pinned
        // until `GetOverlappedResult` completes synchronously.
        let ok = unsafe { ReadFile(handle, dst.as_mut_ptr(), chunk, &mut read, &mut ov) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            let done = unsafe { GetOverlappedResult(handle, &ov, &mut read, 1) };
            if done == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short overlapped read"));
        }
        dst = &mut dst[read as usize..];
        offset += u64::from(read);
    }
    Ok(())
}

fn encode_record(raw: &[u8]) -> Vec<u8> {
    if raw.len() >= COMPRESS_MIN_BYTES {
        let compressed = lz4_flex::block::compress(raw);
        if compressed.len() < raw.len() {
            let mut out = Vec::with_capacity(REC_HEADER + compressed.len());
            out.extend_from_slice(REC_TAG_LZ4);
            let len_bytes = (raw.len() as u64).to_le_bytes();
            out.extend_from_slice(&len_bytes);
            let mut hasher = blake3::Hasher::new();
            hasher.update(&len_bytes);
            hasher.update(&compressed);
            out.extend_from_slice(&hasher.finalize().as_bytes()[..16]);
            out.extend_from_slice(&compressed);
            return out;
        }
    }
    let mut out = Vec::with_capacity(REC_HEADER + raw.len());
    out.extend_from_slice(REC_TAG_RAW);
    out.extend_from_slice(&(raw.len() as u64).to_le_bytes());
    out.extend_from_slice(&blake3::hash(raw).as_bytes()[..16]);
    out.extend_from_slice(raw);
    out
}

fn decode_record(bytes: &[u8]) -> Option<(HostShader, NativeMeta)> {
    if bytes.len() <= REC_HEADER {
        return None;
    }
    let payload = &bytes[REC_HEADER..];
    match &bytes[..8] {
        tag if tag == REC_TAG_RAW => {
            let raw_len = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
            if raw_len != payload.len() as u64
                || bytes[16..REC_HEADER] != blake3::hash(payload).as_bytes()[..16]
            {
                return None;
            }
            decode_v5(payload)
        }
        tag if tag == REC_TAG_LZ4 => {
            let raw_len = usize::try_from(u64::from_le_bytes(bytes[8..16].try_into().ok()?)).ok()?;
            if raw_len == 0 || raw_len > MAX_DECOMPRESSED_BYTES {
                return None;
            }
            let mut hasher = blake3::Hasher::new();
            hasher.update(&bytes[8..16]);
            hasher.update(payload);
            if bytes[16..REC_HEADER] != hasher.finalize().as_bytes()[..16] {
                return None;
            }
            INFLATE_SCRATCH.with(|cell| {
                let mut raw = cell.borrow_mut();
                if raw.len() < raw_len {
                    raw.resize(raw_len, 0);
                }
                // The buffer holds an earlier record's bytes: only a block that fills
                // exactly `raw_len` of it may be parsed.
                let out = match lz4_flex::block::decompress_into(payload, &mut raw[..raw_len]) {
                    Ok(written) if written == raw_len => decode_v5(&raw[..raw_len]),
                    _ => None,
                };
                if raw.capacity() > SCRATCH_RETAIN_CAP {
                    *raw = Vec::new();
                }
                out
            })
        }
        _ => None,
    }
}

fn entry_key(
    variant: u8,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    static_rules: &[u8; 32],
    full_hash: &[u8; 32],
) -> Key {
    let mut h = blake3::Hasher::new();
    h.update(&[variant, u8::from(wave32), u8::from(diagnostics)]);
    h.update(build);
    h.update(static_rules);
    h.update(full_hash);
    let digest = h.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest.as_bytes()[..16]);
    key
}

static WRITE_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A warm-up process needs to distinguish an in-memory translation from
/// one that will be available to the following game process.
pub(crate) fn write_failed() -> bool {
    WRITE_FAILED.load(Ordering::Acquire)
}

static CACHE: OnceLock<PackedCache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match PackedCache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => {
            WRITE_FAILED.store(true, Ordering::Release);
            tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh");
        }
    }
}

/// Flushes any queued packed shader cache writes to disk.
pub(crate) fn flush() {
    if let Some(cache) = CACHE.get() {
        cache.flush();
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`vx_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own), of this file and `pipeline.rs` (the entries'
/// encoding and `NativeMeta` store scanning), and of the translation settings
/// it runs with. Unrelated `CARGO_PKG_VERSION` bumps keep warm caches valid.
pub(crate) fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = vx_shader::emit::loop_limit();
        if limit != vx_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "REVIVE_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        for source in vx_shader::sources()
            .iter()
            .copied()
            .chain([include_str!("shader_cache.rs"), include_str!("pipeline.rs")])
        {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.update(&limit.to_le_bytes());
        crate::descriptor::host::probe_view_limit();
        hash.update(&vx_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&vx_shader::emit::view_title_limit().to_le_bytes());
        hash.update(&[
            u8::from(vx_shader::emit::host_uses_wave32()),
            u8::from(vx_shader::emit::host_nvidia()),
            u8::from(vx_shader::emit::host_point_loads()),
            u8::from(vx_shader::emit::host_uses_native_f16()),
            u8::from(vx_shader::emit::host_is_amd()),
            u8::from(vx_shader::emit::host_amd_rdna4()),
            u8::from(vx_shader::emit::host_is_rdna2()),
            u8::from(vx_shader::emit::bounced_light_fix()),
            u8::from(vx_shader::emit::host_native_amd()),
            u8::from(vx_shader::emit::on_wine()),
            u8::from(vx_shader::emit::bvh_fences_enabled()),
            u8::from(vx_shader::emit::heap_first_lane_enabled()),
            u8::from(vx_shader::emit::coherent_views_enabled()),
            u8::from(vx_shader::emit::f16_carry_free()),
            u8::from(vx_shader::emit::limit_exit()),
            u8::from(vx_shader::emit::limit_exit_pixel()),
            u8::from(vx_shader::emit::loop_exit()),
            u8::from(vx_shader::emit::join_edges()),
            u8::from(vx_shader::emit::exact_opt()),
            // `REVIVE_MESH_WAVE32` takes effect only on an RDNA 4 card, which the rest
            // does not tell apart from other AMD cards
            u8::from(vx_shader::emit::mesh_wave32_asked() && vx_shader::emit::host_amd_rdna4()),
            u8::from(vx_shader::emit::pixel_wave_skip_enabled()),
        ]);
        for &name in vx_shader::SWITCHES {
            // static_rules_for already feeds the resolved profile (including
            // wildcard overrides) into each entry's key. Changing one shader
            // should keep translations for every unaffected program usable.
            if name == "REVIVE_SHADER_PROFILES" {
                continue;
            }
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        if let Some(value) = vx_shader::emit::no_live_quads_key() {
            hash.update(b"REVIVE_NO_LIVE_QUADS=");
            hash.update(value.as_bytes());
            hash.update(&[0]);
        }
        hash.update(&vx_shader::emit::shader_opt().to_le_bytes());
        // Resolved IDxcOptimizer mode + loaded dxcompiler.dll binary identity,
        // isolating portable-zip runs without dxcompiler.dll from SDK/DLL installs.
        hash.update(&vx_shader::emit::dxc_opt_cache_key());
        *hash.finalize().as_bytes()
    })
}

/// The translation and console metadata of `container`, served from the packed
/// disk cache on hit without decompressing the container or decoding ISA.
pub(crate) fn host_shader_with_meta(
    container: &[u8],
    full_hash: &[u8; 32],
    variant: u8,
    translate: impl FnOnce() -> Result<(HostShader, NativeMeta), String>,
) -> Result<(HostShader, NativeMeta), String> {
    match CACHE.get() {
        Some(cache) => cache.get_or_translate(
            variant,
            build(),
            vx_shader::emit::host_uses_wave32(),
            vx_shader::emit::differs_by_diagnostics(container),
            &vx_shader::emit::static_rules_for(container),
            full_hash,
            translate,
        ),
        None => translate(),
    }
}

/// The cache record format tag. `VSH5` adds promoted root/table bindings,
/// `raw_uav_shift_base`, and `packed_shifts`; older `VSH3` records are ignored
/// and re-translated cleanly.
const MAGIC_V5: &[u8; 4] = b"VSH5";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

fn res_type_code(k: ResourceType) -> u32 {
    match k {
        ResourceType::Srv => 0,
        ResourceType::Sampler => 1,
        ResourceType::Cbv => 2,
        ResourceType::Uav => 3,
        ResourceType::Other(x) => 4 + u32::from(x),
    }
}

fn res_type(code: u32) -> Option<ResourceType> {
    Some(match code {
        0 => ResourceType::Srv,
        1 => ResourceType::Sampler,
        2 => ResourceType::Cbv,
        3 => ResourceType::Uav,
        x => ResourceType::Other(u8::try_from(x.checked_sub(4)?).ok()?),
    })
}

/// Little-endian words and length-prefixed lists for `HostShader` + `NativeMeta`.
fn encode_v5(s: &HostShader, meta: &NativeMeta) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.dxil.len() + 256);
    out.extend_from_slice(MAGIC_V5);
    let word = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend_from_slice(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend_from_slice(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    word(&mut out, s.direct_constants.len() as u32);
    for d in &s.direct_constants {
        for value in [u32::from(d.root_slot), u32::from(d.table_param), d.entry, d.end] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.promoted_cbvs.len() as u32);
    for &(b_reg, slot, entry) in &s.promoted_cbvs {
        word(&mut out, u32::from(b_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    word(&mut out, s.promoted_srvs.len() as u32);
    for &(t_reg, slot, entry, max_bytes) in &s.promoted_srvs {
        word(&mut out, u32::from(t_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
        word(&mut out, max_bytes);
    }
    word(&mut out, s.promoted_table_srvs.len() as u32);
    for &(t_reg, slot, entry, shape) in &s.promoted_table_srvs {
        word(&mut out, u32::from(t_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
        word(&mut out, u32::from(shape));
    }
    word(&mut out, u32::from(s.promoted_bundle));
    word(&mut out, s.promoted_samplers.len() as u32);
    for &(s_reg, slot, first, count) in &s.promoted_samplers {
        word(&mut out, u32::from(s_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, first);
        word(&mut out, u32::from(count));
    }
    word(&mut out, s.promoted_table_uavs.len() as u32);
    for &(u_reg, slot, entry, shape) in &s.promoted_table_uavs {
        word(&mut out, u32::from(u_reg));
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
        word(&mut out, u32::from(shape));
    }
    word(&mut out, u32::from(s.packed_shifts));
    word(&mut out, u32::from(s.raw_uav_shift_base));
    // NativeMeta tail:
    let flags = u32::from(meta.stores)
        | (u32::from(meta.stores_by_address) << 1)
        | (u32::from(meta.stores_images) << 2)
        | (u32::from(meta.depth_first) << 3)
        | (u32::from(meta.threads.is_some()) << 4);
    word(&mut out, flags);
    if let Some([x, y, z]) = meta.threads {
        word(&mut out, x);
        word(&mut out, y);
        word(&mut out, z);
    }
    word(&mut out, meta.code_len);
    out.extend_from_slice(&meta.code_fnv.to_le_bytes());
    out.extend_from_slice(&meta.code_rules_digest);
    word(&mut out, meta.used.len() as u32);
    for u in &meta.used {
        for value in [
            res_type_code(u.kind),
            root_code(u.root),
            u.table_offset_dwords,
            u.lower_bound,
            u.stride,
            u32::from(u.dwords),
            u32::from(u.user_data),
            u32::from(u.slot),
        ] {
            word(&mut out, value);
        }
    }
    out
}

fn decode_v5(bytes: &[u8]) -> Option<(HostShader, NativeMeta)> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn u64_le(&mut self) -> Option<u64> {
            Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC_V5 {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut direct_constants = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        direct_constants.push(DirectConstant {
            root_slot: u8::try_from(r.word()?).ok().filter(|&s| vx_shader::emit::is_direct_constant_slot(s))?,
            table_param: u8::try_from(r.word()?).ok()?,
            entry: r.word()?,
            // (The host keeps that many bytes readable: none read is no entry's.)
            end: r.word().filter(|end| (1..=1 << 16).contains(end))?,
        });
    }
    let n = r.word()? as usize;
    let mut promoted_cbvs = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        promoted_cbvs.push((
            u8::try_from(r.word()?).ok()?,
            u8::try_from(r.word()?).ok()?,
            r.word()?,
        ));
    }
    let n = r.word()? as usize;
    let mut promoted_srvs = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        promoted_srvs.push((
            u8::try_from(r.word()?).ok()?,
            u8::try_from(r.word()?).ok()?,
            r.word()?,
            r.word()?,
        ));
    }
    let n = r.word()? as usize;
    let mut promoted_table_srvs = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        promoted_table_srvs.push((
            u8::try_from(r.word()?).ok()?,
            u8::try_from(r.word()?).ok()?,
            r.word()?,
            u8::try_from(r.word()?).ok()?,
        ));
    }
    let promoted_bundle = u8::try_from(r.word()?).ok()?;
    let n = r.word()? as usize;
    let mut promoted_samplers = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        promoted_samplers.push((
            u8::try_from(r.word()?).ok()?,
            u8::try_from(r.word()?).ok()?,
            r.word()?,
            u8::try_from(r.word()?).ok()?,
        ));
    }
    let n = r.word()? as usize;
    let mut promoted_table_uavs = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        promoted_table_uavs.push((
            u8::try_from(r.word()?).ok()?,
            u8::try_from(r.word()?).ok()?,
            r.word()?,
            u8::try_from(r.word()?).ok()?,
        ));
    }
    let packed_shifts = r.word()? != 0;
    let raw_uav_shift_base = u8::try_from(r.word()?).ok()?;
    let flags = r.word()?;
    let stores = flags & 1 != 0;
    let stores_by_address = flags & (1 << 1) != 0;
    let stores_images = flags & (1 << 2) != 0;
    let depth_first = flags & (1 << 3) != 0;
    let threads = if flags & (1 << 4) != 0 {
        Some([r.word()?, r.word()?, r.word()?])
    } else {
        None
    };
    let code_len = r.word()?;
    let code_fnv = r.u64_le()?;
    let mut code_rules_digest = [0u8; 32];
    code_rules_digest.copy_from_slice(r.take(32)?);
    let n = r.word()? as usize;
    let mut used = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        used.push(UsedResource {
            kind: res_type(r.word()?)?,
            root: root_type(r.word()?),
            table_offset_dwords: r.word()?,
            lower_bound: r.word()?,
            stride: r.word()?,
            dwords: u8::try_from(r.word()?).ok()?,
            user_data: u8::try_from(r.word()?).ok()?,
            slot: u8::try_from(r.word()?).ok()?,
        });
    }
    r.0.is_empty().then_some((
        HostShader {
            stage,
            dxil,
            user_data,
            samplers,
            static_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            root_indexed_views,
            half_views,
            half_accesses,
            lds_meetings,
            constant_reads,
            slot_views,
            direct_constants,
            promoted_cbvs,
            promoted_srvs,
            promoted_table_srvs,
            promoted_bundle,
            promoted_samplers,
            promoted_table_uavs,
            raw_uav_shift_base,
            packed_shifts,
        },
        NativeMeta {
            used,
            stores,
            stores_by_address,
            stores_images,
            threads,
            depth_first,
            code_len,
            code_fnv,
            code_rules_digest,
        },
    ))
}

#[cfg(test)]
#[path = "../../vx-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_recovery_drops_orphan_and_reused_shader_ranges() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir()
            .join(format!("revive-shader-recovery-{}-{unique}.index", std::process::id()));
        let index = OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
        let size = (REC_HEADER + 64) as u32;
        let record = |slot: u64, key: u8, offset: u64| {
            let loc = Loc { offset, len: size };
            write_all_at(&index, &encode_index_record([key; 16], loc), FILE_HEADER + slot * INDEX_RECORD as u64).unwrap();
        };
        let end = FILE_HEADER + u64::from(size);
        record(0, 1, FILE_HEADER);
        record(1, 2, end);
        let (map, data_end, index_end) = scan_index(&index, index.metadata().unwrap().len(), end).unwrap();
        assert_eq!((map.len(), data_end, index_end), (1, end, FILE_HEADER + INDEX_RECORD as u64));
        record(2, 3, end);
        let (map, _, _) = scan_index(&index, index.metadata().unwrap().len(), end + u64::from(size)).unwrap();
        assert!(map.contains_key(&[1; 16]) && map.contains_key(&[3; 16]));
        assert!(!map.contains_key(&[2; 16]));
        drop(index);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn packed_shader_cache_roundtrip_and_code_rule_invalidation() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vx-shader-pack-{}-{unique}", std::process::id()));
        let cache = PackedCache::open(dir.clone()).expect("open packed shader cache");

        let sample_host = HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x42; 512],
            user_data: vec![UserData { index: 0, slot: 1, root: RootType::Table, dword: 4 }],
            samplers: vec![[1, 2, 3, 4]],
            static_samplers: Vec::new(),
            root_cbvs: vec![0],
            root_srvs: vec![252, 253],
            root_uavs: vec![1],
            root_indexed_views: Vec::new(),
            half_views: vec![(1, 8)],
            half_accesses: 2,
            lds_meetings: [1, 0],
            constant_reads: vec![(1, 0, 16, 0)],
            slot_views: vec![(1, 0)],
            direct_constants: vec![DirectConstant {
                root_slot: vx_shader::emit::SLOT_DIRECT_BASE,
                table_param: 1,
                entry: 2,
                end: 64,
            }],
            promoted_cbvs: vec![(128, 0, 2)],
            promoted_srvs: vec![(128, 0, 3, 256)],
            promoted_table_srvs: vec![(0, 0, 1, 2), (1, 1, 0, 7)],
            promoted_bundle: 1,
            promoted_samplers: vec![(0, 2, 1, 4)],
            promoted_table_uavs: vec![(0, 1, 10, 11)],
            raw_uav_shift_base: 1,
            packed_shifts: true,
        };
        let sample_meta = NativeMeta {
            used: vec![UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 0,
                stride: 16,
                dwords: 4,
                user_data: 0,
                slot: 1,
            }],
            stores: true,
            stores_by_address: false,
            stores_images: true,
            threads: Some([8, 8, 1]),
            depth_first: true,
            code_len: 128,
            code_fnv: 0x1234_5678,
            code_rules_digest: vx_shader::emit::code_rules_digest(128, 0x1234_5678),
        };
        let full_hash = [7u8; 32];
        let build_id = [3u8; 32];
        let static_rules = [0u8; 32];

        let mut called = 0usize;
        let (h1, m1) = cache
            .get_or_translate(VARIANT_NORMAL, &build_id, false, false, &static_rules, &full_hash, || {
                called += 1;
                Ok((sample_host.clone(), sample_meta.clone()))
            })
            .expect("cold write");
        assert_eq!(called, 1);
        assert_eq!(h1.dxil, sample_host.dxil);
        assert_eq!(h1.direct_constants, sample_host.direct_constants);
        assert_eq!(m1, sample_meta);

        cache.flush();

        // Reopen from disk to prove on-disk persistence and zero-translation warm hit.
        let reopened = PackedCache::open(dir.clone()).expect("reopen packed shader cache");
        let (h2, m2) = reopened
            .get_or_translate(VARIANT_NORMAL, &build_id, false, false, &static_rules, &full_hash, || {
                panic!("warm reopened cache must not re-translate")
            })
            .expect("warm read");
        assert_eq!(h2.dxil, sample_host.dxil);
        assert_eq!(h2.direct_constants, sample_host.direct_constants);
        assert_eq!(m2, sample_meta);

        // Corrupting the cached code_rules_digest forces re-translation on hit.
        let mut stale_meta = sample_meta.clone();
        stale_meta.code_rules_digest[0] ^= 0xFF;
        let bad_hash = [9u8; 32];
        let _ = reopened
            .get_or_translate(VARIANT_NORMAL, &build_id, false, false, &static_rules, &bad_hash, || {
                Ok((sample_host.clone(), stale_meta))
            })
            .expect("write stale digest");
        reopened.flush();
        let mut retranslated = false;
        let (_, m3) = reopened
            .get_or_translate(VARIANT_NORMAL, &build_id, false, false, &static_rules, &bad_hash, || {
                retranslated = true;
                Ok((sample_host.clone(), sample_meta.clone()))
            })
            .expect("retranslate stale");
        assert!(retranslated, "mismatched code_rules_digest must trigger re-translation");
        assert_eq!(m3, sample_meta);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn compressed_records_share_one_scratch_without_leaking_bytes() {
        let scratch = || {
            INFLATE_SCRATCH.with(|cell| {
                let buf = cell.borrow();
                (buf.as_ptr(), buf.capacity())
            })
        };
        let meta = NativeMeta::default();
        let shader = |fill: u8, len: usize| {
            let mut s = vx_shader::emit::host::stub_ps();
            s.dxil = vec![fill; len];
            s
        };
        let record = |s: &HostShader| {
            let bytes = encode_record(&encode_v5(s, &meta));
            assert_eq!(&bytes[..8], REC_TAG_LZ4);
            bytes
        };
        let large = shader(0x42, 64 << 10);
        let small = shader(0x17, 1 << 10);
        let (large_rec, small_rec) = (record(&large), record(&small));

        assert_eq!(decode_record(&large_rec), Some((large.clone(), meta.clone())));
        let kept = scratch();
        assert_eq!(decode_record(&small_rec), Some((small.clone(), meta.clone())));
        assert_eq!(decode_record(&large_rec), Some((large.clone(), meta.clone())));
        assert_eq!(scratch(), kept, "later hits must reuse the buffer");

        // A correctly signed record whose block does not fill its declared length must
        // not be completed with, or cut out of, the bytes of the record before it.
        let raw_len = u64::from_le_bytes(small_rec[8..16].try_into().unwrap());
        for declared in [raw_len - 1, raw_len + 1] {
            let mut bad = small_rec.clone();
            bad[8..16].copy_from_slice(&declared.to_le_bytes());
            let mut hasher = blake3::Hasher::new();
            hasher.update(&bad[8..16]);
            hasher.update(&bad[REC_HEADER..]);
            bad[16..REC_HEADER].copy_from_slice(&hasher.finalize().as_bytes()[..16]);
            assert_eq!(decode_record(&bad), None);
        }
        let mut damaged = small_rec.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert_eq!(decode_record(&damaged), None);
        assert_eq!(decode_record(&small_rec), Some((small, meta.clone())));

        // An oversized record is served, but its buffer is not kept.
        let huge = shader(0x42, SCRATCH_RETAIN_CAP + 1);
        assert_eq!(decode_record(&record(&huge)), Some((huge, meta.clone())));
        assert_eq!(scratch().1, 0);
        assert_eq!(decode_record(&large_rec), Some((large, meta)));
    }

    #[test]
    fn direct_constants_read_back_as_written() {
        use vx_shader::emit::SLOT_DIRECT_BASE;
        let mut s = vx_shader::emit::host::stub_ps();
        s.root_srvs = vec![SLOT_DIRECT_BASE, SLOT_DIRECT_BASE + 1];
        s.direct_constants = vec![
            DirectConstant { root_slot: SLOT_DIRECT_BASE, table_param: 3, entry: 7, end: 64 },
            DirectConstant { root_slot: SLOT_DIRECT_BASE + 1, table_param: 0, entry: 0, end: 1 << 16 },
        ];
        let meta = NativeMeta::default();
        let bytes = encode_v5(&s, &meta);
        assert_eq!(&bytes[..4], b"VSH5");
        assert_eq!(decode_v5(&bytes), Some((s.clone(), meta.clone())));
        assert_eq!(decode_v5(&bytes[..bytes.len() - 4]), None);
        let mut other = s.clone();
        other.direct_constants[0].root_slot = vx_shader::emit::SLOT_TABLES;
        assert_eq!(decode_v5(&encode_v5(&other, &meta)), None);
        s.direct_constants.clear();
        assert_ne!(encode_v5(&s, &meta), bytes);
    }

    #[test]
    fn promoted_bindings_round_trip_in_vsh5() {
        let mut s = vx_shader::emit::host::stub_ps();
        s.promoted_cbvs = vec![(128, 0, 2), (129, 1, 5)];
        s.promoted_srvs = vec![(128, 0, 3, 256)];
        s.promoted_table_srvs = vec![(0, 0, 1, 2), (1, 0, 2, 11), (2, 1, 0, 2), (3, 1, 1, 7), (5, 1, 4, 2)];
        s.promoted_bundle = 3;
        s.promoted_samplers = vec![(0, 2, 1, 4), (4, 2, 8, 2)];
        s.promoted_table_uavs = vec![(0, 1, 10, 11), (1, 1, 11, 2)];
        s.raw_uav_shift_base = 1;
        s.packed_shifts = true;

        let meta = NativeMeta::default();
        let bytes = encode_v5(&s, &meta);
        assert_eq!(&bytes[..4], b"VSH5");
        assert_eq!(decode_v5(&bytes), Some((s.clone(), meta.clone())));
        assert_eq!(s.table_srv_split().0.len(), 2);
        assert_eq!(s.bundle_range(), Some((2, 4)));
        assert_eq!(vx_shader::emit::promoted_tables_of(5, 3, 2, 2), 6);

        let mut plain = s.clone();
        plain.promoted_cbvs.clear();
        plain.promoted_srvs.clear();
        plain.promoted_table_srvs.clear();
        plain.promoted_bundle = 0;
        plain.promoted_samplers.clear();
        plain.promoted_table_uavs.clear();
        plain.raw_uav_shift_base = 0;
        plain.packed_shifts = false;
        assert_eq!(decode_v5(&encode_v5(&plain, &meta)), Some((plain.clone(), meta)));
        assert!(!plain.has_promotions());
    }

    #[test]
    #[ignore = "requires D3D12 with shader model 6.6"]
    fn page_boundary_shader_cache_replays_dispatch() {
        use vx_shader::emit::{self, host::Host};

        let host = Host::new().expect("D3D12 host");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vx-shader-boundary-{}-{unique}", std::process::id()));
        let cache = PackedCache::open(dir.clone()).expect("create empty shader cache");
        let lookup = |cache: &PackedCache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
            let build_id = build();
            let full = blake3::hash(container);
            cache
                .get_or_translate(
                    VARIANT_NORMAL,
                    build_id,
                    emit::host_uses_wave32(),
                    emit::differs_by_diagnostics(container),
                    &emit::static_rules_for(container),
                    full.as_bytes(),
                    || Ok((translate(container)?, NativeMeta::default())),
                )
                .map(|(h, _)| h)
                .expect("load shader translation")
        };

        let before = counts();
        page_boundary::resident_boundary_load(&host, |container| {
            lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
        });
        assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");
        cache.flush();

        let cache = PackedCache::open(dir.clone()).expect("reopen populated shader cache");
        page_boundary::resident_boundary_load(&host, |container| {
            lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
        });
        assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
        std::fs::remove_dir_all(dir).expect("remove test shader cache");
    }
}
