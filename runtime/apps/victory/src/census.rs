//! Which imports do titles need, and which do we cover?

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use vx_hle::{HleResolver, HostPolicy};
use vx_loader::Provenance;
use vx_pe::{ImageInfo, ImportSymbol};

#[derive(Default)]
struct DllStats {
    functions: BTreeSet<ImportSymbol>,
    hle: usize,
    host: usize,
    missing: usize,
    images: BTreeSet<PathBuf>,
}

pub fn run(paths: Vec<PathBuf>, strict: bool, list_missing: bool) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });

    let mut images = 0usize;
    let mut failed = Vec::new();
    let mut dlls: BTreeMap<String, DllStats> = BTreeMap::new();
    let mut missing: BTreeMap<(String, String), BTreeSet<PathBuf>> = BTreeMap::new();

    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if !entry.file_type().is_file() || !looks_like_pe(path) {
                continue;
            }
            let info = match std::fs::read(path)
                .map_err(anyhow::Error::from)
                .and_then(|d| ImageInfo::parse(&d).map_err(anyhow::Error::from))
            {
                Ok(info) => info,
                Err(e) => {
                    failed.push((path.to_path_buf(), e.to_string()));
                    continue;
                }
            };
            images += 1;
            for module in info.imports.iter().chain(&info.delay_imports) {
                let key = module.dll.to_ascii_lowercase();
                let stats = dlls.entry(key.clone()).or_default();
                stats.images.insert(path.to_path_buf());
                for e in &module.entries {
                    let class = resolver.classify(&module.dll, &e.symbol);
                    if class.is_none() {
                        missing
                            .entry((key.clone(), e.symbol.to_string()))
                            .or_default()
                            .insert(path.to_path_buf());
                    }
                    // Count each dll!function once across all images.
                    if stats.functions.insert(e.symbol.clone()) {
                        match class {
                            Some(Provenance::Hle) => stats.hle += 1,
                            Some(Provenance::Host) => stats.host += 1,
                            Some(Provenance::Title) => unreachable!("census maps no title DLLs"),
                            None => stats.missing += 1,
                        }
                    }
                }
            }
        }
    }

    println!("{images} images scanned, {} unreadable", failed.len());
    for (p, e) in &failed {
        println!("  skipped {}: {e}", p.display());
    }
    println!(
        "\n{:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
        "dll", "funcs", "hle", "host", "missing", "images"
    );
    let (mut f, mut h, mut o, mut m) = (0, 0, 0, 0);
    for (dll, s) in &dlls {
        println!(
            "{dll:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
            s.functions.len(),
            s.hle,
            s.host,
            s.missing,
            s.images.len()
        );
        f += s.functions.len();
        h += s.hle;
        o += s.host;
        m += s.missing;
    }
    println!("{:<56} {f:>6} {h:>6} {o:>6} {m:>8}", "TOTAL");

    if list_missing {
        let mut rows: Vec<_> = missing.into_iter().collect();
        rows.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        println!("\nmissing (by number of images using it)");
        for ((dll, sym), users) in rows {
            println!("  {:>4}  {dll}!{sym}", users.len());
        }
    }
    Ok(())
}

/// Cheap pre-filter: an `MZ` header, regardless of extension (console
/// packages do not always use .exe/.dll).
fn looks_like_pe(path: &Path) -> bool {
    let mut magic = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && &magic == b"MZ"
}

#[cfg(test)]
mod census_tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("victory-census-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A PE32+ image whose one `.idata` section imports three kernel32.dll
    /// symbols: one HLE, one host and one that does not exist.
    fn pe_with_imports() -> Vec<u8> {
        let mut buf = vec![0u8; 0x400];
        buf[..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        buf[0x40..0x44].copy_from_slice(b"PE\0\0");
        // COFF file header.
        buf[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        buf[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        buf[0x54..0x56].copy_from_slice(&240u16.to_le_bytes());
        buf[0x56..0x58].copy_from_slice(&0x0022u16.to_le_bytes());
        // Optional header (PE32+).
        let opt = 0x58;
        buf[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        buf[opt + 0x18..opt + 0x20].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        buf[opt + 0x20..opt + 0x24].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[opt + 0x24..opt + 0x28].copy_from_slice(&0x200u32.to_le_bytes());
        buf[opt + 0x38..opt + 0x3C].copy_from_slice(&0x2000u32.to_le_bytes());
        buf[opt + 0x3C..opt + 0x40].copy_from_slice(&0x200u32.to_le_bytes());
        buf[opt + 0x44..opt + 0x46].copy_from_slice(&3u16.to_le_bytes());
        buf[opt + 0x6C..opt + 0x70].copy_from_slice(&16u32.to_le_bytes());
        // Data directory 1: the import table at rva 0x1000, two descriptors.
        let import = opt + 0x70 + 8;
        buf[import..import + 4].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[import + 4..import + 8].copy_from_slice(&40u32.to_le_bytes());
        // One section header at 0x58 + 240: .idata at rva 0x1000, file 0x200.
        let sec = 0x148;
        buf[sec..sec + 6].copy_from_slice(b".idata");
        buf[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes());
        buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
        buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        buf[sec + 36..sec + 40].copy_from_slice(&0xC000_0040u32.to_le_bytes());

        let at = |rva: usize| 0x200 + (rva - 0x1000);
        // Descriptor: OriginalFirstThunk, stamp, chain, Name, FirstThunk.
        let desc = at(0x1000);
        buf[desc..desc + 4].copy_from_slice(&0x1030u32.to_le_bytes());
        buf[desc + 12..desc + 16].copy_from_slice(&0x1060u32.to_le_bytes());
        buf[desc + 16..desc + 20].copy_from_slice(&0x1080u32.to_le_bytes());
        // The thunk arrays (INT and IAT): three hint/name rvas and a null.
        for thunks in [0x1030usize, 0x1080] {
            let p = at(thunks);
            for (i, rva) in [0x10A0u32, 0x10B0, 0x10C0, 0].into_iter().enumerate() {
                buf[p + i * 8..p + i * 8 + 4].copy_from_slice(&rva.to_le_bytes());
            }
        }
        buf[at(0x1060)..at(0x1060) + 13].copy_from_slice(b"kernel32.dll\0");
        for (rva, name) in [
            (0x10A0usize, "VirtualFree"),
            (0x10B0, "GetTickCount64"),
            (0x10C0, "NoSuchSymbolXYZ"),
        ] {
            let p = at(rva);
            buf[p..p + 2].copy_from_slice(&0u16.to_le_bytes());
            buf[p + 2..p + 2 + name.len()].copy_from_slice(name.as_bytes());
        }
        buf
    }

    #[test]
    fn looks_like_pe_accepts_only_a_leading_mz() {
        let dir = scratch("mz");
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert!(looks_like_pe(&write("mz.exe", b"MZ")));
        assert!(looks_like_pe(&write("mz-data.bin", b"MZ\x90\x00\x03")));
        assert!(!looks_like_pe(&write("zm.exe", b"ZM")));
        assert!(!looks_like_pe(&write("one.exe", b"M")));
        assert!(!looks_like_pe(&write("empty.exe", b"")));
        assert!(!looks_like_pe(&write("text.txt", b"hello")));
        // A directory and a missing file read as no image.
        assert!(!looks_like_pe(&dir));
        assert!(!looks_like_pe(&dir.join("absent.exe")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_refuses_a_missing_root_and_scans_an_empty_one() {
        let dir = scratch("roots");
        let err = format!(
            "{:#}",
            run(vec![dir.join("absent")], false, false).expect_err("missing root")
        );
        assert!(err.contains("opening scan root"), "{err}");
        run(vec![dir.clone()], false, false).expect("an empty root scans to nothing");
        run(vec![dir.clone()], true, true)
            .expect("strict and listing change nothing about success");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_scans_a_tree_of_pe_and_non_pe_files_under_both_policies() {
        let dir = scratch("scan");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(dir.join("text.txt"), b"not an image").unwrap();
        std::fs::write(dir.join("broken.dll"), b"MZ but not a PE").unwrap();
        let image = dir.join("nested").join("noext");
        std::fs::write(&image, pe_with_imports()).unwrap();

        // The synthetic image carries the three kernel32.dll symbols the scan classifies.
        let info =
            ImageInfo::parse(&std::fs::read(&image).unwrap()).expect("the synthetic PE parses");
        assert_eq!(info.imports.len(), 1);
        assert_eq!(info.imports[0].dll, "kernel32.dll");
        let symbols: Vec<String> = info.imports[0]
            .entries
            .iter()
            .map(|e| e.symbol.to_string())
            .collect();
        assert_eq!(
            symbols,
            ["VirtualFree", "GetTickCount64", "NoSuchSymbolXYZ"]
        );
        let symbol = |name: &str| ImportSymbol::Name {
            hint: 0,
            name: name.to_string(),
        };
        let default = HleResolver::new(HostPolicy::default());
        assert_eq!(
            default.classify("kernel32.dll", &symbol("VirtualFree")),
            Some(Provenance::Hle)
        );
        assert_eq!(
            default.classify("kernel32.dll", &symbol("GetTickCount64")),
            Some(Provenance::Host)
        );
        assert_eq!(
            default.classify("kernel32.dll", &symbol("NoSuchSymbolXYZ")),
            None
        );
        let strict = HleResolver::new(HostPolicy::none());
        assert_eq!(
            strict.classify("kernel32.dll", &symbol("VirtualFree")),
            Some(Provenance::Hle)
        );
        assert_eq!(
            strict.classify("kernel32.dll", &symbol("GetTickCount64")),
            None
        );

        // Both policies walk the tree: the broken MZ file is skipped as unreadable, the image scanned.
        run(vec![dir.clone()], false, true).expect("default policy");
        run(vec![dir.clone()], true, true).expect("strict policy");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
