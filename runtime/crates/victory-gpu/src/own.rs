//! The layer's own passes (HLSL of ours: the indirect-argument clamp, the
//! card compare, the depth-plane draw, the ambient and light-probe passes,
//! the scatter and upload checks, the keep-awake count, the passes around
//! Ray Regeneration) compiled once and
//! kept in the cache folder (`own/`), so that a run does not run the system's
//! shader compiler (FXC, `D3DCompile`) for them: until now each was compiled
//! at its first use in every run, some on the submission thread.
//!
//! An entry is keyed by the source, the entry point and the target; it holds
//! the compiler's bytecode (`<key>.dxbc`) and, beside it, what it was compiled
//! from (`<key>.hlsl`: our own code, not the title's), so that `victory warm
//! --all` can compile again what a run compiled and recorded. [`known`] lists
//! the passes that can be listed ahead of any run; `warm --all` compiles them
//! all ([`prebuild`]) and `victory verify-store` counts them ([`coverage`]).
//! A pass compiled in a run with `VICTORY_PREBUILT_ONLY` is a miss
//! (`crate::prebuilt`), still compiled (the layer needs it).
//!
//! The driver's compile of these programs into a pipeline is the driver's
//! cache's (they are a dozen small pipelines).
//! `VICTORY_OWN_STORE=0`: compiled in every run, as before.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::core::PCSTR;

static DIR: OnceLock<PathBuf> = OnceLock::new();
/// Taken from the store, and compiled, since the start.
static STORED: AtomicU64 = AtomicU64::new(0);
static COMPILED: AtomicU64 = AtomicU64::new(0);

/// Keeps compiled passes of our own in `dir` from now on.
pub fn use_folder(dir: PathBuf) {
    let _ = DIR.set(dir);
}

fn store_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_OWN_STORE").is_none_or(|v| v != "0"))
}

/// Passes taken from the store and compiled since the start.
pub fn counts() -> (u64, u64) {
    (STORED.load(Ordering::Relaxed), COMPILED.load(Ordering::Relaxed))
}

/// An entry's key: the form of entries, the target, the entry point and the
/// source.
pub fn key(source: &str, entry: &str, target: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in ["own fxc 1", target, entry, source] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().to_hex()[..32].to_owned()
}

/// What an entry was compiled from, as its `.hlsl` file has it: the entry
/// point and target on the first line, the source after it.
pub fn format_record(source: &str, entry: &str, target: &str) -> String {
    format!("{entry} {target}\n{source}")
}

/// The source, entry point and target of a `.hlsl` record.
pub fn parse_record(text: &str) -> Option<(&str, &str, &str)> {
    let (head, source) = text.split_once('\n')?;
    let (entry, target) = head.split_once(' ')?;
    (!entry.is_empty() && !target.is_empty()).then_some((source, entry, target))
}

/// Function `entry` of `source` compiled for `target`: from the store when
/// it is there, else compiled and kept.
pub(crate) fn compile(source: &str, entry: PCSTR, target: PCSTR) -> windows::core::Result<Vec<u8>> {
    // SAFETY: the callers' names are NUL-terminated literals.
    let (entry_s, target_s) = unsafe { (entry.to_string().unwrap_or_default(), target.to_string().unwrap_or_default()) };
    let key = key(source, &entry_s, &target_s);
    let dir = DIR.get().filter(|_| store_on());
    if let Some(dir) = dir
        && let Ok(code) = std::fs::read(dir.join(format!("{key}.dxbc")))
        && !code.is_empty()
    {
        STORED.fetch_add(1, Ordering::Relaxed);
        return Ok(code);
    }
    crate::prebuilt::miss(crate::prebuilt::Kind::Own, &key, || format!("a pass of ours ({entry_s}, {target_s}) compiled"));
    let code = fxc(source, entry, target)?;
    COMPILED.fetch_add(1, Ordering::Relaxed);
    if let Some(dir) = dir {
        keep(dir, &key, source, &entry_s, &target_s, &code);
    }
    Ok(code)
}

/// Writes an entry (record first: an entry with bytecode always has one).
fn keep(dir: &std::path::Path, key: &str, source: &str, entry: &str, target: &str, code: &[u8]) {
    let write = |name: String, bytes: &[u8]| -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{name}.tmp-{}", std::process::id()));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, dir.join(name))
    };
    let done = write(format!("{key}.hlsl"), format_record(source, entry, target).as_bytes())
        .and_then(|()| write(format!("{key}.dxbc"), code));
    if let Err(e) = done {
        tracing::warn!(error = %e, "a pass of ours was not kept");
    }
}

/// The system's compiler, as the passes always used it.
fn fxc(source: &str, entry: PCSTR, target: PCSTR) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            windows::core::s!("victory"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize())
            };
            tracing::warn!("a shader of ours: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes.
    let bytes = unsafe { std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()) };
    Ok(bytes.to_vec())
}

/// One pass of ours: source, entry point, target.
pub(crate) type Pass = (String, &'static str, &'static str);

/// The passes that can be listed ahead of a run, as their modules compile
/// them on this host.
fn known() -> Vec<Pass> {
    let mut all = Vec::new();
    all.extend(crate::ambient::own_passes());
    all.extend(crate::lightprobe::own_passes());
    all.extend(crate::host::own_passes());
    all.extend(crate::indirect::own_passes());
    all.extend(crate::raygen::own_passes());
    all
}

/// Every pass listed ([`known`]) and every one a run recorded, by key.
fn everything() -> std::collections::BTreeMap<String, Pass> {
    let mut all = std::collections::BTreeMap::new();
    for (source, entry, target) in known() {
        all.insert(key(&source, entry, target), (source, entry, target));
    }
    if let Some(dir) = DIR.get()
        && let Ok(files) = std::fs::read_dir(dir)
    {
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|e| e != "hlsl") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let Some((source, entry, target)) = parse_record(&text) else { continue };
            // Names that outlive the record: the few distinct ones there are.
            let leak = |s: &str| -> &'static str { Box::leak(s.to_owned().into_boxed_str()) };
            let k = key(source, entry, target);
            all.entry(k).or_insert_with(|| (source.to_owned(), leak(entry), leak(target)));
        }
    }
    all
}

/// Compiles into the store every pass of ours not there yet
/// (`victory warm --all`): how many there are, how many were compiled now,
/// and how many do not compile.
pub fn prebuild() -> (usize, usize, usize) {
    let Some(dir) = DIR.get() else { return (0, 0, 0) };
    let all = everything();
    let (mut now, mut failed) = (0, 0);
    for (key, (source, entry, target)) in &all {
        if dir.join(format!("{key}.dxbc")).is_file() {
            continue;
        }
        let (Ok(e), Ok(t)) = (std::ffi::CString::new(*entry), std::ffi::CString::new(*target)) else {
            failed += 1;
            continue;
        };
        match fxc(source, PCSTR(e.as_ptr().cast()), PCSTR(t.as_ptr().cast())) {
            Ok(code) => {
                keep(dir, key, source, entry, target, &code);
                now += 1;
            }
            Err(e) => {
                tracing::warn!(error = %e, entry, target, "a pass of ours does not compile");
                failed += 1;
            }
        }
    }
    (all.len(), now, failed)
}

/// Passes of ours known (listed or recorded) and how many are stored.
pub fn coverage() -> (usize, usize) {
    let Some(dir) = DIR.get() else { return (0, 0) };
    let all = everything();
    let stored = all.keys().filter(|k| dir.join(format!("{k}.dxbc")).is_file()).count();
    (all.len(), stored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_follow_every_part() {
        let a = key("src", "main", "cs_5_1");
        assert_eq!(a, key("src", "main", "cs_5_1"));
        assert_ne!(a, key("src2", "main", "cs_5_1"));
        assert_ne!(a, key("src", "other", "cs_5_1"));
        assert_ne!(a, key("src", "main", "ps_5_1"));
        // Parts do not run into each other.
        assert_ne!(key("ab", "c", "t"), key("a", "bc", "t"));
        assert_eq!(a.len(), 32);
    }

    #[test]
    fn records_read_back() {
        let source = "#define X\nvoid main() {}\n";
        let text = format_record(source, "main", "cs_5_1");
        assert_eq!(parse_record(&text), Some((source, "main", "cs_5_1")));
        assert_eq!(parse_record("no newline"), None);
        assert_eq!(parse_record(" cs_5_1\nsource"), None);
    }

    /// With a store, the second ask comes from it, and `prebuild` finds the
    /// recorded pass compiled.
    #[test]
    fn a_pass_is_compiled_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let _ = DIR.set(dir.path().to_path_buf());
        let Some(dir) = DIR.get() else { return };
        let source = "RWByteAddressBuffer b : register(u0);\n[numthreads(1, 1, 1)]\nvoid main() { b.Store(0, 7); }\n";
        let (stored, compiled) = counts();
        let first = compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1")).expect("compiles");
        let again = compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1")).expect("stored");
        assert_eq!(first, again);
        let (s, c) = counts();
        assert!(c > compiled && s > stored, "{s} {c}");
        let k = key(source, "main", "cs_5_1");
        assert!(dir.join(format!("{k}.dxbc")).is_file() && dir.join(format!("{k}.hlsl")).is_file());
    }
}
