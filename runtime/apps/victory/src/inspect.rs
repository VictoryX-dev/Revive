use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use vx_pe::implib::ImportLibrary;
use vx_pe::{ImageInfo, layout};

pub fn run(file: &Path, list_imports: bool, list_exports: bool) -> Result<()> {
    let data = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let info = ImageInfo::parse(&data).with_context(|| format!("parsing {}", file.display()))?;

    println!("file           {}", file.display());
    println!("blake3         {}", blake3::hash(&data).to_hex());
    if let Some(cv) = &info.codeview {
        println!("pdb            {}  (key {})", cv.pdb_path, cv.symbol_key());
    }
    println!(
        "kind           {}",
        if info.is_dll() { "dll" } else { "exe" }
    );
    println!(
        "subsystem      {} ({})",
        info.subsystem,
        info.subsystem_name()
    );
    println!(
        "image base     {:#x}  size {:#x}",
        info.image_base, info.size_of_image
    );
    println!("entry rva      {:#x}", info.entry_rva);
    println!(
        "stack          reserve {:#x} commit {:#x}",
        info.stack_reserve, info.stack_commit
    );
    println!(
        "dll flags      {:#06x}{}",
        info.dll_characteristics,
        dll_flags(info.dll_characteristics)
    );
    println!(
        "relocations    {}   exception table {}   load config {}",
        yes(info.has_relocations),
        yes(info.has_exception_table),
        yes(info.has_load_config)
    );
    if let Some(tls) = &info.tls {
        println!("tls            {} callback(s)", tls.callback_rvas.len());
    }

    println!("\nsections");
    for s in &info.sections {
        println!(
            "  {:<8} rva {:#010x} vsize {:#010x} raw {:#010x} flags {:#010x}",
            s.name.trim_end_matches('\0'),
            s.rva,
            s.virtual_size,
            s.file_size,
            s.characteristics
        );
    }

    println!(
        "\nimports        {} functions from {} DLLs",
        info.import_count(),
        info.imports.len()
    );
    for m in &info.imports {
        println!("  {:<48} {:>5}", m.dll, m.entries.len());
        if list_imports {
            for e in &m.entries {
                println!("      {}", e.symbol);
            }
        }
    }
    if !info.delay_imports.is_empty() {
        println!("\ndelay-load imports");
        for m in &info.delay_imports {
            println!("  {:<48} {:>5}", m.dll, m.entries.len());
            if list_imports {
                for e in &m.entries {
                    println!("      {}", e.symbol);
                }
            }
        }
    }

    println!("\nexports        {}", info.exports.len());
    if list_exports {
        for e in &info.exports {
            let name = e.name.as_deref().unwrap_or("(by ordinal)");
            match (&e.rva, &e.forward) {
                (_, Some(fwd)) => println!("  {:>5}  {name} -> {fwd}", e.ordinal),
                (Some(rva), _) => println!("  {:>5}  {name}  {rva:#x}", e.ordinal),
                _ => println!("  {:>5}  {name}", e.ordinal),
            }
        }
    }
    Ok(())
}

pub fn lib_exports(lib: &Path, list: bool) -> Result<()> {
    let data = std::fs::read(lib).with_context(|| format!("reading {}", lib.display()))?;
    let parsed =
        ImportLibrary::parse(&data).with_context(|| format!("parsing {}", lib.display()))?;
    let mut by_dll: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for i in &parsed.imports {
        by_dll
            .entry(i.dll.to_ascii_lowercase())
            .or_default()
            .push(i.export.to_string());
    }
    println!(
        "{} exports from {} DLLs ({} other members)",
        parsed.imports.len(),
        by_dll.len(),
        parsed.other_members
    );
    for (dll, names) in &by_dll {
        println!("{dll:<60} {:>5}", names.len());
        if list {
            for n in names {
                println!("    {n}");
            }
        }
    }
    Ok(())
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn dll_flags(v: u16) -> String {
    use layout::dll_flags::*;
    let names = [
        (HIGH_ENTROPY_VA, "high-entropy-va"),
        (DYNAMIC_BASE, "dynamic-base"),
        (FORCE_INTEGRITY, "force-integrity"),
        (NX_COMPAT, "nx"),
        (APPCONTAINER, "appcontainer"),
        (GUARD_CF, "cfg"),
    ];
    let set: Vec<_> = names
        .iter()
        .filter(|(f, _)| v & f != 0)
        .map(|(_, n)| *n)
        .collect();
    if set.is_empty() {
        String::new()
    } else {
        format!("  ({})", set.join(", "))
    }
}

#[cfg(test)]
mod inspect_tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("victory-inspect-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A PE32+ image with one `.text` section and no imports, exports, TLS or CodeView.
    fn minimal_pe() -> Vec<u8> {
        let mut buf = vec![0u8; 0x400];
        buf[..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        buf[0x40..0x44].copy_from_slice(b"PE\0\0");
        // COFF file header.
        buf[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes()); // AMD64
        buf[0x46..0x48].copy_from_slice(&1u16.to_le_bytes()); // one section
        buf[0x54..0x56].copy_from_slice(&240u16.to_le_bytes()); // size of optional header
        buf[0x56..0x58].copy_from_slice(&0x0022u16.to_le_bytes()); // executable | large address aware
        // Optional header (PE32+).
        let opt = 0x58;
        buf[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        buf[opt + 0x10..opt + 0x14].copy_from_slice(&0x1000u32.to_le_bytes()); // entry rva
        buf[opt + 0x14..opt + 0x18].copy_from_slice(&0x1000u32.to_le_bytes()); // base of code
        buf[opt + 0x18..opt + 0x20].copy_from_slice(&0x1_4000_0000u64.to_le_bytes()); // image base
        buf[opt + 0x20..opt + 0x24].copy_from_slice(&0x1000u32.to_le_bytes()); // section alignment
        buf[opt + 0x24..opt + 0x28].copy_from_slice(&0x200u32.to_le_bytes()); // file alignment
        buf[opt + 0x38..opt + 0x3C].copy_from_slice(&0x2000u32.to_le_bytes()); // size of image
        buf[opt + 0x3C..opt + 0x40].copy_from_slice(&0x200u32.to_le_bytes()); // size of headers
        buf[opt + 0x44..opt + 0x46].copy_from_slice(&3u16.to_le_bytes()); // windows-cui
        buf[opt + 0x48..opt + 0x50].copy_from_slice(&0x10_0000u64.to_le_bytes()); // stack reserve
        buf[opt + 0x50..opt + 0x58].copy_from_slice(&0x1000u64.to_le_bytes()); // stack commit
        buf[opt + 0x6C..opt + 0x70].copy_from_slice(&16u32.to_le_bytes()); // data directories
        // One section header at 0x58 + 240.
        let sec = 0x148;
        buf[sec..sec + 5].copy_from_slice(b".text");
        buf[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes()); // virtual size
        buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // virtual address
        buf[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // size of raw data
        buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // pointer to raw data
        buf[sec + 36..sec + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes()); // code | execute | read
        buf
    }

    #[test]
    fn yes_prints_yes_or_no() {
        assert_eq!(yes(true), "yes");
        assert_eq!(yes(false), "no");
    }

    #[test]
    fn dll_flags_lists_the_named_bits_in_order_and_ignores_the_others() {
        assert_eq!(dll_flags(0), "");
        assert_eq!(dll_flags(0x0020), "  (high-entropy-va)");
        assert_eq!(dll_flags(0x0040), "  (dynamic-base)");
        assert_eq!(dll_flags(0x0080), "  (force-integrity)");
        assert_eq!(dll_flags(0x0100), "  (nx)");
        assert_eq!(dll_flags(0x1000), "  (appcontainer)");
        assert_eq!(dll_flags(0x4000), "  (cfg)");
        assert_eq!(dll_flags(0x1120), "  (high-entropy-va, nx, appcontainer)");
        assert_eq!(
            dll_flags(0xFFFF),
            "  (high-entropy-va, dynamic-base, force-integrity, nx, appcontainer, cfg)"
        );
        // Bits without a name print nothing.
        assert_eq!(dll_flags(0x0001 | 0x0002 | 0x8000), "");
    }

    #[test]
    fn run_and_lib_exports_report_a_file_they_cannot_read_or_parse() {
        let dir = scratch("errors");
        let missing = dir.join("missing.exe");
        let err = format!("{:#}", run(&missing, false, false).expect_err("missing"));
        assert!(err.contains("reading"), "{err}");
        assert!(err.contains("missing.exe"), "{err}");

        let garbage = dir.join("garbage.exe");
        std::fs::write(&garbage, b"MZ this is not a PE image").unwrap();
        let err = format!("{:#}", run(&garbage, false, false).expect_err("garbage"));
        assert!(err.contains("parsing"), "{err}");
        assert!(err.contains("garbage.exe"), "{err}");

        let err = format!("{:#}", lib_exports(&missing, false).expect_err("missing"));
        assert!(err.contains("reading"), "{err}");
        assert!(err.contains("missing.exe"), "{err}");
        let err = format!("{:#}", lib_exports(&garbage, false).expect_err("garbage"));
        assert!(err.contains("parsing"), "{err}");
        assert!(err.contains("garbage.exe"), "{err}");

        // A PE image is not an import library either.
        let pe = dir.join("tiny.exe");
        std::fs::write(&pe, minimal_pe()).unwrap();
        let err = format!("{:#}", lib_exports(&pe, false).expect_err("a PE"));
        assert!(err.contains("parsing"), "{err}");
        assert!(err.contains("tiny.exe"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_prints_a_minimal_pe_with_imports_and_exports_listed() {
        let dir = scratch("pe");
        let file = dir.join("tiny.exe");
        std::fs::write(&file, minimal_pe()).unwrap();
        let info = ImageInfo::parse(&std::fs::read(&file).unwrap()).expect("the minimal PE parses");
        assert!(!info.is_dll());
        assert_eq!(info.machine, 0x8664);
        assert_eq!(info.subsystem, 3);
        assert_eq!(info.subsystem_name(), "windows-cui");
        assert_eq!(info.image_base, 0x1_4000_0000);
        assert_eq!(info.size_of_image, 0x2000);
        assert_eq!(info.entry_rva, 0x1000);
        assert_eq!(info.stack_reserve, 0x10_0000);
        assert_eq!(info.stack_commit, 0x1000);
        assert_eq!(info.dll_characteristics, 0);
        assert_eq!(info.sections.len(), 1);
        assert_eq!(info.sections[0].name, ".text");
        assert_eq!(info.sections[0].rva, 0x1000);
        assert_eq!(info.sections[0].virtual_size, 0x200);
        assert_eq!(info.sections[0].file_size, 0x200);
        assert_eq!(info.import_count(), 0);
        assert!(info.imports.is_empty());
        assert!(info.delay_imports.is_empty());
        assert!(info.exports.is_empty());
        assert!(info.codeview.is_none());
        assert!(!info.has_relocations);
        assert!(!info.has_exception_table);
        assert!(!info.has_load_config);

        run(&file, true, true).expect("the minimal PE is printed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
