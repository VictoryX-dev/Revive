//! The shader pack: one file of programs compiled ahead of time, each in place
//! of its translation where the folder has no file for the program
//! (`shader-pack.bin`, tag `VICPACK1`).
//!
//! `revive-runtime compile-shader-pack` writes it. For a console program of the
//! pipeline catalogue the translator emits HLSL, the command compiles that twice
//! (for the portable view heap and for the wide one, as the folder's
//! `heap-2097152` builds are), checks both builds as the layer will ([`check`],
//! [`placed`]), makes a pipeline of each on the host and packs those that passed
//! ([`Entry::pack`], [`encode`], [`write`]). A program that fails any step is
//! left out, so the pack never holds a build the layer would refuse for its
//! interface.
//!
//! # Which file
//! `REVIVE_SHADER_PACK` says ([`choice`]): `0`, `off`, `false` or `no` for none;
//! a path for that file; unset, `1`, `on` or `auto` for the first that exists of
//! `shader-pack.bin` in the cache folder (`REVIVE_CACHE_DIR`, or the default
//! one), beside the pipelines' folder when `REVIVE_PIPELINE_CACHE_DIR` names
//! one, and in the replacements' folder ([`candidates`]). With the replacements
//! off (`REVIVE_SHADER_REPLACE=0`) there is no pack either: every shader is
//! then the translation's.
//!
//! # What is served from it
//! A file of the folder always wins ([`pick`]). For a program without one the
//! pack's entry becomes a [`File`] like the folder's: the portable build with
//! the wide one as its `wide`, the binding declarations parsed as the folder's
//! sidecars are, checked the same way. It is made at the program's first use and
//! kept ([`Pack::file`]): a pack of every program costs what the programs in
//! use take, not what the file holds. An entry that does not check is refused
//! with one line and the translation is used.
//!
//! Left to the translation whatever the pack holds: the hashes of
//! `REVIVE_NATIVE_SHADERS`, and every vertex program while
//! `REVIVE_ZERO_GS_RECT` is on (a replaced rectangle vertex program is then
//! taken for one that expands its rectangles itself, which a compiled
//! translation does not).
//!
//! A pack is compiled for one translator and one class of host. Its header
//! carries what identifies them ([`translator_abi`]); with another build of the
//! layer, another GPU class or other translation switches the pack is not used
//! (one line), until the command writes it again.
//!
//! # The pipelines' warm manifest
//! [`identity`] is part of `shader_replace::identity`: the content of the pack
//! in use, or that none is. Adding, changing or taking away a pack therefore
//! gives the manifest another identity, and no pipeline made with the old
//! shaders is taken for a current one.
//!
//! # File
//! Little endian. The length is exactly the header, the table and the payload.
//!
//! ```text
//! header, 128 bytes
//!   0  "VICPACK1"
//!   8  version u32 (1)
//!  12  header length u32 (128)
//!  16  record length u32 (88)
//!  20  entries u32
//!  24  payload bytes u64
//!  32  translator identity [32]
//!  64  BLAKE3 of bytes 0..64, the table and the payload [32]
//!  96  zero [32]
//! table, one record per entry, ascending by (hash, stage), none twice
//!   0  hash u64          the program's 16 hex digits as a number
//!   8  stage u8          0 vertex, 1 pixel, 2 compute, 3 mesh
//!   9  zero [7]
//!  16  offset u64        of the entry's block, from the file's start
//!  24  lengths u32 x 4   the .cbvs, .srvs, .tsrvs and .tuavs texts (0: none)
//!  40  portable build    LZ4 block length u32, container length u32
//!  48  wide build        LZ4 block length u32, container length u32
//!  56  BLAKE3 of the block [32]
//! payload: the blocks in table order, none apart: the four texts, then the
//!   two builds, each an LZ4 block
//! ```
//!
//! The whole file is hashed when it is opened ([`Pack::read`]), before anything
//! in it is believed: a file cut short, overwritten or not a pack is refused
//! with one line and nothing of it is used. A block is hashed again when it is
//! read for its program, so a file changed under a running process is noticed
//! too.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use vx_shader::emit::HostShader;
use vx_shader::{Container, FourCC, HwStage, ShaderKind};

use super::{File, REFUSED, ReplacementHash, STAGES};

/// The file's first bytes.
pub const MAGIC: &[u8; 8] = b"VICPACK1";
/// The layout this build reads and writes.
pub const VERSION: u32 = 1;
/// The pack's name where it is looked for.
pub const FILE_NAME: &str = "shader-pack.bin";
/// The variable that names the pack or turns it off.
pub const SWITCH: &str = "REVIVE_SHADER_PACK";
/// The view heap's slots a program's wide build is compiled for
/// (`-DHEAP_SLOTS=2097152`); the portable build takes the source's default.
pub const WIDE_HEAP_SLOTS: u32 = 2_097_152;

const HEADER: usize = 128;
const RECORD: usize = 88;
/// The part of the header the content hash covers: all before the hash.
const HASHED_HEADER: usize = 64;
/// More entries than any catalogue has programs: a header saying more is not a pack's.
const MAX_ENTRIES: u32 = 1 << 20;
/// The longest container and the longest declaration text an entry may hold.
const MAX_CONTAINER: u32 = 64 << 20;
const MAX_TEXT: u32 = 1 << 20;

/// A program's two builds and its binding declarations: what the compiler hands
/// over for packing, and what an entry of a pack decodes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The program's hash: its 16 hex digits as a number.
    pub hash: u64,
    /// 0 vertex, 1 pixel, 2 compute, 3 mesh ([`stage_id`]).
    pub stage: u8,
    /// The container compiled for the portable view heap.
    pub dxil_1m: Vec<u8>,
    /// The container compiled for the wide view heap ([`WIDE_HEAP_SLOTS`]).
    pub dxil_2m: Vec<u8>,
    /// The `.cbvs`, `.srvs`, `.tsrvs` and `.tuavs` texts, as the folder's
    /// sidecars are written; empty for none.
    pub cbvs: String,
    pub srvs: String,
    pub tsrvs: String,
    pub tuavs: String,
}

/// The number a pack keeps for a stage the layer names `stage`.
pub fn stage_id(stage: &str) -> Option<u8> {
    STAGES.iter().position(|s| s.0 == stage).map(|at| at as u8)
}

/// The layer's name of the stage a pack numbers `id`.
pub fn stage_of(id: u8) -> Option<&'static str> {
    STAGES.get(usize::from(id)).map(|s| s.0)
}

/// A declaration text as a pack keeps it: empty when it declares nothing
/// (blank lines and comments only), so that no entry holds a text the
/// sidecar readers refuse for declaring nothing.
pub fn effective(text: &str) -> &str {
    let declares = text
        .lines()
        .any(|line| !line.split('#').next().unwrap_or_default().trim().is_empty());
    if declares { text } else { "" }
}

/// One record of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    hash: u64,
    stage: u8,
    offset: u64,
    /// The lengths of the `.cbvs`, `.srvs`, `.tsrvs` and `.tuavs` texts.
    texts: [u32; 4],
    /// Per build, portable then wide: the LZ4 block's and the container's length.
    builds: [(u32, u32); 2],
    block: [u8; 32],
}

impl Record {
    /// The length of the entry's block in the payload.
    fn len(&self) -> u64 {
        self.texts.iter().map(|&n| u64::from(n)).sum::<u64>()
            + self
                .builds
                .iter()
                .map(|&(packed, _)| u64::from(packed))
                .sum::<u64>()
    }

    fn encode(&self) -> [u8; RECORD] {
        let mut out = [0u8; RECORD];
        out[0..8].copy_from_slice(&self.hash.to_le_bytes());
        out[8] = self.stage;
        out[16..24].copy_from_slice(&self.offset.to_le_bytes());
        let lengths = self.texts.into_iter().chain(
            self.builds
                .into_iter()
                .flat_map(|(packed, raw)| [packed, raw]),
        );
        for (at, length) in lengths.enumerate() {
            out[24 + 4 * at..28 + 4 * at].copy_from_slice(&length.to_le_bytes());
        }
        out[56..88].copy_from_slice(&self.block);
        out
    }

    fn decode(bytes: &[u8]) -> Result<Record, String> {
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        let long = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
        let record = Record {
            hash: long(0),
            stage: bytes[8],
            offset: long(16),
            texts: [word(24), word(28), word(32), word(36)],
            builds: [(word(40), word(44)), (word(48), word(52))],
            block: bytes[56..88].try_into().expect("32 bytes"),
        };
        let name = format!("{:016x}", record.hash);
        if stage_of(record.stage).is_none() {
            return Err(format!(
                "entry {name}: stage {} (0 to 3 are known)",
                record.stage
            ));
        }
        if bytes[9..16].iter().any(|&b| b != 0) {
            return Err(format!("entry {name}: bytes set where a record has none"));
        }
        if record.texts.iter().any(|&n| n > MAX_TEXT) {
            return Err(format!(
                "entry {name}: a declaration text of more than {MAX_TEXT} bytes"
            ));
        }
        for (packed, raw) in record.builds {
            if packed == 0 || raw == 0 {
                return Err(format!("entry {name}: a build of no bytes"));
            }
            if raw > MAX_CONTAINER || u64::from(packed) > 2 * u64::from(MAX_CONTAINER) {
                return Err(format!(
                    "entry {name}: a build of more than {MAX_CONTAINER} bytes"
                ));
            }
        }
        Ok(record)
    }

    /// The entry a block of this record's holds.
    fn unpack(&self, block: &[u8]) -> Result<Entry, String> {
        if block.len() as u64 != self.len() {
            return Err(format!(
                "a block of {} bytes where its record says {}",
                block.len(),
                self.len()
            ));
        }
        let mut rest = block;
        let mut take = |len: u32| {
            let (taken, left) = rest.split_at(len as usize);
            rest = left;
            taken
        };
        let mut texts = Vec::with_capacity(4);
        for (at, &len) in self.texts.iter().enumerate() {
            let text = std::str::from_utf8(take(len))
                .map_err(|_| format!("its {} text is not UTF-8", TEXTS[at]))?;
            texts.push(text.to_owned());
        }
        let mut builds = Vec::with_capacity(2);
        for (at, &(packed, raw)) in self.builds.iter().enumerate() {
            let container = lz4_flex::block::decompress(take(packed), raw as usize)
                .map_err(|e| format!("its {} build does not unpack ({e})", BUILDS[at]))?;
            if container.len() != raw as usize {
                return Err(format!(
                    "its {} build unpacks to {} bytes where its record says {raw}",
                    BUILDS[at],
                    container.len()
                ));
            }
            builds.push(container);
        }
        let [cbvs, srvs, tsrvs, tuavs]: [String; 4] = texts.try_into().expect("four texts");
        let [dxil_1m, dxil_2m]: [Vec<u8>; 2] = builds.try_into().expect("two builds");
        Ok(Entry {
            hash: self.hash,
            stage: self.stage,
            dxil_1m,
            dxil_2m,
            cbvs,
            srvs,
            tsrvs,
            tuavs,
        })
    }
}

/// The declaration texts and the builds, as lines name them.
const TEXTS: [&str; 4] = [".cbvs", ".srvs", ".tsrvs", ".tuavs"];
const BUILDS: [&str; 2] = ["portable", "wide"];

/// An entry as the file holds it: its record and its block.
#[derive(Debug, Clone)]
pub struct Packed {
    record: Record,
    block: Vec<u8>,
}

impl Packed {
    /// The bytes it takes in the payload.
    pub fn len(&self) -> usize {
        self.block.len()
    }

    pub fn is_empty(&self) -> bool {
        self.block.is_empty()
    }
}

impl Entry {
    /// The entry compressed for the file.
    pub fn pack(&self) -> Result<Packed, String> {
        if stage_of(self.stage).is_none() {
            return Err(format!("stage {} (0 to 3 are known)", self.stage));
        }
        let texts = [&self.cbvs, &self.srvs, &self.tsrvs, &self.tuavs];
        let mut block = Vec::new();
        let mut lengths = [0u32; 4];
        for (at, text) in texts.into_iter().enumerate() {
            lengths[at] = u32::try_from(text.len())
                .ok()
                .filter(|&n| n <= MAX_TEXT)
                .ok_or_else(|| format!("a {} text of {} bytes", TEXTS[at], text.len()))?;
            block.extend_from_slice(text.as_bytes());
        }
        let mut builds = [(0u32, 0u32); 2];
        for (at, container) in [&self.dxil_1m, &self.dxil_2m].into_iter().enumerate() {
            let raw = u32::try_from(container.len())
                .ok()
                .filter(|&n| n > 0 && n <= MAX_CONTAINER)
                .ok_or_else(|| format!("a {} build of {} bytes", BUILDS[at], container.len()))?;
            let packed = lz4_flex::block::compress(container);
            let length = u32::try_from(packed.len())
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| {
                    format!(
                        "a {} build that packs to {} bytes",
                        BUILDS[at],
                        packed.len()
                    )
                })?;
            builds[at] = (length, raw);
            block.extend_from_slice(&packed);
        }
        let record = Record {
            hash: self.hash,
            stage: self.stage,
            offset: 0,
            texts: lengths,
            builds,
            block: *blake3::hash(&block).as_bytes(),
        };
        Ok(Packed { record, block })
    }
}

/// The hash the header holds: of its bytes before the hash, the table and the payload.
fn content_hash(header: &[u8], rest: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&header[..HASHED_HEADER]);
    hash.update(rest);
    *hash.finalize().as_bytes()
}

/// A pack's bytes: `entries` in the file's order, for the translator `abi`
/// identifies ([`translator_abi`]). An error for two entries of one program.
pub fn encode(abi: &[u8; 32], mut entries: Vec<Packed>) -> Result<Vec<u8>, String> {
    let key = |e: &Packed| (e.record.hash, e.record.stage);
    entries.sort_by_key(key);
    if let Some(pair) = entries.windows(2).find(|w| key(&w[0]) == key(&w[1])) {
        return Err(format!(
            "two entries for {:016x}.{}",
            pair[0].record.hash,
            stage_of(pair[0].record.stage).unwrap_or("?")
        ));
    }
    layout(abi, entries)
}

/// The file of `entries` as they come, each block after the one before it.
fn layout(abi: &[u8; 32], mut entries: Vec<Packed>) -> Result<Vec<u8>, String> {
    let count = u32::try_from(entries.len())
        .ok()
        .filter(|&n| n <= MAX_ENTRIES)
        .ok_or_else(|| format!("{} entries, more than a pack holds", entries.len()))?;
    let first = (HEADER + entries.len() * RECORD) as u64;
    let mut offset = first;
    for entry in &mut entries {
        entry.record.offset = offset;
        offset += entry.block.len() as u64;
    }
    let whole =
        usize::try_from(offset).map_err(|_| "a pack longer than this host addresses".to_owned())?;
    let mut out = Vec::with_capacity(whole);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(HEADER as u32).to_le_bytes());
    out.extend_from_slice(&(RECORD as u32).to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&(offset - first).to_le_bytes());
    out.extend_from_slice(abi);
    out.resize(HEADER, 0);
    for entry in &entries {
        out.extend_from_slice(&entry.record.encode());
    }
    for entry in &entries {
        out.extend_from_slice(&entry.block);
    }
    let hash = content_hash(&out[..HEADER], &out[HEADER..]);
    out[HASHED_HEADER..HASHED_HEADER + 32].copy_from_slice(&hash);
    Ok(out)
}

/// Writes a pack to `path` whole: to `<path>.tmp` beside it, renamed over
/// `path` once every byte is on the disk, so the file under `path` is never a
/// part of one. The bytes written.
pub fn write(path: &Path, abi: &[u8; 32], entries: Vec<Packed>) -> Result<u64, String> {
    let bytes = encode(abi, entries)?;
    let mut name = path
        .file_name()
        .ok_or_else(|| format!("{} names no file", path.display()))?
        .to_owned();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    let written = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} cannot be written: {e}", path.display()));
    }
    Ok(bytes.len() as u64)
}

/// What a header says, checked against the file's length.
struct Header {
    entries: usize,
    payload: u64,
    abi: [u8; 32],
    hash: [u8; 32],
}

fn header(bytes: &[u8; HEADER], whole: u64) -> Result<Header, String> {
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
    if &bytes[..8] != MAGIC {
        return Err("not a shader pack (it does not begin VICPACK1)".to_owned());
    }
    if word(8) != VERSION {
        return Err(format!(
            "a pack of version {}, this build reads version {VERSION}",
            word(8)
        ));
    }
    if word(12) as usize != HEADER || word(16) as usize != RECORD {
        return Err(format!(
            "a header of {} bytes with records of {}, not {HEADER} and {RECORD}",
            word(12),
            word(16)
        ));
    }
    let entries = word(20);
    if entries > MAX_ENTRIES {
        return Err(format!("{entries} entries, more than a pack holds"));
    }
    if bytes[HASHED_HEADER + 32..].iter().any(|&b| b != 0) {
        return Err("bytes set where a header has none".to_owned());
    }
    let payload = u64::from_le_bytes(bytes[24..32].try_into().expect("8 bytes"));
    let says = (HEADER as u64 + u64::from(entries) * RECORD as u64).checked_add(payload);
    if says != Some(whole) {
        return Err(format!(
            "{whole} bytes where its header says {} (cut short or overwritten)",
            says.map_or_else(|| "more than a file holds".to_owned(), |n| n.to_string())
        ));
    }
    Ok(Header {
        entries: entries as usize,
        payload,
        abi: bytes[32..64].try_into().expect("32 bytes"),
        hash: bytes[HASHED_HEADER..HASHED_HEADER + 32]
            .try_into()
            .expect("32 bytes"),
    })
}

/// The table's records, each as it must be: ascending by program without a
/// repeat, the blocks one after another from the table's end to the file's.
fn records(table: &[u8], payload: u64) -> Result<Vec<Record>, String> {
    let mut records = Vec::with_capacity(table.len() / RECORD);
    let mut offset = (HEADER + table.len()) as u64;
    for bytes in table.chunks_exact(RECORD) {
        let record = Record::decode(bytes)?;
        if records
            .last()
            .is_some_and(|last: &Record| (last.hash, last.stage) >= (record.hash, record.stage))
        {
            return Err(format!(
                "entry {:016x}: out of order or listed twice",
                record.hash
            ));
        }
        if record.offset != offset {
            return Err(format!(
                "entry {:016x}: its block is not where the one before it ends",
                record.hash
            ));
        }
        offset += record.len();
        records.push(record);
    }
    if offset != (HEADER + table.len()) as u64 + payload {
        return Err("its blocks do not fill its payload".to_owned());
    }
    Ok(records)
}

/// Every entry of a pack's bytes: what [`encode`] was given, in the file's
/// order, and the translator identity of its header. For the command's own
/// check of what it wrote, and the tests.
pub fn decode(bytes: &[u8]) -> Result<([u8; 32], Vec<Entry>), String> {
    let pack = Pack::read(
        Box::new(std::io::Cursor::new(bytes.to_vec())),
        bytes.len() as u64,
        PathBuf::from(FILE_NAME),
    )?;
    let entries = (0..pack.records.len())
        .map(|at| pack.entry(at))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((pack.abi, entries))
}

/// Where a pack's bytes are read from: the file, or bytes in memory.
trait Source: Read + Seek + Send {}
impl<T: Read + Seek + Send> Source for T {}

/// An opened pack: its table, and its file for the blocks.
struct Pack {
    path: PathBuf,
    abi: [u8; 32],
    /// The content hash of its header, found true when it was opened.
    hash: [u8; 32],
    whole: u64,
    records: Vec<Record>,
    /// Per record, the file made of its entry at the program's first use;
    /// `None` inside for an entry that was refused.
    files: Vec<OnceLock<Option<File>>>,
    source: Mutex<Box<dyn Source>>,
}

impl Pack {
    fn open(path: &Path) -> Result<Pack, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("it cannot be opened ({e})"))?;
        let whole = file
            .metadata()
            .map_err(|e| format!("its length cannot be read ({e})"))?
            .len();
        Pack::read(Box::new(file), whole, path.to_owned())
    }

    /// Reads the header and the table and hashes the whole of `source`, `whole`
    /// bytes long. Nothing of it is taken before its hash is found true.
    fn read(mut source: Box<dyn Source>, whole: u64, path: PathBuf) -> Result<Pack, String> {
        let unreadable = |e: std::io::Error| format!("it cannot be read ({e})");
        if whole < HEADER as u64 {
            return Err(format!(
                "{whole} bytes, less than a pack's header (cut short, or not a pack)"
            ));
        }
        let mut head = [0u8; HEADER];
        source.seek(SeekFrom::Start(0)).map_err(unreadable)?;
        source.read_exact(&mut head).map_err(unreadable)?;
        let says = header(&head, whole)?;
        let mut table = vec![0u8; says.entries * RECORD];
        source.read_exact(&mut table).map_err(unreadable)?;
        let mut hash = blake3::Hasher::new();
        hash.update(&head[..HASHED_HEADER]);
        hash.update(&table);
        let mut left = says.payload;
        let mut chunk = vec![0u8; left.min(1 << 20) as usize];
        while left > 0 {
            let take = left.min(chunk.len() as u64) as usize;
            source.read_exact(&mut chunk[..take]).map_err(unreadable)?;
            hash.update(&chunk[..take]);
            left -= take as u64;
        }
        if *hash.finalize().as_bytes() != says.hash {
            return Err(
                "its contents do not match its BLAKE3 (corrupt, or changed after it was written)"
                    .to_owned(),
            );
        }
        let records = records(&table, says.payload)?;
        Ok(Pack {
            path,
            abi: says.abi,
            hash: says.hash,
            whole,
            files: records.iter().map(|_| OnceLock::new()).collect(),
            records,
            source: Mutex::new(source),
        })
    }

    fn find(&self, hash: u64, stage: u8) -> Option<usize> {
        self.records
            .binary_search_by_key(&(hash, stage), |r| (r.hash, r.stage))
            .ok()
    }

    /// Read and verify the compressed block, including its binding declarations.
    fn block(&self, record: &Record) -> Result<Vec<u8>, String> {
        let mut block = vec![0u8; record.len() as usize];
        {
            let mut source = self.source.lock().unwrap_or_else(|e| e.into_inner());
            source
                .seek(SeekFrom::Start(record.offset))
                .and_then(|_| source.read_exact(&mut block))
                .map_err(|e| format!("its bytes cannot be read from the pack ({e})"))?;
        }
        if *blake3::hash(&block).as_bytes() != record.block {
            return Err("its bytes in the pack changed after the pack was opened".to_owned());
        }
        Ok(block)
    }

    fn entry(&self, at: usize) -> Result<Entry, String> {
        let record = &self.records[at];
        record.unpack(&self.block(record)?)
    }

    /// The usable file of program `hash` of stage number `stage`, made of the
    /// pack's entry at the first call. None for a program the pack does not
    /// hold, and for one whose entry was refused (said once).
    fn file(&self, hash: u64, stage: u8) -> Option<&File> {
        let at = self.find(hash, stage)?;
        self.files[at]
            .get_or_init(
                || match self.entry(at).and_then(|entry| file_of(&entry, &self.path)) {
                    Ok(file) => Some(file),
                    Err(why) => {
                        REFUSED.fetch_add(1, Relaxed);
                        tracing::warn!(
                            pack = %self.path.display(),
                            hash = format_args!("{hash:016x}"),
                            stage = stage_of(stage).unwrap_or("?"),
                            "shader pack entry refused: {why}; the translation is used"
                        );
                        None
                    }
                },
            )
            .as_ref()
    }
}

/// Return previously checked builds without decompressing them. A bad file or
/// different translator invalidates the entire pack. A block that fails its
/// own hash after opening is a miss for just that program.
pub fn read_reusable(path: &Path, expected_abi: &[u8; 32]) -> HashMap<(u64, u8), Packed> {
    let pack = match Pack::open(path) {
        Ok(pack) if &pack.abi == expected_abi => pack,
        Ok(_) => return HashMap::new(),
        Err(why) => {
            tracing::warn!(pack = %path.display(), "shader pack: cannot reuse file: {why}");
            return HashMap::new();
        }
    };
    pack.records
        .iter()
        .filter_map(|record| {
            let block = pack.block(record).ok()?;
            Some((
                (record.hash, record.stage),
                Packed {
                    record: record.clone(),
                    block,
                },
            ))
        })
        .collect()
}

/// An entry as a file of the folder is: the portable build, checked as
/// `load` checks a file, with the wide build as its variant and the binding
/// declarations parsed and checked as the folder's sidecars are. `pack` is the
/// pack's path: the file is named as if the pack were its folder, for the lines.
fn file_of(entry: &Entry, pack: &Path) -> Result<File, String> {
    let &(stage, kind) = STAGES
        .get(usize::from(entry.stage))
        .ok_or_else(|| format!("stage {}", entry.stage))?;
    let name = format!("{:016x}.{stage}.dxil", entry.hash);
    let mut base = super::from_bytes(pack.join(&name), entry.dxil_1m.clone(), stage, kind)?;
    if !entry.cbvs.is_empty() {
        base.cbvs = super::cbvs_of(&entry.cbvs).map_err(|why| format!(".cbvs: {why}"))?;
    }
    if !entry.srvs.is_empty() {
        let (shift, srvs) = super::srvs_of(&entry.srvs).map_err(|why| format!(".srvs: {why}"))?;
        base.srv_shift_dword = Some(shift);
        base.srvs = srvs;
    }
    if !entry.tsrvs.is_empty() {
        (base.tsrv_shift_dword, base.tsrvs) =
            super::tsrvs_of(&entry.tsrvs).map_err(|why| format!(".tsrvs: {why}"))?;
    }
    if !entry.tuavs.is_empty() {
        if !matches!(kind, ShaderKind::Compute | ShaderKind::Pixel) {
            return Err(".tuavs: table UAVs are for compute and pixel programs".to_owned());
        }
        base.tuavs = super::tuavs_of(&entry.tuavs).map_err(|why| format!(".tuavs: {why}"))?;
    }
    base.validate_sidecars(false)?;
    // The wide build takes the portable one's declarations, as a file of
    // `heap-2097152` takes those of the file it is a variant of.
    let mut wide = super::from_bytes(
        pack.join("heap-2097152").join(&name),
        entry.dxil_2m.clone(),
        stage,
        kind,
    )
    .map_err(|why| format!("wide build: {why}"))?;
    wide.cbvs.clone_from(&base.cbvs);
    wide.srvs.clone_from(&base.srvs);
    wide.srv_shift_dword = base.srv_shift_dword;
    wide.tsrvs.clone_from(&base.tsrvs);
    wide.tsrv_shift_dword = base.tsrv_shift_dword;
    wide.tuavs.clone_from(&base.tuavs);
    wide.validate_sidecars(false)
        .map_err(|why| format!("wide build: {why}"))?;
    base.wide = Some(Box::new(wide));
    Ok(base)
}

/// What `REVIVE_SHADER_PACK` asks for.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Off,
    /// The first that exists of the usual places.
    Auto,
    Named(PathBuf),
}

/// `0`, `off`, `false` or `no` for no pack; unset, empty, `1`, `on`, `true`,
/// `yes` or `auto` for the usual places; anything else names the file (the
/// spaces around it left out, as for `REVIVE_SHADER_REPLACE`).
fn choice(value: Option<&OsStr>) -> Choice {
    let Some(value) = value else {
        return Choice::Auto;
    };
    let Some(text) = value.to_str() else {
        return Choice::Named(PathBuf::from(value));
    };
    let text = text.trim();
    match text.to_ascii_lowercase().as_str() {
        "" | "1" | "on" | "true" | "yes" | "auto" => Choice::Auto,
        "0" | "off" | "false" | "no" => Choice::Off,
        _ => Choice::Named(PathBuf::from(text)),
    }
}

/// Where a pack is looked for when none is named, in order: the cache folder
/// (where `compile-shader-pack` writes it), beside a named pipelines' folder,
/// the replacements' folder.
fn candidates(
    cache: Option<&Path>,
    pipelines: Option<&Path>,
    folder: Option<&Path>,
) -> Vec<PathBuf> {
    let mut looked: Vec<PathBuf> = Vec::new();
    let beside = pipelines.map(|dir| {
        dir.parent()
            .map_or_else(|| dir.join(".."), Path::to_path_buf)
    });
    for dir in [
        cache.map(Path::to_path_buf),
        beside,
        folder.map(Path::to_path_buf),
    ]
    .into_iter()
    .flatten()
    {
        let path = dir.join(FILE_NAME);
        if !looked.contains(&path) {
            looked.push(path);
        }
    }
    looked
}

/// Whether `name` is the pack's name or its writer's temporary one: in the
/// replacements' folder such a file is the pack, not a replacement, and it is
/// neither loaded as one nor counted with the folder's files (its content has
/// its own part in the identity).
pub(super) fn is_pack_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        name.eq_ignore_ascii_case(FILE_NAME)
            || name.eq_ignore_ascii_case(&format!("{FILE_NAME}.tmp"))
    })
}

/// What [`open`] found.
enum State {
    /// Switched off, none found, or the file refused: no program is the pack's.
    None,
    Loaded(Pack),
}

static STATE: OnceLock<State> = OnceLock::new();

/// Finds and opens the pack, once, as `shader_replace::open` reads the folder:
/// `folder` is the replacements' folder, `None` with the replacements off.
pub(super) fn open(folder: Option<&Path>) {
    STATE.get_or_init(|| {
        let Some(folder) = folder else {
            tracing::info!("shader pack: off with the replacements (REVIVE_SHADER_REPLACE=0)");
            return State::None;
        };
        let path = match choice(std::env::var_os(SWITCH).as_deref()) {
            Choice::Off => {
                tracing::info!("shader pack: off ({SWITCH}=0), every program without a replacement file is the translation's");
                return State::None;
            }
            Choice::Named(path) => path,
            Choice::Auto => {
                let cache = vx_core::Config::load().ok().map(|cfg| cfg.cache_dir);
                // The pipelines' folder the variable names, read as the app reads it.
                let named = std::env::var_os("REVIVE_PIPELINE_CACHE_DIR");
                let pipelines = vx_core::config::pipelines_override(named.as_deref(), None).map(|(dir, _)| dir);
                let looked = candidates(cache.as_deref(), pipelines.as_deref(), Some(folder));
                match looked.iter().find(|path| path.is_file()) {
                    Some(path) => path.clone(),
                    None => {
                        let looked: Vec<String> = looked.iter().map(|p| p.display().to_string()).collect();
                        tracing::debug!(looked = %looked.join(", "), "shader pack: none found");
                        return State::None;
                    }
                }
            }
        };
        match Pack::open(&path) {
            Ok(pack) => {
                tracing::info!(
                    file = %pack.path.display(),
                    entries = pack.records.len(),
                    bytes = pack.whole,
                    blake3 = %&blake3::Hash::from(pack.hash).to_hex()[..16],
                    "shader pack: opened"
                );
                State::Loaded(pack)
            }
            Err(why) => {
                tracing::warn!(
                    file = %path.display(),
                    "shader pack refused: {why}; every program without a replacement file is the translation's \
                     (compile-shader-pack writes it again)"
                );
                State::None
            }
        }
    });
}

/// The pack in use: opened, holding something, and compiled for this
/// translator and host ([`translator_abi`]). Whether it is for them is found at
/// the first call, when the host is known as it is for `SHADOW`'s policy, and
/// said once.
fn active() -> Option<&'static Pack> {
    static USABLE: OnceLock<bool> = OnceLock::new();
    let State::Loaded(pack) = STATE.get()? else {
        return None;
    };
    if pack.records.is_empty() {
        return None;
    }
    USABLE
        .get_or_init(|| {
            // The host's GPU class is part of the identity; the translator learns it when the
            // host device is made.
            let _ = super::policy_host(super::NO_HOST.load(Relaxed), crate::host::host);
            let same = translator_abi() == pack.abi;
            if same {
                tracing::info!(file = %pack.path.display(), entries = pack.records.len(), "shader pack: in use");
            } else {
                tracing::warn!(
                    file = %pack.path.display(),
                    "shader pack not used: it was compiled for another build of the layer, another GPU class or \
                     other translation switches; every program without a replacement file is the translation's \
                     (compile-shader-pack writes it again)"
                );
            }
            same
        })
        .then_some(pack)
}

/// The hashes `REVIVE_NATIVE_SHADERS` leaves to the translation, as numbers.
fn native(hash: u64) -> bool {
    static NATIVE: OnceLock<HashSet<u64>> = OnceLock::new();
    NATIVE
        .get_or_init(|| {
            std::env::var("REVIVE_NATIVE_SHADERS")
                .unwrap_or_default()
                .split_ascii_whitespace()
                .filter_map(|hash| ReplacementHash::parse(hash).map(|h| h.0))
                .collect()
        })
        .contains(&hash)
}

/// Whether the pack's entry for a program of `stage` is left to the
/// translation, whatever the pack holds: a hash the user keeps native, or a
/// vertex program while replaced rectangle vertex programs are taken for ones
/// that expand their rectangles themselves (`zero_gs_rects`).
fn left_to_translation(stage: &str, native: bool, zero_gs_rects: bool) -> bool {
    native || (stage == "vertex" && zero_gs_rects)
}

/// The pack's usable file for program `hash` of `stage`, if a pack is in use
/// and holds one.
pub(super) fn file(hash: ReplacementHash, stage: &'static str) -> Option<&'static File> {
    let pack = active()?;
    let id = stage_id(stage)?;
    pack.find(hash.0, id)?;
    if left_to_translation(
        stage,
        native(hash.0),
        crate::pipeline::host::zero_gs_rect_enabled(),
    ) {
        return None;
    }
    pack.file(hash.0, id)
}

/// The file a program runs: the folder's when it has one, else the pack's.
/// `packed` is not asked while the folder has a file.
pub(super) fn pick<'a>(
    loose: Option<&'a File>,
    packed: impl FnOnce() -> Option<&'a File>,
) -> Option<&'a File> {
    loose.or_else(packed)
}

/// The pack's part of the replacements' identity (`shader_replace::identity`):
/// the content of the pack in use, or that none is. Off, not found, refused,
/// empty and compiled for another translator all leave every program to the
/// folder and the translation, and are one identity.
pub(super) fn identity() -> [u8; 32] {
    identity_of(active().map(|pack| (&pack.hash, &pack.abi)))
}

fn identity_of(pack: Option<(&[u8; 32], &[u8; 32])>) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"shader pack v1\0");
    match pack {
        None => {
            hash.update(b"none");
        }
        Some((content, abi)) => {
            hash.update(b"pack");
            hash.update(content);
            hash.update(abi);
        }
    }
    *hash.finalize().as_bytes()
}

/// What identifies the translator a pack is compiled for, and the layer that
/// binds its programs: their sources, the package version, the host's GPU class
/// as the translator knows it, and every switch a translation reads. Not the
/// view heap's limits: a pack holds a build for each.
///
/// The host's class is known once the host device is made ([`host_ready`] for
/// the command; the layer has its device before its first translation).
pub fn translator_abi() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    // v2: acyclic-only ps_6_6/cs_6_6 AOT selection + geometry-inclusive ranking.
    part(b"shader pack translator v2");
    part(sources());
    part(env!("CARGO_PKG_VERSION").as_bytes());
    part(&[u8::from(cfg!(feature = "diagnostics"))]);
    part(&vx_shader::emit::loop_limit().to_le_bytes());
    part(&[
        u8::from(vx_shader::emit::host_uses_wave32()),
        u8::from(vx_shader::emit::host_nvidia()),
        u8::from(vx_shader::emit::host_point_loads()),
        u8::from(vx_shader::emit::host_uses_native_f16()),
        u8::from(vx_shader::emit::host_is_amd()),
        u8::from(vx_shader::emit::host_amd_rdna4()),
        u8::from(vx_shader::emit::host_is_rdna2()),
        u8::from(vx_shader::emit::bounced_light_fix()),
        u8::from(vx_shader::emit::host_native_amd()),
        u8::from(vx_shader::emit::host_amd_fast_fp()),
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
        u8::from(vx_shader::emit::defer_pixel_discards()),
        u8::from(vx_shader::emit::mesh_wave32_asked()),
        u8::from(vx_shader::emit::pixel_wave_skip_enabled()),
        u8::from(vx_shader::emit::promote_bindings_enabled()),
    ]);
    part(
        vx_shader::emit::no_live_quads_key()
            .as_deref()
            .unwrap_or_default()
            .as_bytes(),
    );
    // The switch below can name a file whose contents change under one name.
    part(&vx_shader::emit::profile_overrides_digest());
    for name in vx_shader::SWITCHES {
        part(name.as_bytes());
        match std::env::var_os(name) {
            Some(value) => {
                part(&[1]);
                part(value.as_encoded_bytes());
            }
            None => part(&[0]),
        }
    }
    *hash.finalize().as_bytes()
}

/// The hash of the translator's sources and data and of the layer's pipeline
/// sources (this file among them), taken once.
fn sources() -> &'static [u8; 32] {
    static SOURCES: OnceLock<[u8; 32]> = OnceLock::new();
    SOURCES.get_or_init(|| {
        let mut hash = blake3::Hasher::new();
        let data = crate::pipeline::SHADER_DATA_SOURCES
            .iter()
            .chain(crate::pipeline::PIPELINE_SOURCES);
        let texts = vx_shader::sources()
            .iter()
            .copied()
            .chain(data.map(|&(_, text)| text));
        for text in texts {
            hash.update(&(text.len() as u64).to_le_bytes());
            hash.update(text.as_bytes());
        }
        *hash.finalize().as_bytes()
    })
}

/// Makes the host device and probes its view heap, so that a translation and
/// [`translator_abi`] are the layer's on this host: for the command, before its
/// first program. Whether there is a device.
pub fn host_ready() -> bool {
    let made = crate::host::host().is_some();
    crate::descriptor::host::probe_view_limit();
    made
}

/// Whether the folder read at the start has a usable file for program `hash`
/// of stage number `stage`: the layer runs that file whatever a pack holds, so
/// the command compiles nothing for the program. After `shader_replace::open`.
pub fn covered(hash: u64, stage: u8) -> bool {
    stage_of(stage)
        .is_some_and(|stage| super::files().contains_key(&(ReplacementHash(hash), stage)))
}

/// Why the compiler's builds of a program are not packed, if they are not:
/// the checks the layer makes of an entry and at the program's first use, made
/// now, so that no pack holds an entry the layer would refuse, and those that
/// keep a pipeline with the program as it is without the pack.
///
/// `lists` is the program's translation through the lists
/// (`vx_shader::emit::translate_with_lists`), whose interface a replacement
/// takes; `plain` the root signature dwords of its plain translation
/// (`HostShader::root_dwords` of `vx_shader::emit::translate`), which the
/// program has without the pack (not asked of a compute program).
///
/// - Both builds are containers of the stage with the bindings their
///   declarations cover ([`file_of`]).
/// - The layer puts each in place of the translation
///   (`shader_replace::install`, which says why when it does not).
/// - Each has the translation's input, output and primitive signatures
///   ([`same_signatures`]): the pipeline's other stages link to it as to the
///   translation.
/// - The stage's root parameters with the build in place take no more dwords
///   than without the pack; for a compute program, the only stage of its
///   pipeline, no more than a root signature holds.
pub fn check(entry: &Entry, lists: &HostShader, plain: Option<u32>) -> Result<(), String> {
    placed(entry, lists, plain).map(drop)
}

/// [`check`], giving the translation with each build in its place as the layer
/// puts it there, the portable build's first and the wide one's: what a
/// pipeline of the program is made of with the pack, for a caller that makes
/// one of each on the host before it packs the entry.
pub fn placed(
    entry: &Entry,
    lists: &HostShader,
    plain: Option<u32>,
) -> Result<[HostShader; 2], String> {
    let stage = stage_of(entry.stage).ok_or_else(|| format!("stage {}", entry.stage))?;
    if super::stage_name(lists.stage) != Some(stage) {
        return Err(format!(
            "a {stage} entry for a translation of stage {:?}",
            lists.stage
        ));
    }
    let hash = format!("{:016x}", entry.hash);
    let file = file_of(entry, Path::new(FILE_NAME))?;
    if file.uses_promoted_bindings() && !vx_shader::emit::promote_bindings_enabled() {
        return Err("its promoted bindings are switched off on this host".to_owned());
    }
    let wide = file
        .wide
        .as_deref()
        .expect("file_of attaches the wide build");
    let mut placed = Vec::with_capacity(2);
    for (build, variant) in BUILDS.iter().zip([&file, wide]) {
        let mut host = lists.clone();
        if super::install(&hash, stage, variant, &mut host).is_none() {
            return Err(format!(
                "{build} build: the layer refuses it for this program (see the warning before)"
            ));
        }
        same_signatures(&variant.bytes, &lists.dxil)
            .map_err(|why| format!("{build} build: {why}"))?;
        let dwords = host.root_dwords();
        let most = match (lists.stage, plain) {
            (HwStage::Cs, _) => vx_shader::emit::ROOT_SIGNATURE_DWORDS,
            (_, Some(plain)) => plain,
            (_, None) => {
                return Err("the root dwords of its plain translation are not given".to_owned());
            }
        };
        if dwords > most {
            return Err(format!(
                "{build} build: its root parameters take {dwords} dwords, the program's {most} without the pack"
            ));
        }
        placed.push(host);
    }
    Ok(placed.try_into().expect("one translation a build"))
}

/// One element of a signature part (`ISG1`, `OSG1`, `PSG1`): 32 bytes, its
/// name at an offset from the part's start.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Element {
    stream: u32,
    name: String,
    index: u32,
    system_value: u32,
    component: u32,
    register: u32,
    mask: u8,
    /// Inputs: the components always read. Outputs: those never written.
    usage: u8,
}

/// The elements of signature part `part` of a container, ordered by name and
/// index; none for a container without the part.
fn elements(container: &Container, part: FourCC) -> Result<Vec<Element>, String> {
    let Some(part) = container.part(part) else {
        return Ok(Vec::new());
    };
    let data = part.data;
    let short = || format!("a {} part cut short", part.fourcc);
    let word = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(short)
    };
    let count = word(0)? as usize;
    let first = word(4)? as usize;
    if count > 4096 {
        return Err(format!("a {} part of {count} elements", part.fourcc));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = first + 32 * i;
        let name = data.get(word(at + 4)? as usize..).ok_or_else(short)?;
        let name = name.split(|&b| b == 0).next().unwrap_or_default();
        let [mask, usage] =
            [data.get(at + 24).copied(), data.get(at + 25).copied()].map(|b| b.ok_or_else(short));
        out.push(Element {
            stream: word(at)?,
            name: String::from_utf8_lossy(name).to_ascii_uppercase(),
            index: word(at + 8)?,
            system_value: word(at + 12)?,
            component: word(at + 16)?,
            register: word(at + 20)?,
            mask: mask?,
            usage: usage?,
        });
    }
    out.sort();
    Ok(out)
}

/// Whether a compiled build links where the translation does: every input,
/// output and primitive element the translation has and no other, each with
/// the translation's system value, component type, register and components.
/// Of the components it may read no more than the translation reads, and it
/// must write every one the translation writes, so each stage it meets in a
/// pipeline is given and takes what it does beside the translation.
fn same_signatures(build: &[u8], translation: &[u8]) -> Result<(), String> {
    let build =
        Container::parse(build).map_err(|e| format!("its container does not parse ({e})"))?;
    let translation = Container::parse(translation)
        .map_err(|e| format!("the translation's container does not parse ({e})"))?;
    for part in [FourCC::ISG1, FourCC::OSG1, FourCC::PSG1] {
        let ours = elements(&build, part)?;
        let theirs = elements(&translation, part)?;
        if ours.len() != theirs.len() {
            return Err(format!(
                "{part}: {} elements, the translation's has {}",
                ours.len(),
                theirs.len()
            ));
        }
        for (a, b) in ours.iter().zip(&theirs) {
            let same = (
                a.stream,
                &a.name,
                a.index,
                a.system_value,
                a.component,
                a.register,
                a.mask,
            ) == (
                b.stream,
                &b.name,
                b.index,
                b.system_value,
                b.component,
                b.register,
                b.mask,
            );
            if !same {
                return Err(format!(
                    "{part}: {}{} is not as the translation's {}{}",
                    a.name, a.index, b.name, b.index
                ));
            }
            // An input's byte is what is read, an output's what is never written: either
            // way no bit may be set that the translation's does not set.
            if a.usage & !b.usage != 0 {
                return Err(format!(
                    "{part}: {}{} reads or leaves unwritten components the translation's does not",
                    a.name, a.index
                ));
            }
        }
    }
    Ok(())
}

/// How the pipelines of the catalogue use a program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Use {
    /// The catalogue's pipelines it is a stage of.
    pub pipelines: u32,
    /// Those of them that drew (`drawn-pipelines.txt`); a compute pipeline
    /// counts, the list has graphics pipelines only.
    pub drawn: u32,
    /// It is the pixel program of a pipeline that can take a quad sample mask,
    /// or of one that took one (`quad-pipelines.txt`). The masked variant is
    /// translated independently from the original container, even for pack hits.
    pub quad: bool,
}

/// What the pipeline catalogue of a folder says of its programs' use
/// (`created-pipelines.bin`, `drawn-pipelines.txt`, `quad-pipelines.txt`, as
/// `pipeline::created` writes them), for the command to choose and order what
/// it compiles.
#[derive(Debug, Default)]
pub struct Catalogue {
    /// The folder has a pipelines file: without one nothing is known of a
    /// program's pipelines.
    pub listed: bool,
    /// The pipelines read.
    pub pipelines: usize,
    /// The keys of the drawn list, and those of them that are a pipeline read.
    pub drawn: usize,
    pub drawn_found: usize,
    uses: HashMap<(u64, u8), Use>,
}

impl Catalogue {
    /// How the catalogue's pipelines use program `hash` of stage number `stage`.
    pub fn of(&self, hash: u64, stage: u8) -> Use {
        self.uses.get(&(hash, stage)).copied().unwrap_or_default()
    }
}

/// The catalogue's stages by number, as `pipeline::created` numbers them.
const CATALOGUE_STAGES: [&str; 8] = [
    "vertex",
    "pixel",
    "domain",
    "hull",
    "geometry",
    "compute",
    "amplification",
    "mesh",
];
const PIPELINES_FILE: &str = "created-pipelines.bin";
const PIPELINES_TAG: &[u8; 8] = b"VICPSOS1";

/// Reads the catalogue of the pipelines' folder `dir`. A missing pipelines
/// file gives a catalogue that lists nothing; the record a writer was cut off
/// in ends the reading, as it does for the layer.
pub fn catalogue(dir: &Path) -> std::io::Result<Catalogue> {
    let keys = |file: &str| -> std::io::Result<HashSet<String>> {
        match std::fs::read_to_string(dir.join(file)) {
            Ok(text) => Ok(text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
            Err(e) => Err(e),
        }
    };
    let bytes = match std::fs::read(dir.join(PIPELINES_FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Catalogue::default()),
        Err(e) => return Err(e),
    };
    Ok(catalogue_of(
        &bytes,
        &keys("drawn-pipelines.txt")?,
        &keys("quad-pipelines.txt")?,
    ))
}

fn catalogue_of(bytes: &[u8], drawn: &HashSet<String>, quads: &HashSet<String>) -> Catalogue {
    let mut out = Catalogue {
        drawn: drawn.len(),
        ..Catalogue::default()
    };
    let Some(mut rest) = bytes.strip_prefix(PIPELINES_TAG) else {
        return out;
    };
    out.listed = true;
    while let Some((len, after)) = rest.split_first_chunk::<4>() {
        let Some((body, after)) = after.split_at_checked(u32::from_le_bytes(*len) as usize) else {
            break;
        };
        rest = after;
        let Some(pipeline) = pipeline_of(body) else {
            continue;
        };
        out.pipelines += 1;
        let was_drawn = pipeline.compute || drawn.contains(&pipeline.key);
        out.drawn_found += usize::from(!pipeline.compute && drawn.contains(&pipeline.key));
        let quad = pipeline.quad || quads.contains(&pipeline.key);
        for &(stage, hash) in &pipeline.shaders {
            let Some(id) = stage_id(stage) else { continue };
            let used = out.uses.entry((hash, id)).or_default();
            used.pipelines += 1;
            used.drawn += u32::from(was_drawn);
            used.quad |= quad && stage == "pixel";
        }
    }
    out
}

/// A pipeline of the catalogue: its shaders, its key across runs and what its
/// state says of it.
struct Pipeline {
    shaders: Vec<(&'static str, u64)>,
    key: String,
    compute: bool,
    /// Its state can take a quad sample mask (`GraphicsState::takes_quad_mask`).
    quad: bool,
}

/// A record's body: its shaders (count, then per shader the stage's number and
/// the hash), whether a state follows, and the state's subobjects (type,
/// length, data). None for a body that is not one.
fn pipeline_of(body: &[u8]) -> Option<Pipeline> {
    let (&count, mut rest) = body.split_first()?;
    let mut shaders = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let (&stage, after) = rest.split_first()?;
        let (hash, after) = after.split_first_chunk::<8>()?;
        shaders.push((
            *CATALOGUE_STAGES.get(usize::from(stage))?,
            u64::from_le_bytes(*hash),
        ));
        rest = after;
    }
    let (&stream, raw) = rest.split_first()?;
    let state = if stream == 0 {
        None
    } else {
        Some(graphics_state(raw)?)
    };
    let mut key = blake3::Hasher::new();
    for &(stage, hash) in &shaders {
        key.update(stage.as_bytes());
        key.update(format!("{hash:016x}").as_bytes());
    }
    key.update(
        state
            .as_ref()
            .map(|g| g.describe())
            .unwrap_or_default()
            .as_bytes(),
    );
    Some(Pipeline {
        compute: shaders.iter().any(|s| s.0 == "compute"),
        quad: state.as_ref().is_some_and(|g| g.takes_quad_mask()),
        key: key.finalize().to_hex()[..32].to_owned(),
        shaders,
    })
}

/// The graphics state a record's subobjects make, read as the layer reads
/// them back (`pipeline::created`): an input layout from its names and
/// fields, any other subobject as the title's bytes at +4, in the room of the
/// largest so a short one reads zeros. None for subobjects cut short.
fn graphics_state(raw: &[u8]) -> Option<crate::pipeline::host::GraphicsState> {
    const INPUT_LAYOUT: u32 = 12;
    let mut state = crate::pipeline::host::GraphicsState::default();
    let mut rest = raw;
    let word = |rest: &mut &[u8]| {
        let (word, after) = rest.split_first_chunk::<4>()?;
        *rest = after;
        Some(u32::from_le_bytes(*word))
    };
    while !rest.is_empty() {
        let kind = word(&mut rest)?;
        let len = word(&mut rest)? as usize;
        let (data, after) = rest.split_at_checked(len)?;
        rest = after;
        if kind == INPUT_LAYOUT {
            let mut at = data;
            let Some(count) = word(&mut at) else { continue };
            let mut names = Vec::new();
            let mut fields = Vec::new();
            let whole = (0..count).try_for_each(|_| {
                let len = word(&mut at)? as usize;
                let (name, after) = at.split_at_checked(len)?;
                at = after;
                names.push(CString::new(name).ok()?);
                let mut field = [0u32; 6];
                for f in &mut field {
                    *f = word(&mut at)?;
                }
                fields.push(field);
                Some(())
            });
            if whole.is_some() {
                state.set_input_layout(names, fields);
            }
        } else {
            let mut subobject = [0u8; 4 + 336];
            subobject[..4].copy_from_slice(&kind.to_le_bytes());
            let copied = data.len().min(336);
            subobject[4..4 + copied].copy_from_slice(&data[..copied]);
            // SAFETY: a whole subobject of any type the state reads, zeros past the record's data.
            unsafe { state.read(kind, subobject.as_ptr()) };
        }
    }
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A container of `parts`, its digest set.
    fn container(parts: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let table = 32 + 4 * parts.len();
        let total = table + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"DXBC");
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        let mut at = table;
        for (_, data) in parts {
            out.extend_from_slice(&(at as u32).to_le_bytes());
            at += 8 + data.len();
        }
        for (name, data) in parts {
            out.extend_from_slice(*name);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        }
        let digest = vx_shader::emit::container_digest(&out);
        out[4..20].copy_from_slice(&digest);
        out
    }

    /// A `DXIL` part of a program of `kind` (DXIL's number of the stage) whose
    /// code is `filler` bytes of `tag`.
    fn program(kind: u16, tag: u8, filler: usize) -> Vec<u8> {
        let mut bitcode = vec![0x42, 0x43, 0xc0, 0xde];
        bitcode.extend(std::iter::repeat_n(tag, filler.next_multiple_of(4)));
        let mut part = Vec::new();
        part.extend_from_slice(&((u32::from(kind) << 16) | 0x66).to_le_bytes());
        part.extend_from_slice(&(((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        part.extend_from_slice(b"DXIL");
        part.extend_from_slice(&0x0001_0006u32.to_le_bytes());
        part.extend_from_slice(&16u32.to_le_bytes());
        part.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
        part.extend_from_slice(&bitcode);
        part
    }

    /// A `PSV0` part binding `resources`: (type, space, lower, upper, kind).
    fn psv(resources: &[(u32, u32, u32, u32, u32)]) -> Vec<u8> {
        let mut part = Vec::new();
        part.extend_from_slice(&0u32.to_le_bytes());
        part.extend_from_slice(&(resources.len() as u32).to_le_bytes());
        if !resources.is_empty() {
            part.extend_from_slice(&24u32.to_le_bytes());
        }
        for &(kind, space, lower, upper, resource_kind) in resources {
            for word in [kind, space, lower, upper, resource_kind, 0] {
                part.extend_from_slice(&word.to_le_bytes());
            }
        }
        part
    }

    /// A signature part of `rows`: (name, index, system value, component type,
    /// register, mask, usage).
    fn signature(rows: &[(&str, u32, u32, u32, u32, u8, u8)]) -> Vec<u8> {
        let mut part = Vec::new();
        part.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        part.extend_from_slice(&8u32.to_le_bytes());
        let mut names = Vec::new();
        let mut next = 8 + 32 * rows.len() as u32;
        for &(name, index, system_value, component, register, mask, usage) in rows {
            for word in [0, next, index, system_value, component, register] {
                part.extend_from_slice(&word.to_le_bytes());
            }
            part.extend_from_slice(&[mask, usage, 0, 0]);
            part.extend_from_slice(&0u32.to_le_bytes());
            next += name.len() as u32 + 1;
            names.extend_from_slice(name.as_bytes());
            names.push(0);
        }
        part.extend_from_slice(&names);
        part
    }

    const COMPUTE: u16 = 5;
    const VERTEX: u16 = 1;

    /// A compute container that binds nothing, told apart by `tag`.
    fn plain(tag: u8) -> Vec<u8> {
        container(&[(b"PSV0", psv(&[])), (b"DXIL", program(COMPUTE, tag, 4096))])
    }

    fn entry(hash: u64, tag: u8) -> Entry {
        Entry {
            hash,
            stage: 2,
            dxil_1m: plain(tag),
            dxil_2m: plain(tag.wrapping_add(1)),
            cbvs: String::new(),
            srvs: String::new(),
            tsrvs: String::new(),
            tuavs: String::new(),
        }
    }

    const ABI: [u8; 32] = [7; 32];

    fn packed(entries: &[Entry]) -> Vec<u8> {
        encode(&ABI, entries.iter().map(|e| e.pack().unwrap()).collect()).unwrap()
    }

    fn opened(bytes: Vec<u8>) -> Result<Pack, String> {
        let whole = bytes.len() as u64;
        Pack::read(
            Box::new(std::io::Cursor::new(bytes)),
            whole,
            PathBuf::from(FILE_NAME),
        )
    }

    /// The header's hash set again after a test changed what it covers.
    fn rehashed(mut bytes: Vec<u8>) -> Vec<u8> {
        let hash = content_hash(&bytes[..HEADER], &bytes[HEADER..]);
        bytes[HASHED_HEADER..HASHED_HEADER + 32].copy_from_slice(&hash);
        bytes
    }

    #[test]
    fn a_pack_decodes_to_what_was_encoded_in_program_order() {
        let mut with_texts = entry(0x0123_4567_89ab_cdef, 1);
        with_texts.stage = 1;
        with_texts.dxil_1m = container(&[(b"PSV0", psv(&[])), (b"DXIL", program(0, 1, 512))]);
        with_texts.dxil_2m = container(&[(b"PSV0", psv(&[])), (b"DXIL", program(0, 2, 512))]);
        with_texts.cbvs = "128 0 3\n".to_owned();
        with_texts.tuavs = "# table UAVs\n0 1 10 buf\n".to_owned();
        let entries = vec![
            entry(0xffff_0000_0000_0001, 9),
            with_texts,
            entry(0x0123_4567_89ab_cdef, 5),
        ];
        let bytes = packed(&entries);
        assert_eq!(&bytes[..8], MAGIC);
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            VERSION
        );
        let (abi, decoded) = decode(&bytes).unwrap();
        assert_eq!(abi, ABI);
        // Ascending by hash, then by stage: the pixel entry before the compute one of its hash.
        assert_eq!(
            decoded,
            vec![entries[1].clone(), entries[2].clone(), entries[0].clone()]
        );
        // The builds are compressed: 4 KiB of one byte takes far less.
        assert!(
            bytes.len()
                < entries
                    .iter()
                    .map(|e| e.dxil_1m.len() + e.dxil_2m.len())
                    .sum::<usize>()
                    / 4
        );
        // The same entries in another order give the same file.
        assert_eq!(
            packed(&[entries[2].clone(), entries[0].clone(), entries[1].clone()]),
            bytes
        );
    }

    #[test]
    fn an_empty_pack_is_a_pack_and_two_entries_of_a_program_are_not() {
        let (abi, entries) = decode(&packed(&[])).unwrap();
        assert_eq!((abi, entries.len()), (ABI, 0));
        let twice = encode(
            &ABI,
            vec![entry(1, 1).pack().unwrap(), entry(1, 2).pack().unwrap()],
        );
        assert!(
            twice
                .unwrap_err()
                .contains("two entries for 0000000000000001.compute")
        );
        let mut unknown = entry(1, 1);
        unknown.stage = 4;
        assert!(unknown.pack().is_err());
        let mut hollow = entry(1, 1);
        hollow.dxil_2m.clear();
        assert!(hollow.pack().unwrap_err().contains("wide build of 0 bytes"));
    }

    #[test]
    fn a_file_that_is_not_a_whole_pack_is_refused_and_never_read_further() {
        let good = packed(&[entry(1, 1), entry(2, 3)]);
        assert!(opened(good.clone()).is_ok());

        let mut magic = good.clone();
        magic[..8].copy_from_slice(b"VICPACK2");
        assert!(opened(magic).err().unwrap().contains("not a shader pack"));

        let mut version = good.clone();
        version[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert!(
            opened(rehashed(version))
                .err()
                .unwrap()
                .contains("version 2")
        );

        // Cut anywhere: in the header, in the table, in the payload, by one byte.
        for len in [
            0,
            7,
            HEADER - 1,
            HEADER,
            HEADER + RECORD + 3,
            good.len() - 1,
        ] {
            let why = opened(good[..len].to_vec()).err().unwrap();
            assert!(why.contains("cut short"), "{len}: {why}");
        }
        let mut longer = good.clone();
        longer.push(0);
        assert!(
            opened(longer)
                .err()
                .unwrap()
                .contains("cut short or overwritten")
        );

        // One bit anywhere outside the stored hash: the table, a text, a build.
        for at in [
            20,
            33,
            HEADER + 3,
            HEADER + 60,
            HEADER + 2 * RECORD + 1,
            good.len() - 1,
        ] {
            let mut flipped = good.clone();
            flipped[at] ^= 0x10;
            let why = opened(flipped).err().unwrap();
            assert!(
                why.contains("BLAKE3")
                    || why.contains("header says")
                    || why.contains("more than a pack"),
                "{at}: {why}"
            );
        }
        // And in the stored hash itself.
        let mut hash = good.clone();
        hash[HASHED_HEADER] ^= 1;
        assert!(opened(hash).err().unwrap().contains("BLAKE3"));
        // Nothing may follow the hash in the header.
        let mut tail = good.clone();
        tail[HEADER - 1] = 1;
        assert!(
            opened(tail)
                .err()
                .unwrap()
                .contains("bytes set where a header has none")
        );
        // Arbitrary bytes of any length are refused, not parsed.
        for len in [1usize, 64, 128, 300, 5000] {
            let noise: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
            assert!(opened(noise).is_err());
            let mut tagged: Vec<u8> = (0..len.max(8)).map(|i| (i * 13 + 1) as u8).collect();
            tagged[..8].copy_from_slice(MAGIC);
            assert!(opened(tagged).is_err());
        }
    }

    #[test]
    fn a_table_with_a_true_hash_must_still_be_in_order_and_tile_the_payload() {
        let good = packed(&[entry(1, 1), entry(2, 3)]);
        let (a, b) = (HEADER, HEADER + RECORD);
        // The entries as a writer that does not sort them would lay them out.
        let unsorted = layout(
            &ABI,
            vec![entry(2, 3).pack().unwrap(), entry(1, 1).pack().unwrap()],
        )
        .unwrap();
        assert!(opened(unsorted).err().unwrap().contains("out of order"));
        // The second a copy of the first: listed twice.
        let mut twice = good.clone();
        twice.copy_within(a..b, b);
        assert!(
            opened(rehashed(twice))
                .err()
                .unwrap()
                .contains("out of order or listed twice")
        );
        // A block that does not begin where the one before it ends.
        let mut apart = good.clone();
        apart[b + 16] ^= 1;
        assert!(
            opened(rehashed(apart))
                .err()
                .unwrap()
                .contains("not where the one before it ends")
        );
        // A stage the layer does not know, and a build of no bytes.
        let mut stage = good.clone();
        stage[a + 8] = 9;
        assert!(opened(rehashed(stage)).err().unwrap().contains("stage 9"));
        let mut hollow = good.clone();
        hollow[a + 44..a + 48].copy_from_slice(&0u32.to_le_bytes());
        assert!(
            opened(rehashed(hollow))
                .err()
                .unwrap()
                .contains("a build of no bytes")
        );
        // Lengths that leave payload over.
        let mut short = good.clone();
        let packed = u32::from_le_bytes(short[b + 48..b + 52].try_into().unwrap());
        short[b + 48..b + 52].copy_from_slice(&(packed - 1).to_le_bytes());
        assert!(
            opened(rehashed(short))
                .err()
                .unwrap()
                .contains("do not fill its payload")
        );
    }

    #[test]
    fn a_block_changed_after_the_pack_was_opened_refuses_its_entry_alone() {
        use std::sync::Arc;
        /// Bytes a test changes behind an opened pack's back.
        struct Shared(Arc<Mutex<Vec<u8>>>, u64);
        impl Read for Shared {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let bytes = self.0.lock().unwrap();
                let from = (self.1 as usize).min(bytes.len());
                let n = buf.len().min(bytes.len() - from);
                buf[..n].copy_from_slice(&bytes[from..from + n]);
                self.1 += n as u64;
                Ok(n)
            }
        }
        impl Seek for Shared {
            fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
                let SeekFrom::Start(at) = to else {
                    return Err(std::io::ErrorKind::Unsupported.into());
                };
                self.1 = at;
                Ok(at)
            }
        }
        let bytes = packed(&[entry(1, 1), entry(2, 3)]);
        let shared = Arc::new(Mutex::new(bytes.clone()));
        let pack = Pack::read(
            Box::new(Shared(shared.clone(), 0)),
            bytes.len() as u64,
            PathBuf::from(FILE_NAME),
        )
        .unwrap();
        // The last byte is of the second entry's wide build.
        *shared.lock().unwrap().last_mut().unwrap() ^= 0xff;
        assert!(
            pack.entry(1)
                .unwrap_err()
                .contains("changed after the pack was opened")
        );
        assert!(
            pack.file(2, 2).is_none(),
            "refused, and the translation is used"
        );
        assert!(pack.file(2, 2).is_none(), "and stays refused");
        assert!(pack.file(1, 2).is_some(), "the entry before it is whole");
        // A file cut under the pack reads short.
        shared.lock().unwrap().truncate(HEADER + 2 * RECORD + 10);
        assert!(
            pack.entry(0)
                .unwrap_err()
                .contains("cannot be read from the pack")
        );
    }

    #[test]
    fn a_pack_entry_becomes_a_file_with_its_wide_build_and_is_made_once() {
        let it = entry(0x0123_4567_89ab_cdef, 1);
        let pack = opened(packed(&[it.clone(), entry(5, 7)])).unwrap();
        assert!(
            pack.file(0x0123_4567_89ab_cdef, 0).is_none(),
            "another stage of the hash"
        );
        assert!(pack.file(4, 2).is_none(), "a program it does not hold");
        assert!(
            pack.files.iter().all(|f| f.get().is_none()),
            "nothing is unpacked before it is asked for"
        );
        let file = pack.file(0x0123_4567_89ab_cdef, 2).unwrap();
        assert_eq!(file.bytes, it.dxil_1m);
        assert!(!file.digest_set);
        assert_eq!(
            file.path,
            Path::new(FILE_NAME).join("0123456789abcdef.compute.dxil")
        );
        let wide = file.wide.as_deref().unwrap();
        assert_eq!(wide.bytes, it.dxil_2m);
        assert_eq!(
            wide.path,
            Path::new(FILE_NAME)
                .join("heap-2097152")
                .join("0123456789abcdef.compute.dxil")
        );
        assert!(
            file.od.is_none() && file.interface.is_none() && file.views.is_empty() && !file.heap
        );
        assert!(
            file.fused.get().is_none(),
            "the fused bytes are made on demand, as for a file of the folder"
        );
        assert!(
            std::ptr::eq(file, pack.file(0x0123_4567_89ab_cdef, 2).unwrap()),
            "kept"
        );
        assert!(
            pack.files[0].get().is_none(),
            "the other entry, first in the table, is still packed"
        );
        // The layer picks the build for its view heap as for a file of the folder.
        let picked = super::super::pick_heap_variant("0123456789abcdef", "compute", file).unwrap();
        let wide_heap = vx_shader::emit::view_heap_limit() == (1 << 21) - 1;
        assert_eq!(
            picked.bytes,
            if wide_heap { it.dxil_2m } else { it.dxil_1m }
        );
    }

    #[test]
    fn a_container_without_a_digest_gets_one_as_a_file_of_the_folder_does() {
        let mut it = entry(3, 1);
        it.dxil_1m[4..20].fill(0);
        let file = file_of(&it, Path::new(FILE_NAME)).unwrap();
        assert!(file.digest_set);
        assert_eq!(
            file.bytes[4..20],
            vx_shader::emit::container_digest(&file.bytes)
        );
    }

    #[test]
    fn the_folders_file_wins_over_the_packs_and_the_pack_is_not_asked() {
        let pack = opened(packed(&[entry(1, 1)])).unwrap();
        let loose = file_of(&entry(1, 0x40), Path::new("shader-replace")).unwrap();
        let folder: HashMap<(u64, &str), File> = HashMap::from([((1, "compute"), loose)]);
        let asked = std::cell::Cell::new(0);
        let from_pack = |hash: u64| {
            asked.set(asked.get() + 1);
            pack.file(hash, 2)
        };
        let picked = pick(folder.get(&(1, "compute")), || from_pack(1)).unwrap();
        assert!(std::ptr::eq(picked, &folder[&(1, "compute")]));
        assert_eq!(picked.bytes, plain(0x40));
        assert_eq!(asked.get(), 0);
        assert!(
            pack.files[0].get().is_none(),
            "the pack's entry was not unpacked"
        );
        // Without a file of the folder the pack's is taken.
        let folder: HashMap<(u64, &str), File> = HashMap::new();
        let picked = pick(folder.get(&(1, "compute")), || from_pack(1)).unwrap();
        assert_eq!((picked.bytes.clone(), asked.get()), (plain(1), 1));
        assert!(pick(folder.get(&(2, "compute")), || from_pack(2)).is_none());
    }

    #[test]
    fn the_declarations_are_parsed_and_checked_as_the_folders_sidecars() {
        use vx_shader::emit::{
            PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE, ROOT_CBV_SPACE,
        };
        let cbv = u32::from(PROMOTED_CBV_BASE);
        let srv = u32::from(PROMOTED_SRV_BASE);
        let bound = |resources: &[(u32, u32, u32, u32, u32)], tag: u8| {
            container(&[
                (b"PSV0", psv(resources)),
                (b"DXIL", program(COMPUTE, tag, 64)),
            ])
        };
        // A root CBV, a root SRV with its shift dword, a typed table SRV and a table UAV.
        let resources = [
            (2, ROOT_CBV_SPACE, cbv, cbv, 13),
            (4, ROOT_CBV_SPACE, srv, srv, 11),
            (3, PROMOTED_TABLE_SRV_SPACE, 0, 0, 2),
            (6, PROMOTED_TABLE_SRV_SPACE, 0, 0, 10),
        ];
        let mut it = entry(0x0f, 1);
        it.dxil_1m = bound(&resources, 1);
        it.dxil_2m = bound(&resources, 2);
        it.cbvs = format!("# promoted\n{cbv} 1 4\n");
        it.srvs = format!("shift 7\n{srv} 1 5 64\n");
        it.tsrvs = "0 2 6 tex2d\n".to_owned();
        it.tuavs = "0 2 9 buf\n".to_owned();
        let pack = opened(packed(&[it.clone()])).unwrap();
        let file = pack.file(0x0f, 2).expect("declared bindings");
        assert_eq!(file.cbvs, vec![(PROMOTED_CBV_BASE, 1, 4)]);
        assert_eq!(
            (file.srv_shift_dword, &file.srvs),
            (Some(7), &vec![(PROMOTED_SRV_BASE, 1, 5, 64)])
        );
        assert_eq!((file.tsrvs.len(), file.tuavs.len()), (1, 1));
        assert!(file.uses_promoted_bindings());
        // The wide build has the same declarations.
        let wide = file.wide.as_deref().unwrap();
        assert_eq!(
            (&wide.cbvs, &wide.srvs, wide.srv_shift_dword),
            (&file.cbvs, &file.srvs, Some(7))
        );
        assert_eq!((&wide.tsrvs, &wide.tuavs), (&file.tsrvs, &file.tuavs));

        let refused = |change: &dyn Fn(&mut Entry)| {
            let mut changed = it.clone();
            change(&mut changed);
            file_of(&changed, Path::new(FILE_NAME))
                .err()
                .expect("refused")
        };
        // A binding with no declaration.
        assert!(refused(&|e| e.cbvs.clear()).contains("missing or incompatible binding sidecar"));
        assert!(refused(&|e| e.tuavs.clear()).contains("missing or incompatible binding sidecar"));
        // A text the sidecar reader refuses.
        assert!(refused(&|e| e.cbvs = "128 one 4\n".to_owned()).starts_with(".cbvs: line 1"));
        assert!(refused(&|e| e.srvs = format!("{srv} 1 5 64\n")).starts_with(".srvs:"));
        // The shift dwords of the two SRV texts must agree (`validate_shifts`).
        let why = refused(&|e| e.tsrvs = "shift 9\n0 2 6 tex2d\n".to_owned());
        assert!(why.contains("disagree on shift dword (7 vs 9)"), "{why}");
        // A wide build that binds what the declarations do not cover.
        let more = [
            resources.as_slice(),
            &[(2, ROOT_CBV_SPACE, cbv + 1, cbv + 1, 13)],
        ]
        .concat();
        let why = refused(&|e| e.dxil_2m = bound(&more, 2));
        assert!(
            why.starts_with("wide build: missing or incompatible binding sidecar"),
            "{why}"
        );
        // Table UAVs are for compute and pixel programs.
        let vertex = |resources: &[(u32, u32, u32, u32, u32)]| {
            container(&[(b"PSV0", psv(resources)), (b"DXIL", program(VERTEX, 1, 64))])
        };
        let mut uav = entry(0x10, 1);
        uav.stage = 0;
        uav.dxil_1m = vertex(&[]);
        uav.dxil_2m = vertex(&[]);
        assert!(file_of(&uav, Path::new(FILE_NAME)).is_ok());
        uav.tuavs = "0 2 9 buf\n".to_owned();
        assert!(
            file_of(&uav, Path::new(FILE_NAME))
                .err()
                .unwrap()
                .contains("table UAVs are for compute and pixel")
        );
        // A text of comments only declares nothing and is packed as none.
        assert_eq!(effective("# nothing\n\n  # promoted\n"), "");
        assert_eq!(effective("# one\n128 1 4\n"), "# one\n128 1 4\n");
    }

    #[test]
    fn an_entry_that_is_not_a_usable_container_is_refused() {
        let refused = |change: &dyn Fn(&mut Entry)| {
            let mut changed = entry(1, 1);
            change(&mut changed);
            file_of(&changed, Path::new(FILE_NAME))
                .err()
                .expect("refused")
        };
        assert!(refused(&|e| e.dxil_1m = b"not a container".to_vec()).contains("does not parse"));
        assert!(refused(&|e| e.dxil_2m.truncate(40)).starts_with("wide build:"));
        // A program of another stage than the entry's.
        let why = refused(&|e| e.stage = 1);
        assert!(why.contains("a Compute program, named pixel"), "{why}");
        // No PSV0: its bindings cannot be checked.
        let why = refused(&|e| e.dxil_1m = container(&[(b"DXIL", program(COMPUTE, 1, 64))]));
        assert!(why.contains("no PSV0 part"), "{why}");
        // A root signature of its own.
        let own = container(&[
            (b"PSV0", psv(&[])),
            (b"RTS0", vec![0; 8]),
            (b"DXIL", program(COMPUTE, 1, 64)),
        ]);
        assert!(refused(&|e| e.dxil_1m = own.clone()).contains("RTS0"));
        // Bytes after the container.
        assert!(refused(&|e| e.dxil_1m.push(0)).contains("its container"));
    }

    #[test]
    fn a_packed_compute_program_has_its_precise_marks_stripped_for_radeon() {
        let marked = super::super::dxil_fused::synthetic_precise_container_for_test();
        let parsed = Container::parse(&marked).unwrap();
        let mut parts: Vec<(&[u8; 4], Vec<u8>)> = vec![(b"PSV0", psv(&[]))];
        parts.extend(parsed.parts.iter().map(|p| (&p.fourcc.0, p.data.to_vec())));
        let mut it = entry(0x77, 1);
        it.dxil_1m = container(&parts);
        let pack = opened(packed(&[it.clone()])).unwrap();
        let file = pack.file(0x77, 2).unwrap();
        let (fused, marks) = file.fused_bytes();
        assert_eq!(marks, 3);
        assert!(fused.len() < it.dxil_1m.len());
        assert!(
            std::ptr::eq(fused.as_ptr(), file.fused_bytes().0.as_ptr()),
            "made once"
        );
    }

    #[test]
    fn the_switch_turns_the_pack_off_names_it_or_leaves_the_usual_places() {
        let of = |value: &str| choice(Some(OsStr::new(value)));
        assert_eq!(choice(None), Choice::Auto);
        for auto in ["", "  ", "1", "auto", "AUTO", " on ", "true", "Yes"] {
            assert_eq!(of(auto), Choice::Auto, "{auto:?}");
        }
        for off in ["0", "off", "OFF", "false", " no ", "No"] {
            assert_eq!(of(off), Choice::Off, "{off:?}");
        }
        assert_eq!(
            of(r" D:\cache\mine.bin "),
            Choice::Named(PathBuf::from(r"D:\cache\mine.bin"))
        );
        assert_eq!(
            of("offline.bin"),
            Choice::Named(PathBuf::from("offline.bin"))
        );

        let (cache, pipelines, folder) = (
            Path::new("cache"),
            Path::new("elsewhere").join("pipelines"),
            Path::new("bin").join("shader-replace"),
        );
        assert_eq!(
            candidates(Some(cache), Some(&pipelines), Some(&folder)),
            vec![
                cache.join(FILE_NAME),
                Path::new("elsewhere").join(FILE_NAME),
                folder.join(FILE_NAME)
            ]
        );
        // The pipelines' folder in the cache folder: one place, looked at once.
        assert_eq!(
            candidates(Some(cache), Some(&cache.join("pipelines")), None),
            vec![cache.join(FILE_NAME)]
        );
        assert_eq!(
            candidates(None, None, Some(&folder)),
            vec![folder.join(FILE_NAME)]
        );
        assert!(
            is_pack_name(OsStr::new("shader-pack.bin"))
                && is_pack_name(OsStr::new("Shader-Pack.bin.tmp"))
        );
        assert!(!is_pack_name(OsStr::new("0123456789abcdef.compute.dxil")));
    }

    #[test]
    fn a_pack_in_the_replacements_folder_is_not_taken_for_a_replacement() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "vx-shader-pack-folder-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let before = super::super::folder_identity(&dir);
        write(
            &dir.join(FILE_NAME),
            &ABI,
            vec![entry(1, 1).pack().unwrap()],
        )
        .unwrap();
        std::fs::write(dir.join(format!("{FILE_NAME}.tmp")), b"half a pack").unwrap();
        let files = super::super::read(&dir, false).expect("a readable folder");
        let after = super::super::folder_identity(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(files.is_empty(), "neither is loaded as a replacement");
        assert_eq!(
            before, after,
            "the pack's content has its own part in the identity"
        );
    }

    #[test]
    fn reuse_checks_file_abi_and_individual_blocks_and_relocates_survivors() {
        let path = std::env::temp_dir().join(format!("vx-pack-reuse-{}.bin", std::process::id()));
        let mut a = entry(1, 1);
        a.stage = 1;
        let b = entry(1, 2);
        let mut bytes = packed(&[a, b.clone()]);
        std::fs::write(&path, &bytes).unwrap();
        assert!(read_reusable(&path, &[0; 32]).is_empty());
        let hits = read_reusable(&path, &ABI);
        assert_eq!(hits.len(), 2);
        assert_eq!(encode(&ABI, hits.into_values().collect()).unwrap(), bytes);

        // A bad file hash rejects even the intact second block. With the file
        // hash repaired the first block still fails its own digest.
        bytes[HEADER + 2 * RECORD] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(read_reusable(&path, &ABI).is_empty());
        std::fs::write(&path, rehashed(bytes)).unwrap();
        let mut hits = read_reusable(&path, &ABI);
        assert_eq!(hits.len(), 1);
        let kept = hits.remove(&(b.hash, b.stage)).unwrap();
        write(&path, &ABI, vec![kept]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), packed(&[b]));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_pack_is_written_whole_under_its_name_and_reads_back() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "vx-shader-pack-write-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        let first = [entry(1, 1), entry(2, 3)];
        let bytes = write(
            &path,
            &ABI,
            first.iter().map(|e| e.pack().unwrap()).collect(),
        )
        .unwrap();
        assert_eq!(bytes, std::fs::metadata(&path).unwrap().len());
        assert!(
            !dir.join(format!("{FILE_NAME}.tmp")).exists(),
            "the temporary file was renamed"
        );
        let pack = Pack::open(&path).unwrap();
        assert_eq!((pack.abi, pack.records.len(), pack.whole), (ABI, 2, bytes));
        assert_eq!(pack.entry(1).unwrap(), first[1]);
        // Written again over the first, with the first still open.
        write(&path, &[9; 32], vec![entry(4, 4).pack().unwrap()]).unwrap();
        let again = Pack::open(&path).unwrap();
        assert_eq!((again.abi, again.records.len()), ([9; 32], 1));
        // A file that is not there, and one that is not a pack.
        assert!(
            Pack::open(&dir.join("none.bin"))
                .err()
                .unwrap()
                .contains("cannot be opened")
        );
        std::fs::write(dir.join("other.bin"), b"VICPACK1DATA0001 of another kind of pack, long enough to be read as a header and then some more bytes to pass a header's length...").unwrap();
        assert!(Pack::open(&dir.join("other.bin")).is_err());
        drop((pack, again));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_identity_follows_the_pack_in_use_and_the_manifest_takes_it_in() {
        let a = opened(packed(&[entry(1, 1)])).unwrap();
        let b = opened(packed(&[entry(1, 2)])).unwrap();
        let more = opened(packed(&[entry(1, 1), entry(2, 1)])).unwrap();
        assert_ne!(a.hash, b.hash, "another build of one program");
        assert_ne!(a.hash, more.hash, "a program added");
        let none = identity_of(None);
        let of = |pack: &Pack| identity_of(Some((&pack.hash, &pack.abi)));
        let ids = [
            none,
            of(&a),
            of(&b),
            of(&more),
            identity_of(Some((&a.hash, &[8; 32]))),
        ];
        for (i, x) in ids.iter().enumerate() {
            for y in &ids[i + 1..] {
                assert_ne!(x, y);
            }
        }
        assert_eq!(
            of(&a),
            of(&opened(packed(&[entry(1, 1)])).unwrap()),
            "the same pack, the same identity"
        );
        // With no pack opened in this process the pack's part is "none"...
        assert_eq!(identity(), none);
        // ...and the replacements' identity, which the warm manifest hashes, follows the part.
        let with = super::super::identity_with;
        assert_eq!(super::super::identity(), with(&none));
        assert_ne!(with(&none), with(&of(&a)), "a pack added or taken away");
        assert_ne!(with(&of(&a)), with(&of(&b)), "a pack compiled again");
    }

    #[test]
    fn the_translator_identity_is_stable_and_is_not_the_view_heaps() {
        // The same in one process whatever the view heap's limit is: a pack holds both builds.
        assert_eq!(translator_abi(), translator_abi());
        assert_ne!(translator_abi(), [0; 32]);
        assert_ne!(*sources(), [0; 32]);
    }

    #[test]
    fn native_hashes_and_zero_gs_vertex_programs_are_left_to_the_translation() {
        assert!(!left_to_translation("compute", false, false));
        assert!(left_to_translation("compute", true, false));
        assert!(left_to_translation("vertex", false, true));
        for stage in ["pixel", "compute", "mesh"] {
            assert!(!left_to_translation(stage, false, true), "{stage}");
        }
        assert!(!left_to_translation("vertex", false, false));
        assert_eq!(
            (
                stage_id("vertex"),
                stage_id("pixel"),
                stage_id("compute"),
                stage_id("mesh")
            ),
            (Some(0), Some(1), Some(2), Some(3))
        );
        assert_eq!(
            (stage_id("geometry"), stage_of(3), stage_of(4)),
            (None, Some("mesh"), None)
        );
    }

    /// The interface of a compute translation that binds nothing but its user data.
    fn translation(dxil: Vec<u8>) -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil,
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            direct_constants: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            promoted_table_srvs: Vec::new(),
            promoted_bundle: 0,
            promoted_samplers: Vec::new(),
            promoted_table_uavs: Vec::new(),
            raw_uav_shift_base: 0,
            packed_shifts: false,
        }
    }

    #[test]
    fn the_compilers_check_passes_what_the_layer_takes_and_refuses_what_it_would() {
        let lists = translation(plain(0));
        let it = entry(0xabc, 1);
        assert_eq!(check(&it, &lists, None), Ok(()));

        // A raw SRV at a root parameter the translation does not declare.
        let bound = |tag: u8| {
            container(&[
                (
                    b"PSV0",
                    psv(&[(4, vx_shader::emit::ROOT_CBV_SPACE, 3, 3, 11)]),
                ),
                (b"DXIL", program(COMPUTE, tag, 64)),
            ])
        };
        let mut undeclared = it.clone();
        undeclared.dxil_1m = bound(1);
        undeclared.dxil_2m = bound(2);
        let why = check(&undeclared, &lists, None).unwrap_err();
        assert!(
            why.starts_with("portable build: the layer refuses it"),
            "{why}"
        );
        // Declared by the translation, it passes; in the wide build alone, the wide build is refused.
        let mut declares = lists.clone();
        declares.root_srvs.push(3);
        assert_eq!(check(&undeclared, &declares, None), Ok(()));
        let mut wide_only = it.clone();
        wide_only.dxil_2m = bound(2);
        assert!(
            check(&wide_only, &lists, None)
                .unwrap_err()
                .starts_with("wide build: the layer refuses it")
        );

        // The entry's stage is the translation's.
        let mut vertex = lists.clone();
        vertex.stage = HwStage::Vs;
        assert!(
            check(&it, &vertex, Some(64))
                .unwrap_err()
                .contains("a compute entry for a translation of stage")
        );
        // An entry `file_of` refuses never reaches the layer's check.
        let mut broken = it.clone();
        broken.dxil_1m.truncate(30);
        assert!(
            check(&broken, &lists, None)
                .unwrap_err()
                .contains("does not parse")
        );
    }

    #[test]
    fn a_graphics_build_may_not_take_more_root_dwords_than_the_program_without_the_pack() {
        let vertex = |tag: u8, resources: &[(u32, u32, u32, u32, u32)]| {
            container(&[
                (b"PSV0", psv(resources)),
                (b"DXIL", program(VERTEX, tag, 64)),
            ])
        };
        let mut lists = translation(vertex(0, &[]));
        lists.stage = HwStage::Vs;
        let mut it = entry(0xdef, 1);
        it.stage = 0;
        it.dxil_1m = vertex(1, &[]);
        it.dxil_2m = vertex(2, &[]);
        let dwords = lists.root_dwords();
        assert_eq!(check(&it, &lists, Some(dwords)), Ok(()));
        assert!(check(&it, &lists, None).unwrap_err().contains("not given"));
        // A promoted root CBV more than the plain translation has: two dwords too many.
        let cbv = u32::from(vx_shader::emit::PROMOTED_CBV_BASE);
        let resources = [(2, vx_shader::emit::ROOT_CBV_SPACE, cbv, cbv, 13)];
        it.dxil_1m = vertex(1, &resources);
        it.dxil_2m = vertex(2, &resources);
        it.cbvs = format!("{cbv} 1 4\n");
        if vx_shader::emit::promote_bindings_enabled() {
            let why = check(&it, &lists, Some(dwords)).unwrap_err();
            assert!(
                why.contains("its root parameters take") && why.contains("without the pack"),
                "{why}"
            );
            assert_eq!(check(&it, &lists, Some(dwords + 2)), Ok(()));
        }
    }

    #[test]
    fn a_build_must_link_where_the_translation_does() {
        // (name, index, system value, component type, register, mask, usage)
        let position = ("SV_Position", 0, 1, 3, 0, 0xf, 0);
        let uv = ("TEXCOORD", 0, 0, 3, 1, 0x3, 0xc);
        let with = |isg: &[(&str, u32, u32, u32, u32, u8, u8)],
                    osg: &[(&str, u32, u32, u32, u32, u8, u8)]| {
            container(&[
                (b"ISG1", signature(isg)),
                (b"OSG1", signature(osg)),
                (b"PSV0", psv(&[])),
                (b"DXIL", program(VERTEX, 1, 64)),
            ])
        };
        let input = ("POSITION", 0, 0, 3, 0, 0x7, 0x7);
        let translation = with(&[input], &[position, uv]);
        assert_eq!(same_signatures(&translation, &translation), Ok(()));
        // The elements in another order, a name in another case: the same signature.
        let reordered = with(&[("position", 0, 0, 3, 0, 0x7, 0x7)], &[uv, position]);
        assert_eq!(same_signatures(&reordered, &translation), Ok(()));
        // Reading less of an input, writing more of an output: still links.
        let less = with(
            &[("POSITION", 0, 0, 3, 0, 0x7, 0x3)],
            &[position, ("TEXCOORD", 0, 0, 3, 1, 0x3, 0x0)],
        );
        assert_eq!(same_signatures(&less, &translation), Ok(()));
        let refused = |build: Vec<u8>| same_signatures(&build, &translation).unwrap_err();
        // An output missing, one too many, another register, type or mask.
        assert!(
            refused(with(&[input], &[position]))
                .contains("OSG1: 1 elements, the translation's has 2")
        );
        assert!(
            refused(with(
                &[input, ("NORMAL", 0, 0, 3, 1, 0x7, 0x7)],
                &[position, uv]
            ))
            .contains("ISG1: 2 elements")
        );
        assert!(
            refused(with(
                &[input],
                &[position, ("TEXCOORD", 0, 0, 3, 2, 0x3, 0xc)]
            ))
            .contains("TEXCOORD0 is not as")
        );
        assert!(
            refused(with(
                &[input],
                &[position, ("TEXCOORD", 0, 0, 1, 1, 0x3, 0xc)]
            ))
            .contains("TEXCOORD0 is not as")
        );
        assert!(
            refused(with(
                &[input],
                &[position, ("TEXCOORD", 0, 0, 3, 1, 0x7, 0x8)]
            ))
            .contains("TEXCOORD0 is not as")
        );
        assert!(
            refused(with(
                &[input],
                &[position, ("TEXCOORD", 1, 0, 3, 1, 0x3, 0xc)]
            ))
            .contains("TEXCOORD1 is not as")
        );
        // An output component the translation writes left unwritten; an input component read that it does not read.
        let unwritten = with(&[input], &[("SV_Position", 0, 1, 3, 0, 0xf, 0x8), uv]);
        assert!(refused(unwritten).contains("SV_POSITION0 reads or leaves unwritten"));
        let reads_more = same_signatures(&translation, &less).unwrap_err();
        assert!(
            reads_more.contains("POSITION0 reads or leaves unwritten"),
            "{reads_more}"
        );
        // A program with no signature parts (compute) against one with empty ones.
        let none = container(&[(b"PSV0", psv(&[])), (b"DXIL", program(COMPUTE, 1, 64))]);
        assert_eq!(same_signatures(&none, &with(&[], &[])), Ok(()));
        // A part cut short is an error, not a pass.
        let mut short = signature(&[position]);
        short.truncate(20);
        let cut = container(&[
            (b"ISG1", signature(&[input])),
            (b"OSG1", short),
            (b"PSV0", psv(&[])),
            (b"DXIL", program(VERTEX, 1, 64)),
        ]);
        assert!(
            same_signatures(&cut, &translation)
                .unwrap_err()
                .contains("cut short")
        );
    }

    /// A record of the pipelines file: shaders by (stage number, hash), and a state's subobjects.
    fn record(shaders: &[(u8, u64)], state: Option<&[(u32, Vec<u8>)]>) -> Vec<u8> {
        let mut body = vec![shaders.len() as u8];
        for &(stage, hash) in shaders {
            body.push(stage);
            body.extend_from_slice(&hash.to_le_bytes());
        }
        body.push(u8::from(state.is_some()));
        for (kind, data) in state.unwrap_or_default() {
            body.extend_from_slice(&kind.to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(data);
        }
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(&body);
        out
    }

    /// The key the layer gives a pipeline of these shaders and this state.
    fn key(shaders: &[(&str, u64)], state: Option<&[(u32, Vec<u8>)]>) -> String {
        let mut raw = Vec::new();
        for (kind, data) in state.unwrap_or_default() {
            raw.extend_from_slice(&kind.to_le_bytes());
            raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
            raw.extend_from_slice(data);
        }
        let described = state
            .map(|_| graphics_state(&raw).unwrap().describe())
            .unwrap_or_default();
        let mut hash = blake3::Hasher::new();
        for &(stage, h) in shaders {
            hash.update(stage.as_bytes());
            hash.update(format!("{h:016x}").as_bytes());
        }
        hash.update(described.as_bytes());
        hash.finalize().to_hex()[..32].to_owned()
    }

    #[test]
    fn the_catalogue_tells_drawn_programs_and_those_of_quad_mask_pipelines() {
        let words = |words: &[u32]| {
            words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        // Depth-tested triangles of one sample with depth format 20: takes a quad sample mask.
        let masked: Vec<(u32, Vec<u8>)> = vec![
            (11, words(&[1, 1, 2, 0])),
            (14, words(&[3])),
            (16, words(&[20])),
            (17, words(&[1, 0])),
        ];
        // The same without a depth test: a screen pass.
        let screen: Vec<(u32, Vec<u8>)> = vec![
            (11, words(&[0, 0, 2, 0])),
            (14, words(&[3])),
            (17, words(&[1, 0])),
        ];
        assert!(graphics_state(&[]).is_some_and(|g| !g.takes_quad_mask()));
        let mut bytes = PIPELINES_TAG.to_vec();
        bytes.extend(record(&[(0, 0xa1), (1, 0xb1)], Some(&masked)));
        bytes.extend(record(&[(0, 0xa1), (1, 0xb2)], Some(&screen)));
        bytes.extend(record(&[(0, 0xa2), (1, 0xb3)], Some(&screen)));
        bytes.extend(record(&[(5, 0xc1)], None));
        bytes.extend(record(&[(7, 0xd1), (1, 0xb2), (4, 0xe1)], Some(&screen)));
        let drawn: HashSet<String> = HashSet::from([
            key(&[("vertex", 0xa1), ("pixel", 0xb2)], Some(&screen)),
            "00000000000000000000000000000000".to_owned(),
        ]);
        // A quad variant was asked of the third pipeline, whatever its state says.
        let quads = HashSet::from([key(&[("vertex", 0xa2), ("pixel", 0xb3)], Some(&screen))]);
        // A record cut off by its writer ends the reading.
        let mut cut = bytes.clone();
        cut.extend_from_slice(&100u32.to_le_bytes());
        cut.extend_from_slice(&[1, 0]);
        for bytes in [&bytes, &cut] {
            let c = catalogue_of(bytes, &drawn, &quads);
            assert!(c.listed);
            assert_eq!((c.pipelines, c.drawn, c.drawn_found), (5, 2, 1));
            assert_eq!(
                c.of(0xa1, 0),
                Use {
                    pipelines: 2,
                    drawn: 1,
                    quad: false
                }
            );
            assert_eq!(
                c.of(0xb1, 1),
                Use {
                    pipelines: 1,
                    drawn: 0,
                    quad: true
                }
            );
            assert_eq!(
                c.of(0xb2, 1),
                Use {
                    pipelines: 2,
                    drawn: 1,
                    quad: false
                }
            );
            assert_eq!(
                c.of(0xb3, 1),
                Use {
                    pipelines: 1,
                    drawn: 0,
                    quad: true
                }
            );
            assert_eq!(
                c.of(0xa2, 0),
                Use {
                    pipelines: 1,
                    drawn: 0,
                    quad: false
                },
                "only the pixel program has the variant"
            );
            assert_eq!(
                c.of(0xc1, 2),
                Use {
                    pipelines: 1,
                    drawn: 1,
                    quad: false
                },
                "a compute pipeline counts as drawn"
            );
            assert_eq!(
                c.of(0xd1, 3),
                Use {
                    pipelines: 1,
                    drawn: 0,
                    quad: false
                }
            );
            assert_eq!(
                c.of(0xe1, 0),
                Use::default(),
                "a geometry program is no stage of a pack"
            );
            assert_eq!(c.of(0xff, 1), Use::default());
        }
        // Not the pipelines file: nothing is known.
        let other = catalogue_of(b"VICPSHD1 and then some", &drawn, &quads);
        assert!(!other.listed && other.pipelines == 0);
        // A folder without the file.
        let dir =
            std::env::temp_dir().join(format!("vx-shader-pack-catalogue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = catalogue(&dir).unwrap();
        std::fs::write(dir.join(PIPELINES_FILE), &bytes).unwrap();
        std::fs::write(
            dir.join("drawn-pipelines.txt"),
            drawn.iter().cloned().collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let read = catalogue(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!empty.listed);
        assert_eq!(
            (read.listed, read.pipelines, read.drawn_found),
            (true, 5, 1)
        );
        assert!(
            !read.of(0xb3, 1).quad,
            "no quad list in the folder: the state alone says"
        );
    }
}
