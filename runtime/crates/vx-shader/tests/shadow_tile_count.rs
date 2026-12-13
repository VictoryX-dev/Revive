//! The replacements of the two programs that sort the screen's tiles into the sun
//! shadow lists: `eae3498e6553afa8` counts the tiles of each class, `b8f3f7979d6bbc50`
//! writes them into the room that was counted. Ported from `larpcity/larp` #6164
//! (GPL-3.0-or-later).

const COUNT: &str = include_str!("../../../shaders/replace/eae3498e6553afa8.compute.hlsl");
const WRITE: &str = include_str!("../../../shaders/replace/b8f3f7979d6bbc50.compute.hlsl");

fn classes(source: &str) -> Vec<&str> {
    let lines = code(source);
    let start = lines
        .iter()
        .position(|l| l.starts_with("uint mask = 0u;"))
        .expect("the class selection");
    let mut depth = 0i32;
    let mut end = start;
    for (i, l) in lines.iter().enumerate().skip(start + 1) {
        depth += l.matches('{').count() as i32 - l.matches('}').count() as i32;
        if depth == 0 && *l == "}" {
            end = i;
            break;
        }
    }
    assert!(end > start, "the class selection does not close");
    lines[start..=end].to_vec()
}

#[test]
fn the_count_and_the_writer_classify_alike() {
    assert_eq!(classes(COUNT), classes(WRITE));
}

#[test]
fn the_count_depends_on_no_wave_size() {
    let code: String = COUNT
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !code.contains("Wave"),
        "a wave operation or WaveSize in the count"
    );
}

fn code(source: &str) -> Vec<&str> {
    source
        .lines()
        .map(|l| l.split("//").next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .collect()
}

fn find(lines: &[&str], block: &[&str]) -> Option<usize> {
    lines.windows(block.len()).position(|w| w == block)
}

fn only<'a>(lines: &[&'a str], what: &str, is: impl Fn(&str) -> bool) -> &'a str {
    let found: Vec<&str> = lines.iter().copied().filter(|l| is(l)).collect();
    assert_eq!(found.len(), 1, "one line {what}: {found:?}");
    found[0]
}

fn line<'a>(lines: &[&'a str], start: &str) -> &'a str {
    only(lines, &format!("begins with {start:?}"), |l| {
        l.starts_with(start)
    })
}

const TILE: &[&str] = &[
    "uint gid = (group << 10u) + t;",
    "bool live = edge_x > float((gid % width) << 4u) && edge_y > float((gid / width) << 4u) && gid < count;",
    "uint word = live ? words[min((count << 1u) + gid, MAX_ELEMENT)] : 0u;",
];

const CLEARED: &[&str] = &[
    "if (t < 25u)",
    "counts[t] = 0u;",
    "GroupMemoryBarrierWithGroupSync();",
];

const ADDED: &[&str] = &[
    "[unroll]",
    "for (uint c = 0u; c < 25u; c += 1u)",
    "{",
    "if ((mask & (1u << c)) != 0u)",
    "InterlockedAdd(counts[c], 1u);",
    "}",
    "GroupMemoryBarrierWithGroupSync();",
];

const STORED: &[&str] = &[
    "uint gid0 = group << 10u;",
    "bool live0 = edge_x > float((gid0 % width) << 4u) && edge_y > float((gid0 / width) << 4u) && gid0 < count;",
    "if (live0 && t < 25u)",
    "{",
    "uint be = list_word(table1, 64u);",
    "uint bs = view_shift(be);",
    "RWByteAddressBuffer bv = ResourceDescriptorHeap[min(be, NULL_SLOT)];",
    "uint off = group * 100u + (t << 2u);",
    "uint off_s = off + bs;",
    "bv.Store(min(off_s < bs ? off : off_s, MAX_BYTE), counts[t]);",
    "}",
    "}",
];

#[test]
fn the_count_adds_each_live_tile_to_its_classes_and_stores_the_totals() {
    let lines = code(COUNT);
    let class = classes(COUNT);
    let class_at = find(&lines, &class).expect("the class selection in the count");
    let class_end = class_at + class.len();
    let tile_at = class_at
        .checked_sub(TILE.len())
        .expect("the tile before the classes");

    assert_eq!(find(&lines, TILE), Some(tile_at), "the tile");
    let cleared = find(&lines, CLEARED).expect("the counters cleared");
    assert!(
        cleared < tile_at,
        "the counters cleared before the tile is read"
    );
    assert_eq!(find(&lines, ADDED), Some(class_end), "the adds");
    assert_eq!(
        find(&lines, STORED),
        Some(class_end + ADDED.len()),
        "the store"
    );
    assert_eq!(
        class_end + ADDED.len() + STORED.len(),
        lines.len(),
        "the store ends the program"
    );

    let counters: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.contains("counts"))
        .collect();
    assert_eq!(
        counters,
        [
            "groupshared uint counts[25];",
            "counts[t] = 0u;",
            "InterlockedAdd(counts[c], 1u);",
            "bv.Store(min(off_s < bs ? off : off_s, MAX_BYTE), counts[t]);",
        ],
        "the counters are used only to clear, add and store"
    );

    assert_eq!(find(&code(WRITE), ADDED), None);
}

#[test]
fn the_count_and_the_writer_read_the_tile_alike() {
    let count = code(COUNT);
    let write = code(WRITE);
    for start in [
        "cbuffer UserData",
        "ByteAddressBuffer table_lists",
        "ByteAddressBuffer view_shifts",
        "static const uint MAX_BYTE",
        "static const uint MAX_ELEMENT",
        "uint list_word(",
        "uint view_shift(",
        "[numthreads(",
        "uint4 u =",
        "uint table0 =",
        "uint table1 =",
        "uint group =",
        "uint ce =",
        "bool ce_heap =",
        "ByteAddressBuffer cv =",
        "uint4 k =",
        "uint count =",
        "uint width =",
        "uint se =",
        "uint ss =",
        "ByteAddressBuffer sv =",
        "float edge_x =",
        "float edge_y =",
    ] {
        assert_eq!(line(&count, start), line(&write, start), "{start}");
    }

    for (name, lines) in [("count", &count), ("writer", &write)] {
        assert_eq!(
            line(lines, "RWBuffer<"),
            "RWBuffer<uint> words = ResourceDescriptorHeap[min(list_word(table0, 1920u), NULL_SLOT)];",
            "the {name}'s view of the tile words"
        );
        assert_eq!(
            word_read(lines),
            "words[min((count << 1u) + gid, MAX_ELEMENT)]",
            "the {name}'s read of the tile word"
        );
        let code = lines.join("\n");
        assert!(
            !code.contains("asuint("),
            "the {name} reads the words through asuint"
        );
        assert!(!code.contains("float4"), "the {name} has a float4 view");
    }
    assert_eq!(
        line(&write, "words[min(at, MAX_ELEMENT)]"),
        "words[min(at, MAX_ELEMENT)] = value;",
        "the writer's store of the tile word"
    );
}

fn word_read<'a>(lines: &[&'a str]) -> &'a str {
    let l = only(lines, "reads the tile's word", |l| {
        l.contains("words[min((count << 1u) + gid,")
    });
    let from = l.find("words[").expect("the read");
    let end = l
        .strip_suffix(" : 0u;")
        .or_else(|| l.strip_suffix(';'))
        .expect("the read's end");
    &l[from..end.len()]
}
