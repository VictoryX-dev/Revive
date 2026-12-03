//! `victory verify-store`: how much of what a run can ask for was made ahead
//! of it, under the settings the command runs with (the same `VICTORY_...`
//! switches as the run: they are part of the translations' key). Nothing is
//! translated or compiled here; the D3D12 device is opened, as a run opens it,
//! for what the translations and the driver's fingerprint depend on.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use victory_hle::known_pipelines as known;
use victory_hle::prebuilt::{self, Coverage, Kind};
use victory_hle::shader_cache::{self, Entry};

/// What the coverage is worked out from.
struct Inputs<'a> {
    /// Containers the archives hold (`victory shaders`), if it has run.
    found: Option<&'a [[u8; 32]]>,
    /// Containers the pipeline book holds.
    book_shaders: &'a [[u8; 32]],
    /// The store's index under the current settings.
    index: &'a HashMap<[u8; 32], Entry>,
    /// Whether the store holds the entry with this key.
    stored: &'a dyn Fn(&str) -> bool,
    /// The book's pipeline keys.
    keys: &'a [String],
    /// The shader containers of each pipeline of the book.
    pipeline_shaders: &'a HashMap<String, Vec<[u8; 32]>>,
    /// Left out: the driver's compiler crashes or hangs on them.
    bad: &'a HashSet<String>,
    /// Of the bad ones, those made from a fallback translation instead
    /// (`fallbacks.txt`).
    fallbacks: &'a HashSet<String>,
    /// In the host pipeline library, and with no host pipeline at all, by
    /// `prebuilt-pipelines.txt` under the current fingerprint.
    made: &'a HashSet<&'a str>,
    none: &'a HashSet<&'a str>,
    /// The host pipeline library's file is there.
    library: bool,
    /// The early list: pipelines earlier runs drew with.
    early: &'a [&'a str],
    /// Passes of our own: known and stored, and whether one is stored.
    own: (usize, usize),
    own_stored: &'a dyn Fn(&str) -> bool,
    /// Misses earlier runs recorded.
    misses: &'a [(Kind, String)],
}

/// Why a pipeline of the book gets no host pipeline in a run as the store
/// stands, if it does not: these are the reasons a run is known to drop
/// draws for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Drops {
    /// On the bad list (`warm-bad.txt`).
    Bad,
    /// `warm` made it and got no host pipeline.
    None,
    /// A shader of it does not translate.
    Shader,
}

fn drops(i: &Inputs, failing: &HashSet<[u8; 32]>, key: &str) -> Option<Drops> {
    if i.library && i.made.contains(key) {
        return Option::None;
    }
    if i.bad.contains(key) && !i.fallbacks.contains(key) {
        Some(Drops::Bad)
    } else if i.none.contains(key) {
        Some(Drops::None)
    } else if i.pipeline_shaders.get(key).is_some_and(|s| s.iter().any(|h| failing.contains(h))) {
        Some(Drops::Shader)
    } else {
        Option::None
    }
}

/// The pipelines earlier runs drew with that a run is known to get no host
/// pipeline for, by why, with their keys.
fn used_dropping<'a>(i: &Inputs<'a>) -> Vec<(&'a str, Drops)> {
    let failing = failing_shaders(i);
    let book: HashSet<&str> = i.keys.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    i.early
        .iter()
        .copied()
        .filter(|k| book.contains(k) && seen.insert(*k))
        .filter_map(|k| drops(i, &failing, k).map(|d| (k, d)))
        .collect()
}

fn failing_shaders(i: &Inputs) -> HashSet<[u8; 32]> {
    i.index.iter().filter(|(_, e)| matches!(e, Entry::Fails(_))).map(|(h, _)| *h).collect()
}

fn coverage(i: &Inputs) -> Coverage {
    let mut shaders: HashSet<[u8; 32]> = i.book_shaders.iter().copied().collect();
    shaders.extend(i.found.into_iter().flatten().copied());
    let mut covered_prefixes = HashSet::new();
    let (mut translated, mut failing) = (0, 0);
    for hash in &shaders {
        let ok = match i.index.get(hash) {
            Some(Entry::Stored(key)) if (i.stored)(key) => {
                translated += 1;
                true
            }
            Some(Entry::Fails(_)) => {
                failing += 1;
                true
            }
            _ => false,
        };
        if ok {
            covered_prefixes.insert(blake3::Hash::from_bytes(*hash).to_hex()[..16].to_owned());
        }
    }
    let made = |key: &str| i.library && i.made.contains(key);
    let excluded = |key: &str| !made(key) && (i.bad.contains(key) && !i.fallbacks.contains(key) || i.none.contains(key));
    let book: HashSet<&str> = i.keys.iter().map(String::as_str).collect();
    let pipelines_prebuilt = book.iter().filter(|k| made(k)).count();
    let pipelines_excluded = book.iter().filter(|k| excluded(k)).count();
    let used: HashSet<&str> = i.early.iter().copied().filter(|k| !k.is_empty()).collect();
    let used_missing = used.iter().filter(|k| !made(k) && !excluded(k)).count();
    let used_unknown = used.iter().filter(|k| !book.contains(*k)).count();
    let misses_open = i
        .misses
        .iter()
        .filter(|(kind, key)| match kind {
            Kind::Pipeline => !made(key) && !excluded(key),
            Kind::Shader => !covered_prefixes.contains(key.as_str()),
            Kind::Own => !(i.own_stored)(key),
        })
        .count();
    let fails = failing_shaders(i);
    let pipelines_dropping = book.iter().filter(|k| drops(i, &fails, k).is_some()).count();
    Coverage {
        fallbacks: book.iter().filter(|k| i.fallbacks.contains(**k)).count(),
        pipelines_dropping,
        used_dropping: used_dropping(i).len(),
        shaders: shaders.len(),
        shaders_translated: translated,
        shaders_failing: failing,
        pipelines: book.len(),
        pipelines_prebuilt,
        pipelines_excluded,
        used: used.len(),
        used_missing,
        used_unknown,
        own: i.own.0,
        own_compiled: i.own.1,
        misses_open,
    }
}

/// Works the coverage out and prints it (with `detailed`, a line a kind
/// before the `coverage` line); whether everything is ready.
pub fn report(detailed: bool) -> Result<bool> {
    let cfg = victory_core::Config::load()?;
    let shaders_dir = cfg.cache_subdir("shaders")?;
    let dir = shaders_dir.with_file_name("pipelines");
    std::fs::create_dir_all(&dir)?;
    known::use_translations(shaders_dir);
    known::use_library(dir.clone());
    let (index, store, index_name) = shader_cache::current_index().unwrap_or_default();
    let found = shader_cache::found();
    let book_shaders = known::shader_hashes(&dir);
    let stored = |key: &str| shader_cache::entry_exists(&store, key);
    let keys = known::keys(&dir);
    let fingerprint = known::fingerprint();
    let bad = if known::bad_list_disabled() {
        HashSet::new()
    } else {
        known::parse_bad_keys(&read(&dir, known::WARM_BAD_FILE), &fingerprint)
    };
    let listed = read(&dir, prebuilt::PREBUILT_FILE);
    let made = prebuilt::parse_prebuilt(&listed, &fingerprint);
    let none = prebuilt::parse_prebuilt_none(&listed, &fingerprint);
    let library = known::library_bytes(&dir);
    let early_text = read(&dir, "early-pipelines.txt");
    let early: Vec<&str> = early_text.lines().collect();
    let own = known::own_coverage();
    let own_dir = dir.with_file_name("own");
    let own_stored = |key: &str| own_dir.join(format!("{key}.dxbc")).is_file();
    let misses = prebuilt::parse_misses(&read(&dir, prebuilt::MISSES_FILE));
    let pipeline_shaders = known::pipeline_shaders(&dir);
    let fallbacks: HashSet<String> =
        victory_hle::fallback::parse(&read(&dir, victory_hle::fallback::FILE), &fingerprint).into_keys().collect();
    let inputs = Inputs {
        found: found.as_deref(),
        book_shaders: &book_shaders,
        index: &index,
        stored: &stored,
        keys: &keys,
        pipeline_shaders: &pipeline_shaders,
        bad: &bad,
        fallbacks: &fallbacks,
        made: &made,
        none: &none,
        library: library > 0,
        early: &early,
        own,
        own_stored: &own_stored,
        misses: &misses,
    };
    let c = coverage(&inputs);
    if detailed {
        println!(
            "shaders      {} of {} translated under the current settings ({index_name}), {} do not translate, {} left{}",
            c.shaders_translated,
            c.shaders,
            c.shaders_failing,
            c.shaders_missing(),
            if found.is_none() { "; the archives were not scanned yet: run `victory shaders`" } else { "" }
        );
        println!(
            "pipelines    {} of {} in the host pipeline library ({fingerprint}, {library} bytes), {} left out, {} left",
            c.pipelines_prebuilt,
            c.pipelines,
            c.pipelines_excluded,
            c.pipelines_missing()
        );
        println!(
            "used         {} of {} pipelines earlier runs drew with are prebuilt or left out; {} of them are not in the book: no offline step can make them (a run with VICTORY_PIPELINE_BOOK=1 or VICTORY_PREBUILT_ONLY=1 writes them down)",
            c.used - c.used_missing.min(c.used),
            c.used,
            c.used_unknown
        );
        // (No "A of B" here: the launcher takes such a figure for coverage.)
        let dropping = used_dropping(&inputs);
        let by = |d: Drops| dropping.iter().filter(|(_, x)| *x == d).count();
        println!(
            "dropping     {} pipelines earlier runs drew with get no host pipeline from the store, and a run drops their draws (with VICTORY_PREBUILT_ONLY=1 it tries each once, but not one that ended a process of `warm`'s calm pass): {} on the bad list, {} with none, {} with a shader that does not translate; {} such pipelines in the book in all",
            c.used_dropping,
            by(Drops::Bad),
            by(Drops::None),
            by(Drops::Shader),
            c.pipelines_dropping
        );
        for (key, why) in dropping.iter().take(20) {
            println!("dropping     {key} {why:?}");
        }
        println!("fallbacks    {} pipelines the driver's compiler crashes on are made from another translation of their shaders (fallbacks.txt)", c.fallbacks);
        println!("own passes   {} of {} compiled", c.own_compiled, c.own);
        println!("misses       {} recorded by earlier runs, {} not covered yet", misses.len(), c.misses_open);
        println!(
            "per mille    shaders {} pipelines {} own {}",
            Coverage::permille(c.shaders_translated + c.shaders_failing, c.shaders),
            Coverage::permille(c.pipelines_prebuilt + c.pipelines_excluded, c.pipelines),
            Coverage::permille(c.own_compiled, c.own)
        );
    }
    println!("{}", c.line());
    Ok(c.ready())
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u8) -> [u8; 32] {
        *blake3::hash(&[n]).as_bytes()
    }

    #[test]
    fn coverage_is_worked_out_from_the_stores() {
        let found = [h(1), h(2), h(3)];
        let book_shaders = [h(3), h(4)];
        let index = HashMap::from([
            (h(1), Entry::Stored("k1".into())),
            (h(2), Entry::Fails("emit".into())),
            (h(4), Entry::Stored("gone".into())),
        ]);
        let stored = |key: &str| key == "k1";
        let keys: Vec<String> = ["p1", "p2", "p3", "p4"].map(str::to_owned).to_vec();
        let bad = HashSet::from(["p3".to_owned()]);
        let made = HashSet::from(["p1"]);
        let none = HashSet::from(["p2"]);
        let early = ["p1", "p4", "p9", ""];
        let own_stored = |key: &str| key == "o1";
        let prefix = |n| blake3::Hash::from_bytes(h(n)).to_hex()[..16].to_owned();
        let misses = vec![
            (Kind::Pipeline, "p1".to_owned()),
            (Kind::Pipeline, "p4".to_owned()),
            (Kind::Shader, prefix(1)),
            (Kind::Shader, prefix(4)),
            (Kind::Own, "o1".to_owned()),
            (Kind::Own, "o2".to_owned()),
        ];
        // p4 has the container that does not translate; p1 that container
        // too, but it is in the library.
        let pipeline_shaders = HashMap::from([
            ("p1".to_owned(), vec![h(1), h(2)]),
            ("p4".to_owned(), vec![h(3), h(2)]),
            ("p2".to_owned(), vec![h(1)]),
        ]);
        let inputs = Inputs {
            found: Some(&found),
            book_shaders: &book_shaders,
            index: &index,
            stored: &stored,
            keys: &keys,
            pipeline_shaders: &pipeline_shaders,
            bad: &bad,
            fallbacks: &HashSet::new(),
            made: &made,
            none: &none,
            library: true,
            early: &early,
            own: (3, 2),
            own_stored: &own_stored,
            misses: &misses,
        };
        let c = coverage(&inputs);
        // Four distinct containers: one stored, one failing, one never
        // translated, one whose entry is gone from the store.
        assert_eq!((c.shaders, c.shaders_translated, c.shaders_failing, c.shaders_missing()), (4, 1, 1, 2));
        assert_eq!((c.pipelines, c.pipelines_prebuilt, c.pipelines_excluded, c.pipelines_missing()), (4, 1, 2, 1));
        assert_eq!((c.used, c.used_missing, c.used_unknown), (3, 2, 1));
        assert_eq!(c.own_missing(), 1);
        assert_eq!(c.misses_open, 3, "p4, the shader of h(4) and o2");
        // A run drops the draws of p2 (none), p3 (bad) and p4 (its shader);
        // of those, earlier runs drew with p4.
        assert_eq!((c.pipelines_dropping, c.used_dropping), (3, 1));
        assert_eq!(used_dropping(&inputs), [("p4", Drops::Shader)]);
        assert!(!c.ready());

        // Without the library's file nothing counts as prebuilt.
        let c = coverage(&Inputs { library: false, ..inputs });
        assert_eq!((c.pipelines_prebuilt, c.pipelines_excluded), (0, 2));
        assert_eq!(c.pipelines_dropping, 4, "p1's failing container counts now");
    }

    /// The store of the run that dropped ~185 draws a frame: everything
    /// prebuilt but one pipeline the runs draw with, on the bad list. It was
    /// `ready=yes`; it is not.
    #[test]
    fn a_used_pipeline_on_the_bad_list_is_not_ready() {
        let index = HashMap::from([(h(1), Entry::Stored("k1".into())), (h(2), Entry::Stored("k2".into()))]);
        let keys: Vec<String> = ["good", "bad"].map(str::to_owned).to_vec();
        let pipeline_shaders = HashMap::from([("good".to_owned(), vec![h(1)]), ("bad".to_owned(), vec![h(2)])]);
        let bad = HashSet::from(["bad".to_owned()]);
        let made = HashSet::from(["good"]);
        let none = HashSet::new();
        let inputs = Inputs {
            found: Some(&[][..]),
            book_shaders: &[h(1), h(2)],
            index: &index,
            stored: &|_| true,
            keys: &keys,
            pipeline_shaders: &pipeline_shaders,
            bad: &bad,
            fallbacks: &HashSet::new(),
            made: &made,
            none: &none,
            library: true,
            early: &["good", "bad", "bad"],
            own: (1, 1),
            own_stored: &|_| true,
            misses: &[],
        };
        let c = coverage(&inputs);
        assert_eq!((c.pipelines_missing(), c.used_missing, c.used_dropping), (0, 0, 1));
        assert!(!c.ready());
        assert!(c.line().contains(" used_dropping=1 ") && c.line().ends_with("ready=no"));
        // Given a fallback translation: not dropped, but work left until the
        // library pass has made it.
        let fallbacks = HashSet::from(["bad".to_owned()]);
        let c = coverage(&Inputs { fallbacks: &fallbacks, ..inputs });
        assert_eq!((c.used_dropping, c.fallbacks, c.pipelines_missing()), (0, 1, 1));
        assert!(!c.ready());
        let made = HashSet::from(["good", "bad"]);
        let c = coverage(&Inputs { fallbacks: &fallbacks, made: &made, ..inputs });
        assert!(c.ready() && c.line().contains(" fallbacks=1 "), "{}", c.line());
        // Taken off the list (made by the calm pass and put in the library).
        assert!(coverage(&Inputs { made: &made, ..inputs }).ready());
    }

    #[test]
    fn without_a_scan_the_book_alone_counts() {
        let index = HashMap::new();
        let none = HashSet::new();
        let c = coverage(&Inputs {
            found: None,
            book_shaders: &[h(1)],
            index: &index,
            stored: &|_| true,
            keys: &[],
            pipeline_shaders: &HashMap::new(),
            bad: &HashSet::new(),
            fallbacks: &HashSet::new(),
            made: &none,
            none: &none,
            library: false,
            early: &[],
            own: (0, 0),
            own_stored: &|_| true,
            misses: &[],
        });
        assert_eq!((c.shaders, c.shaders_missing()), (1, 1));
        assert!(!c.ready());
    }
}
