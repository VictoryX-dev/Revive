//! Append-only packed container (`pack.data` + `pack.index`) for compiled
//! host pipeline blobs.
//!
//! Replaces up to ~100,000 loose `<2-hex>/<30-hex>` files with two append-only
//! files inside each scoped entries folder:
//! - `pack.data`: 16-byte magic header followed by raw `VICBLOB1` / LZ4
//!   `VICBLOB2` records (exact same per-blob format and 16-byte BLAKE3 MAC as
//!   loose files).
//! - `pack.index`: 16-byte magic header followed by fixed 32-byte little-endian
//!   records (`[key: 16 | offset: 8 | len: 4 | crc32: 4]`).
//!
//! Startup loads `pack.index` sequentially in 64 KiB chunks into an in-memory
//! `FxHashMap`, turning ~84k–103k `on_disk()` `stat` syscalls into ~20 ns
//! hash lookups. Reads share one `FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS`
//! handle (zero `FileObject->Lock` contention and zero per-hit `CreateFileW`),
//! and the background writer batches backlogged entries into single sequential
//! appends. Existing loose `VICBLOB1`/`VICBLOB2` files remain readable via
//! dual-read fallback when legacy hex subdirectories are present.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_FLAG_RANDOM_ACCESS, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, ReadFile,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::CreateEventW;

use super::{Found, HEADER, MAX_DECOMPRESSED_BYTES, decode, encode, path_of};

pub(super) const DATA_FILE: &str = "pack.data";
pub(super) const INDEX_FILE: &str = "pack.index";

const DATA_MAGIC: &[u8; 16] = b"VICPACK1DATA0001";
const INDEX_MAGIC: &[u8; 16] = b"VICPACK1INDX0001";
const FILE_HEADER: u64 = 16;
const INDEX_RECORD: usize = 32;
const INDEX_CHUNK_RECORDS: usize = 2048;
const SCRATCH_RETAIN_CAP: usize = 2 << 20;
const MAX_RECORD_LEN: usize = MAX_DECOMPRESSED_BYTES + HEADER + 64;

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// Compact 16-byte binary key for a pipeline blob name.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Key([u8; 16]);

impl Key {
    /// Parses a 32-hex-digit pipeline name directly into 16 bytes, falling back
    /// to a truncated BLAKE3 hash for any non-hex name.
    pub(super) fn from_name(name: &str) -> Self {
        if let Some(bytes) = decode_hex_16(name) {
            return Self(bytes);
        }
        let hash = blake3::hash(name.as_bytes());
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&hash.as_bytes()[..16]);
        Self(bytes)
    }
}

fn decode_hex_16(s: &str) -> Option<[u8; 16]> {
    let b = s.as_bytes();
    if b.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        let hi = hex_nibble(b[2 * i])?;
        let lo = hex_nibble(b[2 * i + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

#[inline]
fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Location of a `VICBLOB1`/`VICBLOB2` record inside `pack.data`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Loc {
    pub(super) offset: u64,
    pub(super) len: u32,
}

struct WriterFiles {
    data: File,
    index: File,
    data_end: u64,
    index_end: u64,
}

/// Per-scope packed container shared by `Store` and the background writer.
pub(super) struct Pack {
    dir: PathBuf,
    data_path: PathBuf,
    index_path: PathBuf,
    index: RwLock<FxHashMap<Key, Loc>>,
    reader: OnceLock<File>,
    writer: Mutex<Option<WriterFiles>>,
    initial_ends: Mutex<Option<(u64, u64)>>,
    /// Whether legacy 2-hex-digit subdirectories existed when this container
    /// opened (enables dual-read fallback for pre-container loose files).
    has_legacy: bool,
}

pub(super) struct PendingWrite<'a> {
    pub(super) name: &'a str,
    pub(super) blob: &'a [u8],
    /// Optional pre-encoded `[VICBLOB1|VICBLOB2 header | payload]` built on the
    /// calling compiler worker thread so the writer thread only does sequential I/O.
    pub(super) pre_encoded: Option<&'a [u8]>,
    pub(super) replace: bool,
}

pub(super) struct WriteBuffers {
    data: Vec<u8>,
    index: Vec<u8>,
}

impl WriteBuffers {
    pub(super) const fn new() -> Self {
        Self { data: Vec::new(), index: Vec::new() }
    }
}

impl Pack {
    /// Opens an existing packed container read-only (loading its index into RAM
    /// if present) and checks once whether legacy loose subdirectories exist.
    /// Does not create `dir` or any files until the first write.
    pub(super) fn open(dir: PathBuf) -> Self {
        let data_path = dir.join(DATA_FILE);
        let index_path = dir.join(INDEX_FILE);
        let has_legacy = detect_legacy_dirs(&dir);
        let (index, ends) = load_index_readonly(&data_path, &index_path)
            .map(|(m, d, i)| (m, Some((d, i))))
            .unwrap_or_else(|| (FxHashMap::default(), None));
        Self {
            dir,
            data_path,
            index_path,
            index: RwLock::new(index),
            reader: OnceLock::new(),
            writer: Mutex::new(None),
            initial_ends: Mutex::new(ends),
            has_legacy,
        }
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(super) fn on_disk(&self, name: &str) -> bool {
        let key = Key::from_name(name);
        if self.index.read().contains_key(&key) {
            return true;
        }
        self.has_legacy
            && std::fs::metadata(path_of(&self.dir, name))
                .is_ok_and(|m| m.is_file() && m.len() > HEADER as u64)
    }

    pub(super) fn on_disk_bytes(&self, raw_key: &[u8; 16]) -> bool {
        let key = Key(*raw_key);
        if self.index.read().contains_key(&key) {
            return true;
        }
        if !self.has_legacy {
            return false;
        }
        let mut hex = [0u8; 32];
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for (i, &b) in raw_key.iter().enumerate() {
            hex[i * 2] = HEX[usize::from(b >> 4)];
            hex[i * 2 + 1] = HEX[usize::from(b & 0x0f)];
        }
        let name = std::str::from_utf8(&hex).unwrap_or("");
        std::fs::metadata(path_of(&self.dir, name))
            .is_ok_and(|m| m.is_file() && m.len() > HEADER as u64)
    }

    pub(super) fn read(&self, name: &str) -> Found {
        let key = Key::from_name(name);
        let loc = self.index.read().get(&key).copied();
        if let Some(loc) = loc {
            let found = self.read_packed(loc);
            if matches!(found, Found::Damaged) {
                let mut map = self.index.write();
                if map.get(&key) == Some(&loc) {
                    map.remove(&key);
                }
            }
            return found;
        }
        if self.has_legacy {
            return match std::fs::read(path_of(&self.dir, name)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Found::Absent,
                Err(_) => Found::Damaged,
                Ok(bytes) => decode(&bytes),
            };
        }
        Found::Absent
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

    fn read_packed(&self, loc: Loc) -> Found {
        let len = loc.len as usize;
        if len <= HEADER || len > MAX_RECORD_LEN {
            return Found::Damaged;
        }
        let Some(file) = self.reader_file() else {
            return Found::Damaged;
        };
        READ_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            if buf.len() < len {
                buf.resize(len, 0);
            }
            let found = match read_exact_at_overlapped(file, &mut buf[..len], loc.offset) {
                Ok(()) => decode(&buf[..len]),
                Err(_) => Found::Damaged,
            };
            if buf.capacity() > SCRATCH_RETAIN_CAP {
                *buf = Vec::new();
            }
            found
        })
    }

    /// Appends a batch of blobs sequentially into `pack.data` and `pack.index`,
    /// returning `(written_count, written_disk_bytes)`.
    pub(super) fn append_batch(
        &self,
        entries: &[PendingWrite<'_>],
        bufs: &mut WriteBuffers,
    ) -> io::Result<(u64, u64)> {
        if entries.is_empty() {
            return Ok((0, 0));
        }

        // Filter duplicates without touching disk when every item is already present.
        let mut to_write: Vec<(Key, usize)> = Vec::with_capacity(entries.len());
        {
            let map = self.index.read();
            for (i, entry) in entries.iter().enumerate() {
                let key = Key::from_name(entry.name);
                if !entry.replace && map.contains_key(&key) {
                    continue;
                }
                // Within the same batch, keep the last write for duplicate keys.
                if let Some(pos) = to_write.iter().position(|(k, _)| *k == key) {
                    if entry.replace {
                        to_write[pos] = (key, i);
                    }
                } else {
                    to_write.push((key, i));
                }
            }
        }
        if to_write.is_empty() {
            return Ok((0, 0));
        }

        let mut guard = self.writer.lock();
        let files = match guard.as_mut() {
            Some(files) => files,
            None => {
                let opened = self.open_writer_files()?;
                guard.insert(opened)
            }
        };

        bufs.data.clear();
        bufs.index.clear();
        bufs.index.reserve(to_write.len() * INDEX_RECORD);

        let batch_data_start = files.data_end;
        let batch_index_start = files.index_end;
        let mut next_offset = batch_data_start;
        let mut added: Vec<(Key, Loc)> = Vec::with_capacity(to_write.len());

        for (key, idx) in to_write {
            let entry = &entries[idx];
            let record_len = if let Some(pre) = entry.pre_encoded {
                let Ok(len_u32) = u32::try_from(pre.len()) else {
                    continue;
                };
                bufs.data.extend_from_slice(pre);
                len_u32
            } else {
                let (hdr, payload) = encode(entry.blob);
                let Ok(len_u32) = u32::try_from(HEADER + payload.len()) else {
                    continue;
                };
                bufs.data.reserve(len_u32 as usize);
                bufs.data.extend_from_slice(&hdr);
                bufs.data.extend_from_slice(&payload);
                len_u32
            };

            let loc = Loc { offset: next_offset, len: record_len };
            bufs.index.extend_from_slice(&encode_index_record(key, loc));
            next_offset += u64::from(record_len);
            added.push((key, loc));
        }

        if added.is_empty() {
            return Ok((0, 0));
        }

        // Write data first, then index: any crash before the index write leaves
        // only an unindexed tail that is truncated on the next writer open.
        write_all_at(&files.data, &bufs.data, batch_data_start)?;
        write_all_at(&files.index, &bufs.index, batch_index_start)?;

        let written_count = added.len() as u64;
        let written_bytes = bufs.data.len() as u64;
        files.data_end = next_offset;
        files.index_end = batch_index_start + bufs.index.len() as u64;

        if bufs.data.capacity() > SCRATCH_RETAIN_CAP {
            bufs.data = Vec::new();
        }
        if bufs.index.capacity() > SCRATCH_RETAIN_CAP {
            bufs.index = Vec::new();
        }

        {
            let mut map = self.index.write();
            for (key, loc) in added {
                map.insert(key, loc);
            }
        }

        Ok((written_count, written_bytes))
    }

    fn open_writer_files(&self) -> io::Result<WriterFiles> {
        std::fs::create_dir_all(&self.dir)?;
        let open_rw = |path: &Path| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(SHARE_ALL)
                .open(path)
        };
        let data = open_rw(&self.data_path)?;
        let index = open_rw(&self.index_path)?;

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
            self.index.write().clear();
            *self.initial_ends.lock() = None;
            return Ok(WriterFiles {
                data,
                index,
                data_end: FILE_HEADER,
                index_end: FILE_HEADER,
            });
        }

        let data_len = data.metadata()?.len();
        let index_len = index.metadata()?.len();
        if let Some((data_end, index_end)) = self.initial_ends.lock().take()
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
        *self.index.write() = map;
        Ok(WriterFiles { data, index, data_end, index_end })
    }
}

fn detect_legacy_dirs(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let b = s.as_bytes();
        if b.len() == 2
            && hex_nibble(b[0]).is_some()
            && hex_nibble(b[1]).is_some()
            && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            return true;
        }
    }
    false
}

fn load_index_readonly(data_path: &Path, index_path: &Path) -> Option<(FxHashMap<Key, Loc>, u64, u64)> {
    let open_ro = |path: &Path| {
        OpenOptions::new().read(true).share_mode(SHARE_ALL).open(path).ok()
    };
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

fn scan_index(
    index: &File,
    index_len: u64,
    data_len: u64,
) -> io::Result<(FxHashMap<Key, Loc>, u64, u64)> {
    if index_len < FILE_HEADER || data_len < FILE_HEADER {
        return Ok((FxHashMap::default(), FILE_HEADER, FILE_HEADER));
    }
    let whole = ((index_len - FILE_HEADER) / INDEX_RECORD as u64) as usize;
    let mut map = FxHashMap::with_capacity_and_hasher(whole, Default::default());
    let mut data_end = FILE_HEADER;
    let mut chunk = vec![0u8; INDEX_CHUNK_RECORDS.min(whole.max(1)) * INDEX_RECORD];
    let mut remaining = whole;
    let mut at = FILE_HEADER;

    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(index, &mut chunk[..bytes], at)?;
        for rec in chunk[..bytes].chunks_exact(INDEX_RECORD) {
            let own = u32::from_le_bytes(rec[28..32].try_into().unwrap_or_default());
            if vx_formats::deflate::crc32(0, &rec[..28]) != own {
                continue;
            }
            let offset = u64::from_le_bytes(rec[16..24].try_into().unwrap_or_default());
            let len = u32::from_le_bytes(rec[24..28].try_into().unwrap_or_default());
            let end = offset.saturating_add(u64::from(len));
            if offset < FILE_HEADER || (len as usize) <= HEADER || end > data_len {
                continue;
            }
            let key = Key(rec[..16].try_into().unwrap_or([0; 16]));
            // Later record wins (supports replacing a refused or damaged blob).
            map.insert(key, Loc { offset, len });
            data_end = data_end.max(end);
        }
        remaining -= take;
        at += bytes as u64;
    }

    let index_end = FILE_HEADER + (whole as u64) * (INDEX_RECORD as u64);
    Ok((map, data_end, index_end))
}

fn encode_index_record(key: Key, loc: Loc) -> [u8; INDEX_RECORD] {
    let mut rec = [0u8; INDEX_RECORD];
    rec[..16].copy_from_slice(&key.0);
    rec[16..24].copy_from_slice(&loc.offset.to_le_bytes());
    rec[24..28].copy_from_slice(&loc.len.to_le_bytes());
    let crc = vx_formats::deflate::crc32(0, &rec[..28]);
    rec[28..32].copy_from_slice(&crc.to_le_bytes());
    rec
}

fn read_all_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match file.seek_read(buf, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, offset)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                offset += n as u64;
            }
        }
    }
    Ok(())
}

struct ReadEvent(HANDLE);

impl Drop for ReadEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned Win32 event created by this thread.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

thread_local! {
    static READ_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static READ_EVENT: RefCell<Option<ReadEvent>> = const { RefCell::new(None) };
}

fn thread_event() -> io::Result<HANDLE> {
    READ_EVENT.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(ev) = slot.as_ref() {
            return Ok(ev.0);
        }
        // SAFETY: manual-reset unnamed event.
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        *slot = Some(ReadEvent(handle));
        Ok(handle)
    })
}

/// Lock-free positional read on a `FILE_FLAG_OVERLAPPED` handle.
fn read_exact_at_overlapped(file: &File, mut dst: &mut [u8], mut offset: u64) -> io::Result<()> {
    let handle = file.as_raw_handle() as HANDLE;
    let event = thread_event()?;
    while !dst.is_empty() {
        let chunk = dst.len().min(u32::MAX as usize) as u32;
        // SAFETY: OVERLAPPED is POD zero-initialized.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.Anonymous.Anonymous.Offset = offset as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        ov.hEvent = event;
        let mut read = 0u32;
        // SAFETY: handle is open, dst is valid for `chunk` bytes, ov lives
        // through GetOverlappedResult.
        let ok = unsafe { ReadFile(handle, dst.as_mut_ptr(), chunk, &mut read, &mut ov) };
        if ok == 0 {
            // SAFETY: thread-local Win32 error query.
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            // SAFETY: wait synchronously for our own overlapped read to complete.
            if unsafe { GetOverlappedResult(handle, &ov, &mut read, 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let n = read as usize;
        dst = &mut dst[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fresh directory under the system temp folder, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "vx-pack-unit-{}-{}-{tag}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key(bytes: [u8; 16]) -> Key {
        Key(bytes)
    }

    fn hashed(name: &str) -> Key {
        let h = blake3::hash(name.as_bytes());
        let mut out = [0u8; 16];
        out.copy_from_slice(&h.as_bytes()[..16]);
        Key(out)
    }

    fn record(k: Key, offset: u64, len: u32) -> [u8; INDEX_RECORD] {
        encode_index_record(k, Loc { offset, len })
    }

    #[test]
    fn key_from_name_parses_hex_and_hashes_everything_else() {
        let parsed = key([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45,
            0x67, 0x89,
        ]);
        assert_eq!(Key::from_name("0123456789abcdefABCDEF0123456789"), parsed);
        assert_eq!(Key::from_name("0123456789ABCDEFabcdef0123456789"), parsed);
        assert_eq!(Key::from_name(&"0".repeat(32)), key([0u8; 16]));
        assert_eq!(Key::from_name(&"f".repeat(32)), key([0xffu8; 16]));
        // Anything that is not 32 hex digits is hashed instead.
        for name in [
            "",
            "0",
            "a".repeat(31).as_str(),
            "a".repeat(33).as_str(),
            "0123456789abcdefABCDEF012345678g",
            "0123456789abcdefABCDEF01234567 8",
            "CS_AlphTransmissionPrefilterMip",
        ] {
            assert_eq!(Key::from_name(name), hashed(name), "{name:?}");
        }
        // Distinct non-hex names do not collide here.
        assert_ne!(Key::from_name("a"), Key::from_name("b"));
    }

    #[test]
    fn decode_hex_16_and_hex_nibble_accept_only_ascii_hex() {
        assert_eq!(
            decode_hex_16("0123456789abcdefABCDEF0123456789"),
            Some([
                0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45,
                0x67, 0x89,
            ])
        );
        assert_eq!(decode_hex_16(&"0".repeat(32)), Some([0u8; 16]));
        for bad in [
            "",
            "0",
            "0".repeat(31).as_str(),
            "0".repeat(33).as_str(),
            "g0000000000000000000000000000000",
            "0000000000000000000000000000000g",
            "0000000000000000000000000000000 ",
            " 0000000000000000000000000000000",
        ] {
            assert_eq!(decode_hex_16(bad), None, "{bad:?}");
        }
        for c in b'0'..=b'9' {
            assert_eq!(hex_nibble(c), Some(c - b'0'));
        }
        for c in b'a'..=b'f' {
            assert_eq!(hex_nibble(c), Some(c - b'a' + 10));
        }
        for c in b'A'..=b'F' {
            assert_eq!(hex_nibble(c), Some(c - b'A' + 10));
        }
        for c in [0u8, b'/', b':', b'@', b'G', b'g', b'`', b' ', 0x80, 0xff] {
            assert_eq!(hex_nibble(c), None, "{c:#x}");
        }
    }

    #[test]
    fn encode_index_record_lays_out_key_offset_len_and_crc() {
        let k = key([0xAB; 16]);
        let rec = record(k, 0x1122_3344_5566_7788, 0x99AA_BBCC);
        assert_eq!(&rec[..16], &[0xAB; 16]);
        assert_eq!(&rec[16..24], &0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(&rec[24..28], &0x99AA_BBCCu32.to_le_bytes());
        let crc = vx_formats::deflate::crc32(0, &rec[..28]).to_le_bytes();
        assert_eq!(&rec[28..32], &crc);
        // Deterministic, and every field feeds the CRC.
        assert_eq!(record(k, 0x1122_3344_5566_7788, 0x99AA_BBCC), rec);
        let other_key = record(key([0xAC; 16]), 0x1122_3344_5566_7788, 0x99AA_BBCC);
        let other_offset = record(k, 0x1122_3344_5566_7789, 0x99AA_BBCC);
        let other_len = record(k, 0x1122_3344_5566_7788, 0x99AA_BBCD);
        assert_eq!(&other_key[..16], &[0xAC; 16]);
        assert_ne!(&other_key[28..32], &rec[28..32]);
        assert_ne!(&other_offset[28..32], &rec[28..32]);
        assert_ne!(&other_len[28..32], &rec[28..32]);
    }

    #[test]
    fn scan_index_skips_invalid_records_and_lets_later_ones_win() {
        let scratch = Scratch::new("scan");
        let path = scratch.0.join("index");
        let a = key([0x11; 16]);
        let b = key([0x22; 16]);
        let c = key([0x33; 16]);
        let d = key([0x44; 16]);
        let e = key([0x55; 16]);
        let f = key([0x66; 16]);

        let mut bad_crc = record(b, 16, 100);
        bad_crc[31] ^= 1;
        let mut bytes = vec![0u8; FILE_HEADER as usize];
        bytes.extend_from_slice(&record(a, 16, 100));
        bytes.extend_from_slice(&bad_crc);
        bytes.extend_from_slice(&record(c, 8, 100)); // offset below the header
        bytes.extend_from_slice(&record(d, 16, HEADER as u32)); // no room for a payload
        bytes.extend_from_slice(&record(e, 150, 100)); // runs past data_len
        bytes.extend_from_slice(&record(f, 32, 40));
        bytes.extend_from_slice(&record(a, 64, 50)); // later record for the same key
        bytes.extend_from_slice(&[0xAD; 7]); // torn tail
        std::fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();
        let len = bytes.len() as u64;

        let (map, data_end, index_end) = scan_index(&file, len, 200).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get(&a),
            Some(&Loc {
                offset: 64,
                len: 50
            })
        );
        assert_eq!(
            map.get(&f),
            Some(&Loc {
                offset: 32,
                len: 40
            })
        );
        assert_eq!(data_end, 116);
        assert_eq!(index_end, FILE_HEADER + 7 * INDEX_RECORD as u64);

        // A too-short index or data file maps nothing.
        for (index_len, data_len) in [(0u64, 200u64), (15, 200), (100, 0), (100, 15)] {
            let (map, data_end, index_end) = scan_index(&file, index_len, data_len).unwrap();
            assert!(map.is_empty());
            assert_eq!((data_end, index_end), (FILE_HEADER, FILE_HEADER));
        }
        // A header-only index has no records.
        let (map, data_end, index_end) = scan_index(&file, FILE_HEADER, 200).unwrap();
        assert!(map.is_empty());
        assert_eq!((data_end, index_end), (FILE_HEADER, FILE_HEADER));
    }

    #[test]
    fn load_index_readonly_requires_both_magic_headers() {
        let scratch = Scratch::new("load");
        let data_path = scratch.0.join(DATA_FILE);
        let index_path = scratch.0.join(INDEX_FILE);
        let a = key([0x01; 16]);
        let b = key([0x02; 16]);

        // Missing files.
        assert!(load_index_readonly(&data_path, &index_path).is_none());
        std::fs::write(&data_path, [0u8; 16]).unwrap();
        assert!(load_index_readonly(&data_path, &index_path).is_none());

        let mut data = Vec::from(*DATA_MAGIC);
        data.extend_from_slice(&[0u8; 300]);
        let mut index = Vec::from(*INDEX_MAGIC);
        index.extend_from_slice(&record(a, 16, 100));
        index.extend_from_slice(&record(b, 32, 40));
        std::fs::write(&data_path, &data).unwrap();
        std::fs::write(&index_path, &index).unwrap();

        let (map, data_end, index_end) = load_index_readonly(&data_path, &index_path).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get(&a),
            Some(&Loc {
                offset: 16,
                len: 100
            })
        );
        assert_eq!(
            map.get(&b),
            Some(&Loc {
                offset: 32,
                len: 40
            })
        );
        assert_eq!(data_end, 116);
        assert_eq!(index_end, FILE_HEADER + 2 * INDEX_RECORD as u64);

        // A wrong magic on either file refuses the whole index.
        let mut wrong_data = data.clone();
        wrong_data[0] ^= 1;
        std::fs::write(&data_path, &wrong_data).unwrap();
        assert!(load_index_readonly(&data_path, &index_path).is_none());
        std::fs::write(&data_path, &data).unwrap();
        let mut wrong_index = index.clone();
        wrong_index[15] ^= 1;
        std::fs::write(&index_path, &wrong_index).unwrap();
        assert!(load_index_readonly(&data_path, &index_path).is_none());
        std::fs::write(&index_path, &index).unwrap();

        // A file shorter than its header is refused.
        std::fs::write(&data_path, &data[..15]).unwrap();
        assert!(load_index_readonly(&data_path, &index_path).is_none());
        std::fs::write(&data_path, &data).unwrap();
        std::fs::write(&index_path, &index[..FILE_HEADER as usize - 1]).unwrap();
        assert!(load_index_readonly(&data_path, &index_path).is_none());
    }

    #[test]
    fn read_and_write_all_at_loop_until_done() {
        let scratch = Scratch::new("io");
        let path = scratch.0.join("file");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        write_all_at(&file, b"hello", 4).unwrap();
        write_all_at(&file, b"ab", 0).unwrap();
        write_all_at(&file, b"", 100).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 9);

        let mut all = [0u8; 9];
        read_all_at(&file, &mut all, 0).unwrap();
        assert_eq!(&all, b"ab\0\0hello");
        let mut tail = [0u8; 5];
        read_all_at(&file, &mut tail, 4).unwrap();
        assert_eq!(&tail, b"hello");
        // Zero-length reads succeed anywhere, including past the end.
        read_all_at(&file, &mut [], 1000).unwrap();
        // A short read at or across the end is an unexpected EOF.
        let mut past = [0u8; 1];
        assert_eq!(
            read_all_at(&file, &mut past, 9).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut across = [0u8; 5];
        assert_eq!(
            read_all_at(&file, &mut across, 5).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn detect_legacy_dirs_needs_a_two_hex_digit_folder() {
        let scratch = Scratch::new("legacy");
        // Missing directory and an empty one.
        assert!(!detect_legacy_dirs(&scratch.0.join("missing")));
        assert!(!detect_legacy_dirs(&scratch.0));

        // A two-hex-digit folder (either case) is the old layout.
        std::fs::create_dir(scratch.0.join("A0")).unwrap();
        assert!(detect_legacy_dirs(&scratch.0));

        // A two-hex-digit file, a three-character name and a non-hex folder are not.
        let plain = Scratch::new("legacy-plain");
        std::fs::write(plain.0.join("ab"), b"x").unwrap();
        std::fs::create_dir(plain.0.join("abc")).unwrap();
        std::fs::create_dir(plain.0.join("zz")).unwrap();
        std::fs::create_dir(plain.0.join("a")).unwrap();
        assert!(!detect_legacy_dirs(&plain.0));

        // A lone non-hex folder with a hex-digit file beside it stays false.
        let mixed = Scratch::new("legacy-mixed");
        std::fs::write(mixed.0.join("00"), b"x").unwrap();
        assert!(!detect_legacy_dirs(&mixed.0));
    }
}
