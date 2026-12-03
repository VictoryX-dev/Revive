//! `victory bvh-check <folder>`: looks through the arenas a run wrote out
//! (`VICTORY_MEMORY_DUMP=<folder>` and a file `go` there, diagnostics
//! builds; `crate::memory`'s dump in victory-gpu) for ray-tracing
//! structures that are not right: overlapping places, headers out of
//! range, node pointers outside their structure or reached twice, boxes
//! with bounds that are not numbers or turned inside out, leaves of the
//! wrong kind, instance transforms that are not finite, instances naming a
//! bottom level that is not there, and pages that are not in the dump.
//!
//! What a dump has: `pages.txt` (per line a title page's address, its arena
//! and its offset there, and the structures the run named: `walked`,
//! `built`, `packed`) and `arena-<n>.bin` (each arena's bytes as the card
//! held them). Every 256-byte place of every page is looked at for a header,
//! besides those named.
//!
//! The formats are `victory_shader::bvh`'s and `runtime/docs/fork-ray-tracing.md`'s.
//! Assumed and not seen in the title's code (as in `native_dxr` on its
//! branch): a node pointer, the root's too, is relative to its structure's
//! header (`(pointer >> 3) << 6` bytes past it); an instance's dwords 0-11
//! are its matrix and dword 15 the bottom level's address in 256-byte
//! units. If the root is not relative, every structure is "outside" and
//! the summary says so.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use victory_shader::bvh;

/// A page of title memory, as the directory of memory by address keeps them.
const PAGE: u64 = 1 << 16;
/// Header dword 0: the version, and the marks this layer knows.
const VERSION: u32 = 6;
const BOTTOM: u32 = 0x8000;
const PACKED: u32 = 0x100;
const KNOWN_MARKS: u32 = 0x8000 | 0x100 | 0x4 | 0x2;
/// The most nodes a header may name (as the layer's own walk).
const MOST_NODES: u32 = 1 << 22;
/// A coordinate bigger than this is taken as garbage.
const FAR: f32 = 1.0e7;

/// Title memory as the dump has it.
#[derive(Default)]
pub struct Space {
    /// Per title page: the arena's bytes and the page's offset in them.
    pages: HashMap<u64, (usize, usize)>,
    arenas: Vec<Vec<u8>>,
}

impl Space {
    /// A page of title memory at `address` (page aligned) with these bytes.
    #[cfg(test)]
    pub fn put(&mut self, address: u64, bytes: Vec<u8>) {
        assert_eq!(bytes.len() as u64, PAGE);
        self.arenas.push(bytes);
        self.pages.insert(address / PAGE, (self.arenas.len() - 1, 0));
    }

    fn has(&self, address: u64) -> bool {
        self.pages.contains_key(&(address / PAGE))
    }

    /// 64 bytes at a 64-byte-aligned address.
    pub fn read(&self, address: u64) -> Option<[u32; 16]> {
        let &(arena, offset) = self.pages.get(&(address / PAGE))?;
        let at = offset + (address % PAGE) as usize;
        let bytes = self.arenas[arena].get(at..at + 64)?;
        Some(std::array::from_fn(|k| u32::from_le_bytes(bytes[4 * k..4 * k + 4].try_into().expect("four bytes"))))
    }
}

/// What a dump names.
#[derive(Default)]
pub struct Named {
    pub structures: Vec<u64>,
    pub frame: Option<u64>,
}

/// Reads a dump folder.
pub fn load(dir: &Path) -> Result<(Space, Named)> {
    let text = std::fs::read_to_string(dir.join("pages.txt")).with_context(|| format!("{}: no pages.txt", dir.display()))?;
    let mut space = Space::default();
    let mut named = Named::default();
    let mut arenas: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    for line in text.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["walked" | "built" | "packed", at, ..] => named.structures.extend(hex(at)),
            ["frame", n] => named.frame = n.parse().ok(),
            [page, arena, offset] if page.starts_with("0x") => {
                let (Some(page), Ok(arena), Some(offset)) = (hex(page), arena.parse::<usize>(), hex(offset)) else {
                    continue;
                };
                if let std::collections::btree_map::Entry::Vacant(v) = arenas.entry(arena) {
                    let path = dir.join(format!("arena-{arena}.bin"));
                    v.insert(std::fs::read(&path).with_context(|| format!("{}", path.display()))?);
                }
                space.pages.insert(page / PAGE, (arena, offset as usize));
            }
            _ => {}
        }
    }
    // Arenas by their number: the pages name them so.
    let most = arenas.keys().next_back().map_or(0, |&n| n + 1);
    space.arenas = (0..most).map(|n| arenas.remove(&n).unwrap_or_default()).collect();
    Ok((space, named))
}

/// A structure's header.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Header {
    marks: u32,
    nodes: u32,
    elements: u32,
    bounds: [f32; 6],
    root: u32,
}

impl Header {
    /// Dword 0 a header's: version 6 and no marks this layer does not know.
    fn looks(words: &[u32; 16]) -> bool {
        words[0] & 0xffff == VERSION && (words[0] >> 16) & !KNOWN_MARKS == 0 && words[1] > 0 && words[1] < MOST_NODES
    }

    fn parse(words: &[u32; 16]) -> Self {
        Self {
            marks: words[0] >> 16,
            nodes: words[1],
            elements: words[3],
            bounds: std::array::from_fn(|k| f32::from_bits(words[4 + k])),
            root: words[12],
        }
    }

    fn bottom(&self) -> bool {
        self.marks & BOTTOM != 0
    }

    fn bytes(&self) -> u64 {
        (u64::from(self.nodes) + 1) * 64
    }
}

/// Whether a box is numbers, not too far, and not inside out.
fn good_box(b: &[f32; 6]) -> bool {
    b.iter().all(|v| v.is_finite() && v.abs() < FAR) && (0..3).all(|k| b[k] <= b[k + 3])
}

/// What is wrong with one structure (the first thing found).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Fault {
    /// Its bounds in the header.
    HeaderBounds,
    /// A pointer out of its bytes.
    Outside,
    /// A node reached twice.
    Twice,
    /// A child's box.
    BadBox,
    /// A leaf of the other level's kind, or a procedural one.
    Kind,
    /// More box nodes than the header has room for.
    TooMany,
    /// A page the dump does not have.
    Missing,
    /// An instance's matrix.
    Transform,
    /// An instance's bottom level: its page not in the dump, or no header of
    /// an unpacked bottom level there.
    BottomGone,
    BottomBad,
}

/// One structure looked at.
#[derive(Debug, Clone, PartialEq)]
pub struct Looked {
    pub base: u64,
    pub bytes: u64,
    pub bottom: bool,
    pub packed: bool,
    pub fault: Option<Fault>,
    pub boxes: u32,
    pub leaves: u32,
    pub elements: u32,
}

/// Walks the structure at `base` (its header looked right).
fn look(space: &Space, base: u64) -> Option<Looked> {
    let words = space.read(base)?;
    if !Header::looks(&words) {
        return None;
    }
    let h = Header::parse(&words);
    let mut out = Looked {
        base,
        bytes: h.bytes(),
        bottom: h.bottom(),
        packed: h.marks & PACKED != 0,
        fault: None,
        boxes: 0,
        leaves: 0,
        elements: h.elements,
    };
    if out.packed {
        return Some(out);
    }
    if h.elements > 0 && !good_box(&h.bounds) {
        out.fault = Some(Fault::HeaderBounds);
        return Some(out);
    }
    out.fault = walk(space, base, &h, &mut out).err();
    Some(out)
}

fn walk(space: &Space, base: u64, h: &Header, out: &mut Looked) -> Result<(), Fault> {
    let end = base + h.bytes();
    let inside = |at: u64, n: u64| at > base && at + n <= end;
    let read = |at: u64| space.read(at).ok_or(Fault::Missing);
    let node = |pointer: u32| base + (u64::from(pointer >> 3) << 6);
    let mut seen = HashSet::new();
    let mut stack = vec![h.root];
    while let Some(pointer) = stack.pop() {
        if pointer == bvh::NONE {
            continue;
        }
        let at = node(pointer);
        match bvh::kind(u64::from(pointer)) {
            kind @ (4 | 5) => {
                let wide = kind == 5;
                if !inside(at, if wide { 128 } else { 64 }) {
                    return Err(Fault::Outside);
                }
                if !seen.insert(at) {
                    return Err(Fault::Twice);
                }
                out.boxes += 1;
                if out.boxes > h.nodes {
                    return Err(Fault::TooMany);
                }
                let first = read(at)?;
                let mut w = [0u32; 28];
                w[..16].copy_from_slice(&first);
                if wide {
                    w[16..].copy_from_slice(&read(at + 64)?[..12]);
                }
                let children = bvh::children(&w);
                let boxes = if wide { bvh::boxes32(&w) } else { bvh::boxes16(&w) };
                for (child, b) in children.iter().zip(&boxes) {
                    if *child != bvh::NONE && !good_box(b) {
                        return Err(Fault::BadBox);
                    }
                }
                stack.extend(children.iter().rev().copied());
            }
            kind @ 0..=3 => {
                if !h.bottom() {
                    return Err(Fault::Kind);
                }
                if !inside(at, 64) {
                    return Err(Fault::Outside);
                }
                // (Up to four triangles share a node: their pointers differ.)
                if !seen.insert(at | u64::from(kind)) {
                    return Err(Fault::Twice);
                }
                read(at)?;
                out.leaves += 1;
            }
            6 => {
                if h.bottom() {
                    return Err(Fault::Kind);
                }
                if !inside(at, 128) {
                    return Err(Fault::Outside);
                }
                if !seen.insert(at) {
                    return Err(Fault::Twice);
                }
                let w = read(at)?;
                out.leaves += 1;
                let matrix: [f32; 12] = std::array::from_fn(|k| f32::from_bits(w[k]));
                if !matrix.iter().all(|v| v.is_finite() && v.abs() < FAR) || determinant(&matrix).abs() < 1e-12 {
                    return Err(Fault::Transform);
                }
                let bottom = u64::from(w[15]) << 8;
                if !space.has(bottom) {
                    return Err(Fault::BottomGone);
                }
                let header = space.read(bottom).ok_or(Fault::BottomGone)?;
                if !Header::looks(&header) || !Header::parse(&header).bottom() {
                    return Err(Fault::BottomBad);
                }
            }
            _ => return Err(Fault::Kind),
        }
    }
    Ok(())
}

fn determinant(m: &[f32; 12]) -> f64 {
    let a = |r: usize, c: usize| f64::from(m[4 * r + c]);
    a(0, 0) * (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1)) - a(0, 1) * (a(1, 0) * a(2, 2) - a(1, 2) * a(2, 0))
        + a(0, 2) * (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0))
}

/// Everything found.
#[derive(Debug, Default)]
pub struct Report {
    pub looked: Vec<Looked>,
    /// Pairs of structures whose bytes overlap: the earlier one's base, the
    /// later one's, and the bytes in both.
    pub overlaps: Vec<(u64, u64, u64)>,
    /// Named by the run and with no header found there.
    pub named_without_header: Vec<u64>,
}

/// Looks at every 256-byte place of every page, and at the places named.
pub fn check(space: &Space, named: &[u64]) -> Report {
    let mut bases: Vec<u64> = Vec::new();
    for &page in space.pages.keys() {
        for at in (0..PAGE).step_by(256) {
            let address = page * PAGE + at;
            if space.read(address).is_some_and(|w| Header::looks(&w)) {
                bases.push(address);
            }
        }
    }
    let mut report = Report::default();
    for &at in named {
        if !space.read(at).is_some_and(|w| Header::looks(&w)) {
            report.named_without_header.push(at);
        }
    }
    bases.sort_unstable();
    bases.dedup();
    report.looked = bases.iter().filter_map(|&b| look(space, b)).collect();
    // Overlaps, of headers that look right: a structure ends where its
    // header says. (Within one, its own nodes; past its end, another's.)
    let mut open: Vec<(u64, u64)> = Vec::new();
    for l in &report.looked {
        open.retain(|&(_, end)| end > l.base);
        for &(base, end) in &open {
            report.overlaps.push((base, l.base, end.min(l.base + l.bytes) - l.base));
        }
        open.push((l.base, l.base + l.bytes));
    }
    report
}

/// The report as lines.
pub fn lines(report: &Report, named: &Named) -> Vec<String> {
    let mut out = Vec::new();
    let (bottoms, tops) = report.looked.iter().fold((0, 0), |(b, t), l| if l.bottom { (b + 1, t) } else { (b, t + 1) });
    let packed = report.looked.iter().filter(|l| l.packed).count();
    out.push(format!(
        "structures {} ({} bottom levels, {} top levels; {} still packed, not walked){}",
        report.looked.len(),
        bottoms,
        tops,
        packed,
        named.frame.map(|f| format!(", dumped in frame {f}")).unwrap_or_default()
    ));
    let mut faults: BTreeMap<Fault, Vec<u64>> = BTreeMap::new();
    for l in &report.looked {
        if let Some(f) = l.fault {
            faults.entry(f).or_default().push(l.base);
        }
    }
    let walked = report.looked.iter().filter(|l| !l.packed).count();
    let good = walked - faults.values().map(Vec::len).sum::<usize>();
    out.push(format!("walked {walked}: {good} good"));
    for (fault, at) in &faults {
        let some: Vec<String> = at.iter().take(8).map(|a| format!("{a:#x}")).collect();
        out.push(format!("  {fault:?}: {} (e.g. {})", at.len(), some.join(" ")));
    }
    let mismatched = report.looked.iter().filter(|l| !l.packed && l.fault.is_none() && l.bottom && l.leaves != l.elements).count();
    out.push(format!(
        "  good bottom levels whose triangles walked differ from the header's count: {mismatched} (the count's meaning is assumed)"
    ));
    if walked > 0 && faults.get(&Fault::Outside).is_some_and(|v| v.len() == walked) {
        out.push("every walked structure has a pointer outside it: the root pointer is probably not relative to the header (an assumption of this check)".into());
    }
    let bytes: u64 = report.overlaps.iter().map(|o| o.2).sum();
    out.push(format!("overlapping pairs {} ({} KB in both)", report.overlaps.len(), bytes >> 10));
    for (a, b, n) in report.overlaps.iter().take(20) {
        out.push(format!("  {a:#x} and {b:#x}: {n} bytes"));
    }
    out.push(format!("named by the run with no header there now: {}", report.named_without_header.len()));
    out
}

pub fn run(dir: &Path) -> Result<()> {
    let (space, named) = load(dir)?;
    println!("folder         {}", dir.display());
    println!("pages          {} ({} arenas)", space.pages.len(), space.arenas.len());
    let report = check(&space, &named.structures);
    for line in lines(&report, &named) {
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x10_0000_0000;

    fn page() -> Vec<u8> {
        vec![0u8; PAGE as usize]
    }

    fn put_words(bytes: &mut [u8], at: usize, words: &[u32]) {
        for (k, w) in words.iter().enumerate() {
            bytes[at + 4 * k..at + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
        }
    }

    fn header(marks: u32, nodes: u32, elements: u32, root: u32) -> [u32; 16] {
        let mut h = [0u32; 16];
        h[0] = marks << 16 | VERSION;
        h[1] = nodes;
        h[3] = elements;
        for (k, v) in [-1.0f32, -1.0, -1.0, 1.0, 1.0, 1.0].iter().enumerate() {
            h[4 + k] = v.to_bits();
        }
        h[12] = root;
        h
    }

    /// A pointer to the node `nodes` 64-byte nodes past the header, of `kind`.
    fn ptr(nodes: u32, kind: u32) -> u32 {
        nodes << 3 | kind
    }

    /// A box32 node with `children` and unit boxes.
    fn box32(children: [u32; 4]) -> Vec<u32> {
        let mut w = children.to_vec();
        for _ in 0..4 {
            w.extend([-1.0f32, -1.0, -1.0, 1.0, 1.0, 1.0].map(f32::to_bits));
        }
        w.resize(32, 0);
        w
    }

    /// A bottom level at `at` in the page: header, a box node at node 1 (two
    /// nodes wide), a triangle node at node 3 with two triangles.
    fn bottom(bytes: &mut [u8], at: usize) {
        put_words(bytes, at, &header(BOTTOM, 3, 2, ptr(1, 5)));
        put_words(bytes, at + 64, &box32([ptr(3, 0), ptr(3, 1), bvh::NONE, bvh::NONE]));
    }

    #[test]
    fn a_good_bottom_level_walks() {
        let mut p = page();
        bottom(&mut p, 0);
        let mut space = Space::default();
        space.put(BASE, p);
        let r = check(&space, &[BASE]);
        assert_eq!(r.looked.len(), 1);
        let l = &r.looked[0];
        assert_eq!((l.fault, l.boxes, l.leaves, l.bottom), (None, 1, 2, true));
        assert!(r.overlaps.is_empty() && r.named_without_header.is_empty());
    }

    #[test]
    fn faults_are_found() {
        let mut p = page();
        // A pointer past the end.
        put_words(&mut p, 0, &header(BOTTOM, 3, 1, ptr(1, 5)));
        put_words(&mut p, 64, &box32([ptr(9, 0), bvh::NONE, bvh::NONE, bvh::NONE]));
        // A box inside out.
        put_words(&mut p, 0x400, &header(BOTTOM, 3, 1, ptr(1, 5)));
        let mut b = box32([ptr(3, 0), bvh::NONE, bvh::NONE, bvh::NONE]);
        b[4] = 5.0f32.to_bits();
        put_words(&mut p, 0x440, &b);
        // A top level whose instance's matrix is not finite.
        put_words(&mut p, 0x800, &header(0, 4, 1, ptr(1, 5)));
        put_words(&mut p, 0x840, &box32([ptr(3, 6), bvh::NONE, bvh::NONE, bvh::NONE]));
        let mut inst = [0u32; 16];
        inst[0] = f32::NAN.to_bits();
        put_words(&mut p, 0x8c0, &inst);
        // A top level whose instance names a bottom level not in the dump.
        put_words(&mut p, 0xc00, &header(0, 4, 1, ptr(1, 5)));
        put_words(&mut p, 0xc40, &box32([ptr(3, 6), bvh::NONE, bvh::NONE, bvh::NONE]));
        let mut inst = [0u32; 16];
        for k in [0, 5, 10] {
            inst[k] = 1.0f32.to_bits();
        }
        inst[15] = ((BASE + 7 * PAGE) >> 8) as u32;
        put_words(&mut p, 0xcc0, &inst);
        let mut space = Space::default();
        space.put(BASE, p);
        let r = check(&space, &[]);
        let faults: Vec<Option<Fault>> = r.looked.iter().map(|l| l.fault).collect();
        assert_eq!(faults, vec![Some(Fault::Outside), Some(Fault::BadBox), Some(Fault::Transform), Some(Fault::BottomGone)]);
    }

    #[test]
    fn overlapping_structures_are_paired() {
        let mut p = page();
        bottom(&mut p, 0);
        // Its header says 3 nodes (256 bytes with the last) and the next
        // starts 256 bytes on: no overlap; one that says 8 (576 bytes) runs
        // 64 bytes into the one 512 bytes on.
        bottom(&mut p, 0x100);
        put_words(&mut p, 0x100, &header(BOTTOM, 8, 2, ptr(1, 5)));
        bottom(&mut p, 0x300);
        let mut space = Space::default();
        space.put(BASE, p);
        let r = check(&space, &[BASE + 0x200]);
        assert_eq!(r.overlaps, vec![(BASE + 0x100, BASE + 0x300, 0x40)]);
        assert_eq!(r.named_without_header, vec![BASE + 0x200]);
    }

    #[test]
    fn a_dump_folder_is_read() {
        let dir = std::env::temp_dir().join(format!("bvh-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut arena = vec![0u8; 2 * PAGE as usize];
        bottom(&mut arena[PAGE as usize..], 0);
        std::fs::write(dir.join("arena-0.bin"), &arena).unwrap();
        std::fs::write(
            dir.join("pages.txt"),
            format!("walked {BASE:#x}\nframe 42\n{BASE:#x} 0 {:#x}\n", PAGE),
        )
        .unwrap();
        let (space, named) = load(&dir).unwrap();
        assert_eq!(named.frame, Some(42));
        let r = check(&space, &named.structures);
        assert_eq!(r.looked.len(), 1);
        assert_eq!(r.looked[0].fault, None);
        let text = lines(&r, &named).join("\n");
        assert!(text.contains("walked 1: 1 good"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
