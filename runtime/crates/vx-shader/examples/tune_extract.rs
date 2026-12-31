//! Extract private compute containers for gpu_diff without translating or running them.
//! Usage: `tune_extract <created-shaders.bin> <empty-or-new-output-dir> <hash>...`

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::ExitCode;

use vx_shader::{Container, FourCC, HwStage, native_programs};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "usage: tune_extract <created-shaders.bin> <empty-or-new-output-dir> <hash>...";
const MAX_RECORD: usize = 64 * 1024 * 1024;

fn parse_hash(arg: &OsStr) -> Result<String> {
    match arg.to_str() {
        Some(s) if s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Ok(s.to_ascii_lowercase())
        }
        _ => Err(format!("expected exactly 16 hexadecimal digits, got {arg:?}").into()),
    }
}

// Match gpu_diff's first translatable stage, even in a multi-program container.
fn is_compute(bytes: &[u8]) -> bool {
    let Ok(container) = Container::parse(bytes) else {
        return false;
    };
    let Some(part) = container.part(FourCC::DXIL) else {
        return false;
    };
    container.raw.len() == bytes.len()
        && native_programs(part.data).is_ok_and(|programs| {
            programs
                .iter()
                .find(|p| {
                    matches!(
                        p.stage,
                        HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
                    )
                })
                .is_some_and(|p| p.stage == HwStage::Cs)
        })
}

#[derive(Debug)]
struct Selected {
    offset: u64,
    len: usize,
    digest: blake3::Hash,
}

// Keep only offsets until the whole catalogue and selection have checked out.
fn scan(input: &mut (impl BufRead + Seek), mut wanted: BTreeSet<String>) -> Result<Vec<Selected>> {
    let mut tag = [0; 8];
    input
        .read_exact(&mut tag)
        .map_err(|e| format!("reading VICPSHD1 header: {e}"))?;
    if &tag != b"VICPSHD1" {
        return Err("expected a VICPSHD1 shader catalogue".into());
    }
    let mut found = Vec::new();
    let mut bytes = Vec::new();
    while !input.fill_buf()?.is_empty() {
        let mut size = [0; 4];
        input
            .read_exact(&mut size)
            .map_err(|e| format!("reading record length: {e}"))?;
        let len = u32::from_le_bytes(size) as usize;
        if !(1..=MAX_RECORD).contains(&len) {
            return Err(format!("invalid shader record length {len}").into());
        }
        bytes.clear();
        if input.by_ref().take(len as u64).read_to_end(&mut bytes)? != len {
            return Err(format!("truncated shader record (expected {len} bytes)").into());
        }
        let digest = blake3::hash(&bytes);
        let hex = digest.to_hex();
        let hash = &hex[..16];
        if wanted.contains(hash) && is_compute(&bytes) {
            wanted.remove(hash);
            found.push(Selected {
                offset: input.stream_position()? - len as u64,
                len,
                digest,
            });
        }
    }
    if !wanted.is_empty() {
        let missing = wanted.into_iter().collect::<Vec<_>>().join(", ");
        return Err(format!("missing or invalid compute programs: {missing}").into());
    }
    Ok(found)
}

fn extract(mut input: impl BufRead + Seek, out: &Path, wanted: BTreeSet<String>) -> Result<()> {
    let found = scan(&mut input, wanted)?;
    vx_core::ensure_outside_repo(out)?;
    fs::create_dir_all(out)?;
    if fs::read_dir(out)?.next().transpose()?.is_some() {
        return Err(format!("output directory must be empty: {}", out.display()).into());
    }
    let mut bytes = Vec::new();
    for record in found {
        input.seek(SeekFrom::Start(record.offset))?;
        bytes.resize(record.len, 0);
        input.read_exact(&mut bytes)?;
        if blake3::hash(&bytes) != record.digest {
            return Err("shader catalogue changed during extraction".into());
        }
        let path = out.join(format!("{}.bin", &record.digest.to_hex()[..16]));
        File::create_new(&path)?.write_all(&bytes)?;
        println!("{}", path.display());
    }
    Ok(())
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let input = args.next().ok_or(USAGE)?;
    let out = args.next().ok_or(USAGE)?;
    let wanted = args
        .map(|arg| parse_hash(&arg))
        .collect::<Result<BTreeSet<_>>>()?;
    if wanted.is_empty() {
        return Err(USAGE.into());
    }
    let file = File::open(&input).map_err(|e| format!("opening {input:?}: {e}"))?;
    extract(BufReader::new(file), Path::new(&out), wanted)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tune_extract: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[path = "../tests/page_boundaries/page_boundary_input.rs"]
mod page_boundary_input;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn catalogue(records: &[&[u8]]) -> Vec<u8> {
        let mut data = b"VICPSHD1".to_vec();
        for bytes in records {
            data.extend((bytes.len() as u32).to_le_bytes());
            data.extend_from_slice(bytes);
        }
        data
    }

    #[test]
    fn hashes_are_exactly_sixteen_hex_digits() {
        assert_eq!(
            parse_hash(OsStr::new("0ABCdef012345678")).unwrap(),
            "0abcdef012345678"
        );
        for bad in [
            "",
            "0123456789abcde",
            "0123456789abcdef0",
            "+123456789abcdef",
            "0123456789abcdef ",
            "g123456789abcdef",
            "../3456789abcdef",
        ] {
            assert!(parse_hash(OsStr::new(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rejects_invalid_framing_even_after_a_match() {
        let cs = page_boundary_input::boundary_container(&[0xbf81_0000], 1, 0, [1; 3]);
        let wanted = BTreeSet::from([blake3::hash(&cs).to_hex()[..16].to_owned()]);
        let mut bad = catalogue(&[&cs]);
        bad[0] = 0;
        assert!(scan(&mut Cursor::new(bad), wanted.clone()).is_err());
        for tail in [&[1, 0][..], &[0; 4], &[0xff; 4], &[2, 0, 0, 0, 1]] {
            let mut data = catalogue(&[&cs]);
            data.extend_from_slice(tail);
            assert!(scan(&mut Cursor::new(data), wanted.clone()).is_err());
        }
    }

    #[test]
    fn reports_all_missing_and_invalid_programs() {
        let wanted = BTreeSet::from(["0000000000000000".into(), "6437b3ac38465133".into()]);
        // The second hash is the BLAKE3 prefix of "abc", which is not a shader.
        let error = scan(&mut Cursor::new(catalogue(&[b"abc"])), wanted).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("0000000000000000") && message.contains("6437b3ac38465133"));
    }

    #[test]
    fn refuses_repo_output_before_creating_the_directory() {
        let cs = page_boundary_input::boundary_container(&[0xbf81_0000], 1, 0, [1; 3]);
        let wanted = BTreeSet::from([blake3::hash(&cs).to_hex()[..16].to_owned()]);
        let repo = std::env::temp_dir().join(format!("tune_extract-repo-{}", std::process::id()));
        fs::create_dir(&repo).unwrap();
        let marker = repo.join(vx_core::policy::ROOT_MARKER);
        fs::write(&marker, b"").unwrap();
        let out = repo.join("private");

        let error = extract(Cursor::new(catalogue(&[&cs])), &out, wanted).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<vx_core::PolicyError>(),
            Some(vx_core::PolicyError::InsideRepo { .. })
        ));
        assert!(!out.try_exists().unwrap());
        fs::remove_file(marker).unwrap();
        fs::remove_dir(repo).unwrap();
    }

    #[test]
    fn extracts_only_requested_containers_once_and_refuses_nonempty_output() {
        let cs = page_boundary_input::boundary_container(&[0xbf81_0000], 1, 0, [1; 3]);
        let hash = blake3::hash(&cs).to_hex()[..16].to_owned();
        let wanted = BTreeSet::from([hash.clone()]);
        let other = page_boundary_input::boundary_container(&[0xbf81_0000], 2, 0, [1; 3]);
        let data = catalogue(&[&other, &cs, &cs]);
        let out = std::env::temp_dir().join(format!("tune_extract-{}", std::process::id()));
        fs::create_dir(&out).unwrap();
        let path = out.join(format!("{hash}.bin"));
        let mut incomplete = wanted.clone();
        incomplete.insert("0000000000000000".into());
        assert!(extract(Cursor::new(&data), &out, incomplete).is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        extract(
            BufReader::with_capacity(3, Cursor::new(&data)),
            &out,
            wanted.clone(),
        )
        .unwrap();
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        assert_eq!(fs::read(&path).unwrap(), cs);
        fs::write(&path, b"keep").unwrap();
        assert!(extract(Cursor::new(&data), &out, wanted).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        fs::remove_file(path).unwrap();
        fs::remove_dir(out).unwrap();
    }
}
