//! The pipelines foreseen (`GraphicsState::foreseen`) against a list of a
//! title's own creations.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// Which of the creations past the first `VICTORYX_TEST_LIST_KNOWN` of the
/// list in `VICTORYX_TEST_LIST_DIR` were foreseen from those before.
#[test]
#[ignore = "needs a title's list of creations"]
fn foreseen_among_a_titles_own_creations() {
    let dir = std::env::var("VICTORYX_TEST_LIST_DIR").expect("a folder with the list");
    let number = |name: &str| std::env::var(name).expect("set").parse::<usize>().expect("a number");
    let (known, drawn_known) = (number("VICTORYX_TEST_LIST_KNOWN"), number("VICTORYX_TEST_DRAWN_KNOWN"));
    let dir = Path::new(&dir);
    let mut all = Vec::new();
    super::read_listed(dir, |p| {
        let p = Arc::new(p);
        all.push(p.clone());
        p
    })
    .expect("the list reads");
    let drawn_file = std::fs::read_to_string(dir.join(super::DRAWN_FILE)).expect("the drawn list reads");
    let drawn: Vec<&str> = drawn_file.lines().collect();
    let before: HashSet<&str> = drawn.iter().take(drawn_known).copied().collect();
    let in_run: HashSet<&str> = drawn.iter().skip(drawn_known).copied().collect();
    let (old, new) = all.split_at(known.min(all.len()));
    let listed: HashSet<&str> = old.iter().map(|p| p.key()).collect();
    let mut from: HashMap<String, (usize, usize, usize)> = HashMap::new();
    for p in old {
        if let Some(next) = p.foreseen() {
            let entry = from.entry(next.key().to_owned()).or_default();
            entry.0 += 1;
            entry.1 += usize::from(before.contains(p.key()));
            entry.2 += usize::from(in_run.contains(p.key()));
        }
    }
    let fresh = |want: fn(&(usize, usize, usize)) -> bool| {
        from.iter().filter(|(key, from)| !listed.contains(key.as_str()) && want(from)).count()
    };
    println!("list {} known {} new {}; drawn before {} in the run {}", all.len(), old.len(), new.len(), before.len(), in_run.len());
    println!("foreseen in all {}, not listed {}, of those from drawn before {}, drawn at all {}",
        from.len(), fresh(|_| true), fresh(|f| f.1 > 0), fresh(|f| f.1 + f.2 > 0));
    let hits = |want: fn(&(usize, usize, usize)) -> bool| {
        new.iter().filter(|p| from.get(p.key()).is_some_and(want)).count()
    };
    println!("of the {} new: foreseen {}, from one drawn before {}, drawn at all {}",
        new.len(), hits(|_| true), hits(|f| f.1 > 0), hits(|f| f.1 + f.2 > 0));
    let listed_hits = old.iter().filter(|p| from.contains_key(p.key())).count();
    println!("already listed and foreseen {listed_hits}");
    if let Ok(waited) = std::fs::read_to_string(dir.join("waited.txt")) {
        let waited: Vec<&str> = waited.lines().collect();
        let of = |want: fn(&(usize, usize, usize)) -> bool| waited.iter().filter(|key| from.get(**key).is_some_and(want)).count();
        println!("of the {} a frame stood for: foreseen {}, from one drawn before {}, new {}", waited.len(), of(|_| true), of(|f| f.1 > 0),
            waited.iter().filter(|key| new.iter().any(|p| p.key() == **key)).count());
    }
}
