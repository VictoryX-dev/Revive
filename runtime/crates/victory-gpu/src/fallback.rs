//! Another translation of a pipeline's shaders, for a pipeline the host
//! driver's compiler crashes on every time (a bad-list entry a calm attempt
//! of `victory warm` confirmed): its draws were dropped for good.
//!
//! A [`Variant`] is a translator setting that changes the code the driver
//! is handed and no result the program computes. `victory warm --all` tries
//! them in [`Variant::ALL`]'s order, narrowest first, on each such pipeline
//! in a process of its own; the first one the driver makes is written to
//! [`FILE`] (`<fingerprint> <pipeline key> <variant>`) beside the pipeline
//! library. From then on that pipeline, and it alone, is made from the
//! variant's translations of its shaders: by `warm`'s library pass (into the
//! library), by a run (loaded from there, or made). The variant's
//! translations are kept in the shader store under a key of their own
//! ([`crate::shader_cache`]); the shaders' ordinary translations, which
//! other pipelines share, stay as they are.
//!
//! The file names pipelines by the key runs and `warm` compute from the
//! title's shaders and state; nothing of the title is in the code.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

/// A translator setting a pipeline can be made with instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Variant {
    /// Compute programs whose wave size the translation leaves to the
    /// driver are given this one (`WaveSize(n)`,
    /// `victory_shader::emit::pinned_wave`). Such a program is correct in
    /// waves of any size, which the driver otherwise picks itself: the
    /// results do not change, the driver's compile does.
    Wave(u32),
    /// The program takes its `k`-th loop bypass always (narrowest first:
    /// `victory_shader::emit::rest_path`): a region holding a loop is
    /// skipped straight to where it rejoins, as the program itself does when
    /// the loop has nothing to do (a count of zero). What it writes is then
    /// what it writes for such an item: for a deformation, its rest pose.
    /// Results change (the loop's work is not done), but to the program's own
    /// values for that case, instead of nothing being written at all (the
    /// pipeline dropped: what the next pass reads is stale or zero).
    Rest(u8),
}

impl Variant {
    /// In the order `warm` tries them: 32 lanes first, the console's own
    /// width for most programs and the one RDNA drivers favour for compute;
    /// then 64.
    /// then each loop bypass in turn, narrowest first, up to [`REST_TRIES`].
    pub const ALL: [Variant; 2 + REST_TRIES as usize] = {
        let mut all = [Variant::Wave(32); 2 + REST_TRIES as usize];
        all[1] = Variant::Wave(64);
        let mut k = 0;
        while k < REST_TRIES {
            all[2 + k as usize] = Variant::Rest(k);
            k += 1;
        }
        all
    };

    pub fn tag(self) -> String {
        match self {
            Variant::Wave(n) => format!("wave{n}"),
            Variant::Rest(k) => format!("rest{k}"),
        }
    }

    pub fn parse(tag: &str) -> Option<Variant> {
        Variant::ALL.into_iter().find(|v| v.tag() == tag)
    }

    /// What tells its translations from the ordinary ones in the shader
    /// store's key.
    pub(crate) fn key_bytes(self) -> Vec<u8> {
        match self {
            // (2: bypasses whose writes the clean-up removes are refused; the
            // translations of the first form are not served.)
            Variant::Rest(_) => format!("variant {} 2", self.tag()).into_bytes(),
            _ => format!("variant {}", self.tag()).into_bytes(),
        }
    }

    /// Runs `translate` (on this thread) with the variant's setting.
    pub(crate) fn translate<R>(self, translate: impl FnOnce() -> R) -> R {
        match self {
            Variant::Wave(n) => victory_shader::emit::with_pinned_wave(n, translate),
            Variant::Rest(k) => victory_shader::emit::with_rest_path(usize::from(k), translate),
        }
    }
}

/// Loop bypasses tried at most ([`Variant::Rest`]).
pub const REST_TRIES: u8 = 12;

/// Whether fallbacks are used: `VICTORY_FALLBACKS=0` leaves every pipeline
/// with its ordinary translation (one the driver crashes on is dropped, as
/// before).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FALLBACKS").is_none_or(|v| v != "0"))
}

/// The file the fallbacks are recorded in, beside the pipeline library.
pub const FILE: &str = "fallbacks.txt";

/// A line of [`FILE`].
pub fn format(fingerprint: &str, key: &str, variant: Variant) -> String {
    format!("{fingerprint} {key} {}", variant.tag())
}

/// A line of [`FILE`] saying `variant` did not make the pipeline either
/// (`warm` does not try it again under that fingerprint).
pub fn format_failed(fingerprint: &str, key: &str, variant: Variant) -> String {
    format!("{fingerprint} {key} -{}", variant.tag())
}

/// The fallbacks of [`FILE`] under `fingerprint`, by pipeline key (a later
/// line wins; `<fingerprint> <key> none` takes one back).
pub fn parse(text: &str, fingerprint: &str) -> HashMap<String, Variant> {
    parse_all(text, fingerprint).0
}

/// [`parse`], and by pipeline key the variants that did not make it
/// ([`format_failed`]).
pub fn parse_all(text: &str, fingerprint: &str) -> (HashMap<String, Variant>, HashMap<String, Vec<Variant>>) {
    let (mut made, mut failed) = (HashMap::new(), HashMap::<String, Vec<Variant>>::new());
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(fp), Some(key), Some(tag)) = (words.next(), words.next(), words.next()) else { continue };
        if fp != fingerprint {
            continue;
        }
        if let Some(v) = tag.strip_prefix('-').and_then(Variant::parse) {
            failed.entry(key.to_owned()).or_default().push(v);
            continue;
        }
        match Variant::parse(tag) {
            Some(v) => {
                made.insert(key.to_owned(), v);
            }
            None if tag == "none" => {
                made.remove(key);
            }
            None => {}
        }
    }
    (made, failed)
}

/// The variant to try after those of `tried` failed; `None`: no more.
pub fn next(tried: &[Variant]) -> Option<Variant> {
    Variant::ALL.into_iter().find(|v| !tried.contains(v))
}

/// Where [`FILE`] is read from (the pipeline library's folder).
static DIR: OnceLock<PathBuf> = OnceLock::new();
/// One variant for every pipeline this process makes (`victory warm
/// --these ... --variant`, the fallback pass's processes).
static FORCED: OnceLock<Variant> = OnceLock::new();

/// Reads fallbacks from `dir` from now on.
pub fn use_folder(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// Every pipeline this process makes is made from `variant`.
pub fn force(variant: Variant) {
    let _ = FORCED.set(variant);
}

/// The variant the title pipeline `key` is made from, if it has one.
pub(crate) fn for_pipeline(key: &str) -> Option<Variant> {
    if let Some(v) = FORCED.get() {
        return Some(*v);
    }
    if !enabled() {
        return None;
    }
    static TABLE: OnceLock<HashMap<String, Variant>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let text = DIR.get().and_then(|d| std::fs::read_to_string(d.join(FILE)).ok()).unwrap_or_default();
            if text.is_empty() {
                return HashMap::new();
            }
            let fingerprint = crate::pipeline::known::fingerprint();
            let table = parse(&text, &fingerprint);
            if !table.is_empty() {
                tracing::info!(pipelines = table.len(), fingerprint, "pipelines made from a fallback translation of their shaders ({FILE})");
            }
            table
        })
        .get(key)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_name_themselves() {
        for v in Variant::ALL {
            assert_eq!(Variant::parse(&v.tag()), Some(v));
        }
        assert_eq!(Variant::Wave(32).tag(), "wave32");
        assert_eq!(Variant::parse("wave16"), None);
        assert_ne!(Variant::Wave(32).key_bytes(), Variant::Wave(64).key_bytes());
    }

    #[test]
    fn variants_are_tried_narrowest_first_once_each() {
        assert_eq!(next(&[]), Some(Variant::Wave(32)));
        assert_eq!(next(&[Variant::Wave(32)]), Some(Variant::Wave(64)));
        assert_eq!(next(&Variant::ALL), None);
    }

    #[test]
    fn the_file_maps_pipelines_under_their_fingerprint() {
        let fp = "e9cc66c4ece2c90a";
        let text = [
            format(fp, "aaaa", Variant::Wave(32)),
            format(fp, "bbbb", Variant::Wave(32)),
            format(fp, "bbbb", Variant::Wave(64)),
            format("0011223344556677", "cccc", Variant::Wave(32)),
            format(fp, "dddd", Variant::Wave(32)),
            format!("{fp} dddd none"),
            format!("{fp} eeee wave7"),
            "short line".into(),
        ]
        .join("\n");
        let table = parse(&text, fp);
        assert_eq!(table.len(), 2);
        assert_eq!(table["aaaa"], Variant::Wave(32));
        assert_eq!(table["bbbb"], Variant::Wave(64), "a later line wins");
        assert!(parse(&text, "0011223344556677").contains_key("cccc"));
    }

    #[test]
    fn variants_that_failed_are_not_tried_again() {
        let fp = "e9cc66c4ece2c90a";
        let text = [
            format_failed(fp, "aaaa", Variant::Wave(32)),
            format_failed(fp, "bbbb", Variant::Wave(32)),
            format(fp, "bbbb", Variant::Wave(64)),
            format_failed("0011223344556677", "aaaa", Variant::Wave(64)),
        ]
        .join("\n");
        let (made, failed) = parse_all(&text, fp);
        assert_eq!(made.len(), 1);
        assert_eq!(failed["aaaa"], vec![Variant::Wave(32)]);
        assert_eq!(next(&failed["aaaa"]), Some(Variant::Wave(64)));
        assert_eq!(made["bbbb"], Variant::Wave(64));
    }
}
