//! Survey shader containers: bitcode, console additions and native code.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use vx_game::sgd5;
use vx_shader::gfx10::{self, Instruction};
use vx_shader::{Container, DxilProgram, FourCC, HwStage, ShaderError, native_programs};

/// Files above this size are skipped (read whole into memory for now).
pub(crate) const MAX_FILE: u64 = 2 << 30;

/// A shader container in a file: as is, or packed in an SGD5 record.
pub(crate) enum Source<'a> {
    Raw { offset: usize, data: &'a [u8] },
    Packed(sgd5::Record<'a>),
}

impl Source<'_> {
    /// The container bytes; `None` if a packed record is corrupt.
    pub(crate) fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Source::Raw { data, .. } => Some(Cow::Borrowed(data)),
            Source::Packed(r) => r.unpack().map(Cow::Owned),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Source::Raw { offset, .. } => format!("@{offset:#x}"),
            Source::Packed(r) => format!("@{:#x} {}", r.offset, r.name.unwrap_or("?")),
        }
    }
}

/// The packed records of SGD5 data, and every container stored as is (the
/// executable keeps some records uncompressed), found by its magic.
pub(crate) fn sources(data: &[u8]) -> Vec<Source<'_>> {
    let mut out: Vec<Source<'_>> = Vec::new();
    if sgd5::is_sgd5(data) {
        out.extend(sgd5::records(data).map(Source::Packed));
    }
    // Exactly the bytes the parser checked: what follows a container is not
    // part of it (nor of its hash).
    let raw = memchr::memmem::find_iter(data, b"DXBC").filter_map(|offset| {
        let size = Container::parse(&data[offset..]).ok()?.size;
        Some(Source::Raw {
            offset,
            data: &data[offset..offset + size],
        })
    });
    out.extend(raw);
    out
}

#[derive(Default)]
struct Totals {
    containers: usize,
    with_dxil_part: usize,
    with_bitcode: usize,
    standard_layout: usize,
    xdat: usize,
    xbop: usize,
    kinds: BTreeMap<String, usize>,
    with_native: usize,
    native_stages: BTreeMap<HwStage, usize>,
    native_errors: BTreeMap<String, usize>,
    decoded: usize,
    instructions: usize,
    unnamed: BTreeMap<String, usize>,
    decode_errors: BTreeMap<&'static str, usize>,
    files_with_shaders: usize,
}

pub fn run(paths: Vec<PathBuf>, verbose: bool, disasm: bool) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let mut t = Totals::default();
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if entry.metadata().map(|m| m.len()).unwrap_or(0) > MAX_FILE {
                eprintln!("skipping large file {}", path.display());
                continue;
            }
            let Ok(data) = std::fs::read(path) else {
                continue;
            };
            let mut found_here = 0;
            for source in sources(&data) {
                let Some(bytes) = source.bytes() else {
                    eprintln!("corrupt record {}{}", path.display(), source.label());
                    continue;
                };
                let Ok(container) = Container::parse(&bytes) else {
                    continue;
                };
                found_here += 1;
                t.containers += 1;
                let dxil = container.part(FourCC::DXIL);
                t.with_dxil_part += usize::from(dxil.is_some());
                let program = dxil.and_then(|p| DxilProgram::parse(p.data).ok());
                let mut listing = Vec::new();
                // Independent of the bitcode: titles may strip it.
                let native = match dxil.map(|p| native_programs(p.data)) {
                    Some(Ok(programs)) if !programs.is_empty() => {
                        t.with_native += 1;
                        let mut list = Vec::new();
                        for n in &programs {
                            *t.native_stages.entry(n.stage).or_default() += 1;
                            list.push(format!("{:?} {} B", n.stage, n.code.len()));
                            match gfx10::decode(&n.code) {
                                Ok(insts) => {
                                    t.decoded += 1;
                                    t.instructions += insts.len();
                                    for i in insts.iter().filter(|i| i.name().is_none()) {
                                        let key = format!("{:?} {:#x}", i.encoding, i.opcode);
                                        *t.unnamed.entry(key).or_default() += 1;
                                    }
                                    if disasm {
                                        // What a rule that replaces code is keyed by.
                                        listing.push(format!(
                                            "    code {} B, FNV-1a {:#018x}",
                                            n.code.len(),
                                            vx_shader::emit::code_key(&n.code)
                                        ));
                                        listing
                                            .extend(n.layout.iter().map(|p| format!("    {p:?}")));
                                        listing.extend(n.used.iter().map(|u| format!("    {u:?}")));
                                        listing.extend(
                                            insts.iter().map(|i| format_instruction(i, n.wave64)),
                                        );
                                    }
                                }
                                Err(e) => {
                                    let reason = match e {
                                        ShaderError::Isa { reason, .. } => reason,
                                        _ => "other",
                                    };
                                    *t.decode_errors.entry(reason).or_default() += 1;
                                    list.push(format!("({e})"));
                                }
                            }
                        }
                        format!(", native {}", list.join(" "))
                    }
                    Some(Err(e)) => {
                        *t.native_errors.entry(e.to_string()).or_default() += 1;
                        format!(", native: {e}")
                    }
                    _ => String::new(),
                };
                let line = match &program {
                    Some(p) => {
                        t.with_bitcode += 1;
                        let x = p.xbox_extras();
                        t.standard_layout += usize::from(p.is_standard_layout());
                        t.xdat += usize::from(x.xdat);
                        t.xbop += usize::from(x.xbop);
                        *t.kinds.entry(format!("{:?}", p.kind)).or_default() += 1;
                        format!(
                            "{:?} sm{}.{} bitcode {} B, xdat {}, xbop {}",
                            p.kind,
                            p.shader_model.0,
                            p.shader_model.1,
                            p.bitcode.len(),
                            x.xdat,
                            x.xbop
                        )
                    }
                    None => "no parsable DXIL program".to_owned(),
                } + &native;
                if verbose {
                    println!("{}{}: {line}", path.display(), source.label());
                    for l in &listing {
                        println!("{l}");
                    }
                }
            }
            t.files_with_shaders += usize::from(found_here > 0);
        }
    }
    println!(
        "containers found       {} (in {} files)",
        t.containers, t.files_with_shaders
    );
    println!("  with DXIL part       {}", t.with_dxil_part);
    println!("  with LLVM bitcode    {}", t.with_bitcode);
    println!("  PC-standard layout   {}", t.standard_layout);
    println!("  XDAT prefix          {}", t.xdat);
    println!("  xbop trailer         {}", t.xbop);
    for (k, n) in &t.kinds {
        println!("  {k:<20} {n}");
    }
    println!("  with native code     {}", t.with_native);
    for (stage, n) in &t.native_stages {
        println!("    {:<18} {n}", format!("{stage:?}"));
    }
    for (e, n) in &t.native_errors {
        println!("  native unreadable    {n}: {e}");
    }
    if t.with_native > 0 {
        println!(
            "  decoded programs     {} ({} instructions)",
            t.decoded, t.instructions
        );
        for (e, n) in &t.decode_errors {
            println!("  decode failed        {n}: {e}");
        }
        let mut unnamed: Vec<_> = t.unnamed.iter().collect();
        unnamed.sort_by_key(|&(_, n)| std::cmp::Reverse(*n));
        for (op, n) in unnamed.iter().take(10) {
            println!("  opcode not in table  {op} x{n}");
        }
    }
    if t.containers == 0 {
        println!("(none found: shaders may sit in compressed or encrypted archives)");
    }
    Ok(())
}

fn format_instruction(i: &Instruction, wave64: bool) -> String {
    let words: Vec<_> = i.words.iter().map(|w| format!("{w:08X}")).collect();
    let text = match i.name() {
        Some(_) => i.text(wave64),
        None => format!("<{:?} {:#x}>", i.encoding, i.opcode),
    };
    format!("    {:06x}: {:<44} {text}", i.offset, words.join(" "))
}

#[cfg(test)]
mod shader_tests {
    use super::*;

    /// A container with no parts: the 0x20-byte header alone.
    fn container() -> Vec<u8> {
        let mut v = vec![0u8; 0x20];
        v[0..4].copy_from_slice(b"DXBC");
        v[0x14..0x16].copy_from_slice(&1u16.to_le_bytes());
        v[0x18..0x1c].copy_from_slice(&0x20u32.to_le_bytes());
        v
    }

    #[test]
    fn raw_containers_are_found_by_magic_at_their_offsets() {
        assert!(sources(b"").is_empty());
        assert!(sources(b"no shader magic here").is_empty());
        // A truncated header is not a container.
        assert!(sources(b"DXBC").is_empty());

        let one = container();
        let found = sources(&one);
        assert_eq!(found.len(), 1);
        let Source::Raw { offset, data } = &found[0] else {
            panic!("expected a raw container");
        };
        assert_eq!(*offset, 0);
        assert_eq!(*data, &one[..]);
        assert_eq!(found[0].label(), "@0x0");
        assert_eq!(found[0].bytes().as_deref(), Some(&one[..]));

        // Garbage before, between and after: the container is exactly its size.
        let mut buf = b"XXXX".to_vec();
        buf.extend_from_slice(&one);
        buf.extend_from_slice(b"YYYY");
        buf.extend_from_slice(&one);
        buf.extend_from_slice(b"ZZ");
        let found = sources(&buf);
        let offsets: Vec<usize> = found
            .iter()
            .map(|s| match s {
                Source::Raw { offset, data } => {
                    assert_eq!(data.len(), one.len());
                    *offset
                }
                Source::Packed(_) => panic!("expected raw containers"),
            })
            .collect();
        assert_eq!(offsets, vec![4, 0x28]);
        assert_eq!(found[1].label(), "@0x28");

        // A header whose size runs past the data is skipped; a valid one after it is still found.
        let mut cut = one.clone();
        cut[0x18..0x1c].copy_from_slice(&0x41u32.to_le_bytes());
        assert!(sources(&cut).is_empty());
        let mut both = cut.clone();
        both.extend_from_slice(&one);
        let found = sources(&both);
        assert_eq!(found.len(), 1);
        let Source::Raw { offset, .. } = &found[0] else {
            panic!("expected a raw container");
        };
        assert_eq!(*offset, 0x20);

        // SGD5 magic with no records leaves the raw containers found.
        let mut sgd = b"SGD5".to_vec();
        sgd.extend_from_slice(&one);
        assert_eq!(sources(&sgd).len(), 1);
    }

    #[test]
    fn instructions_are_formatted_with_offset_words_and_text() {
        // s_endpgm: one word, no operands.
        let endpgm = 0xBF81_0000u32.to_le_bytes();
        let decoded = gfx10::decode(&endpgm).expect("decode s_endpgm");
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            format_instruction(&decoded[0], false),
            format!("    000000: {:<44} s_endpgm", "BF810000")
        );

        // v_mov_b32 v1, lit(0x12345678): VOP1 (bits 31:25 = 0x3F), opcode 0x01 at bits 16:9, src0 0xFF
        // (literal) at bits 8:0, vdst 1, plus the literal.
        let word = (0x3Fu32 << 25) | (0x01 << 9) | 0xFF | (1 << 17);
        let mut code = word.to_le_bytes().to_vec();
        code.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        // The decoder walks the whole program, so end it with s_endpgm.
        code.extend_from_slice(&0xBF81_0000u32.to_le_bytes());
        let decoded = gfx10::decode(&code).expect("decode v_mov_b32");
        assert_eq!(decoded.len(), 2);
        assert_eq!(
            format_instruction(&decoded[0], false),
            format!(
                "    000000: {:<44} v_mov_b32 v1, lit(0x12345678)",
                "7E0202FF 12345678"
            )
        );
        // A VOP instruction reads the same in wave32 and wave64.
        assert_eq!(
            format_instruction(&decoded[0], true),
            format_instruction(&decoded[0], false)
        );

        // An opcode outside the table prints its encoding and number.
        let unknown = Instruction {
            offset: 0x10,
            encoding: gfx10::Encoding::Sop1,
            opcode: 0xfff,
            words: vec![0xDEAD_BEEF, 0x1234_5678],
        };
        assert_eq!(unknown.name(), None);
        assert_eq!(
            format_instruction(&unknown, false),
            format!("    000010: {:<44} <Sop1 0xfff>", "DEADBEEF 12345678")
        );
    }
}
