//! How much work the pipelines made before play are, for the time left on their progress panel
//! (`crate::overlay::time_left`).
//!
//! Their number says nothing of it: at a first start the 2,682 compute pipelines, made first, took
//! 83 % of the time, and the other 57,937 the rest. What takes the time is each program new to the
//! build, by its size and stage; a pipeline of programs already compiled is nearly free. The weights
//! below are fitted to three whole compiles on one PC (NVIDIA, 8 workers; 8.6, 8.8 and 17 minutes).
//! Only their ratios matter: the pace is measured where the build runs.
use super::{Arc, AtomicU64, FxHashSet, Mutex, NOT_QUEUED, Ordering, Pending, before_play, stage_keys};

/// A pipeline of programs already compiled, or whose blob is on disk.
const PIPELINE: u64 = 150;
/// More for one with a mesh stage, which is linked and compiled as a whole.
const MESH_PIPELINE: u64 = 5000;

/// A byte of a new program's container.
const fn byte(stage: &str) -> u64 {
    match stage.as_bytes() {
        b"compute" => 10,
        b"pixel" => 5,
        b"mesh" => 3,
        _ => 1,
    }
}

/// The work planned and not done, and done.
static LEFT: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);

/// The programs counted, by [`stage_keys`].
static SEEN: Mutex<Option<FxHashSet<usize>>> = Mutex::new(None);

fn weigh(p: &Pending, seen: &mut FxHashSet<usize>, on_disk: bool) -> u64 {
    if on_disk {
        return PIPELINE;
    }
    let programs: u64 = stage_keys(p)
        .zip(&p.shaders)
        .filter(|&(key, _)| seen.insert(key))
        .map(|(_, s)| s.container.len() as u64 * byte(s.stage))
        .sum();
    let mesh = p.shaders.iter().any(|s| s.stage == "mesh");
    PIPELINE + programs + if mesh { MESH_PIPELINE } else { 0 }
}

/// Counts `p`'s work, once, before play ([`before_play`]): before it is queued.
pub(super) fn plan(p: &Arc<Pending>) {
    if !before_play() || p.planned.swap(true, Ordering::Relaxed) {
        return;
    }
    let on_disk = crate::pipeline::manifest::expected_bytes(p.key())
        .is_some_and(|name| crate::pipeline::blobs::on_disk_bytes(&name));
    let work = weigh(p, SEEN.lock().get_or_insert_with(FxHashSet::default), on_disk);
    LEFT.fetch_add(work, Ordering::Relaxed);
    p.work.store(work, Ordering::Release);
}

/// Takes back the work of one that was not queued after all.
pub(super) fn unplan(p: &Pending) {
    if p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED {
        LEFT.fetch_sub(p.work.swap(0, Ordering::AcqRel), Ordering::Relaxed);
    }
}

/// `p` is made.
pub(super) fn done(p: &Pending) {
    let work = p.work.swap(0, Ordering::AcqRel);
    if work != 0 {
        DONE.fetch_add(work, Ordering::Relaxed);
        LEFT.fetch_sub(work, Ordering::Relaxed);
    }
}

/// The work done, and left.
pub(super) fn counts() -> (u64, u64) {
    (DONE.load(Ordering::Relaxed), LEFT.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::Shader;
    use std::sync::OnceLock;

    fn shader(stage: &'static str, size: usize) -> Arc<Shader> {
        Arc::new(Shader {
            stage,
            hash: format!("{stage}{size}"),
            full_hash: [0; 32],
            cull: false,
            container: vec![0u8; size].into(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            lists: OnceLock::new(),
            overwrite: OnceLock::new(),
        })
    }

    #[test]
    fn a_program_is_work_once_and_its_variants_are_nearly_free() {
        let mut seen = FxHashSet::default();
        let [vertex, pixel, mesh, compute] =
            [shader("vertex", 100), shader("pixel", 1000), shader("mesh", 1000), shader("compute", 1000)];
        let mut weigh = |shaders: &[&Arc<Shader>], on_disk| {
            let p = Pending::new(shaders.iter().map(|&s| s.clone()).collect(), None);
            super::weigh(&p, &mut seen, on_disk)
        };
        assert_eq!(weigh(&[&compute], true), PIPELINE, "its blob is on disk");
        assert_eq!(weigh(&[&compute], false), PIPELINE + 10_000);
        assert_eq!(weigh(&[&vertex, &pixel], false), PIPELINE + 100 + 5000);
        assert_eq!(weigh(&[&vertex, &pixel], false), PIPELINE, "a variant");
        assert_eq!(weigh(&[&mesh, &pixel], false), PIPELINE + MESH_PIPELINE + 3000);
    }

    #[test]
    fn a_quad_mask_variant_has_a_pixel_program_of_its_own() {
        let mut seen = FxHashSet::default();
        let base = Arc::new(Pending::new(vec![shader("vertex", 100), shader("pixel", 1000)], None));
        weigh(&base, &mut seen, false);
        assert_eq!(weigh(&Pending::quad_of(&base), &mut seen, false), PIPELINE + 5000);
    }
}
