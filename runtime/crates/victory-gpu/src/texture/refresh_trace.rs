//! One operator-selected placed SRV per capture. The queue fence proves that
//! its copy ran. A later CPU descriptor snapshot is separate evidence.

use std::cell::Cell;
use std::io::Read;
use std::sync::{Mutex, Weak};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::descriptor::{Heap, host::HostHeap};

const FRAMES: u64 = 120;
pub(super) const MAX_BYTES: usize = 32 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    frame: u64,
    heap: u64,
    pub(crate) slot: u32,
    key: u64,
}

impl Selection {
    pub(crate) fn matches(self, index: u32, handle: Option<u64>) -> bool {
        self.slot == index && handle.is_some_and(|handle| crate::descriptor::host::record_key(handle) == self.key)
    }
}

#[derive(Clone)]
pub(crate) struct CopyRecord {
    pub(super) selection: Selection,
    pub(super) serial: u64,
    pub(super) resource: usize,
    pub(super) live_copy: Weak<crate::resource::HostTexture>,
    pub(super) staging: Weak<super::Staging>,
    pub(super) source: (usize, usize),
    pub(super) mapping_epoch: u64,
    pub(super) first_subresource: u32,
    pub(super) subresources: u32,
    pub(super) title_mip: u32,
    pub(super) held_levels: Option<u32>,
    pub(super) tiles_waiting: bool,
}

enum Progress {
    Queued(&'static str),
    Deferred,
    Recorded,
    Submitted(CopyRecord, u64),
    Completed(CopyRecord),
}

impl Progress {
    fn fence_completed(&mut self, completed: u64) -> Option<(u64, u64)> {
        let Self::Submitted(copy, fence) = self else { return None };
        if !crate::host::fence_reached(completed, *fence) {
            return None;
        }
        let result = (*fence, copy.serial);
        *self = Self::Completed(copy.clone());
        Some(result)
    }
}

static ACTIVE_HEAP: AtomicU64 = AtomicU64::new(0);
static ACTIVE: Mutex<Option<(Selection, Progress)>> = Mutex::new(None);
static SOURCE: Mutex<Option<(Selection, SourceWatch)>> = Mutex::new(None);

struct SourceWatch {
    span: (usize, usize),
    overlapping_map_notifications: u64,
}

fn overlaps((start, len): (usize, usize), (other, other_len): (usize, usize)) -> bool {
    len != 0 && other_len != 0 && start < other.saturating_add(other_len) && other < start.saturating_add(len)
}

/// Called while the source's mapping read guard still protects the span.
pub(super) fn watch_source(selected: Selection, span: (usize, usize)) {
    *SOURCE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((selected, SourceWatch { span, overlapping_map_notifications: 0 }));
}

/// Observe existing map/unmap notifications. This acquires no mapping lock.
pub(crate) fn mapping_notified(at: usize, len: usize) {
    if ACTIVE_HEAP.load(Relaxed) != 0
        && let Some((_, source)) = SOURCE.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        && overlaps(source.span, (at, len))
    {
        source.overlapping_map_notifications += 1;
    }
}

thread_local! {
    pub(super) static SELECTED_UPLOAD: Cell<Option<(Selection, usize)>> = const { Cell::new(None) };
}

fn active() -> std::sync::MutexGuard<'static, Option<(Selection, Progress)>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn selection(host: &HostHeap) -> Option<Selection> {
    if ACTIVE_HEAP.load(Relaxed) != host.id {
        return None;
    }
    active().as_ref().and_then(|(selected, progress)| {
        (selected.heap == host.id && matches!(progress, Progress::Queued(_))).then_some(*selected)
    })
}

pub(crate) fn waiting(selected: Option<Selection>, reason: &'static str) {
    if let Some(selected) = selected
        && let Some((current, Progress::Queued(previous))) = active().as_mut()
        && *current == selected
        && *previous != reason
    {
        *previous = reason;
        tracing::warn!(?selected, reason, "texture refresh: waiting");
    }
}

pub(crate) fn requested(selected: Selection, resource: usize, work: impl FnOnce()) {
    let previous = SELECTED_UPLOAD.replace(Some((selected, resource)));
    work();
    SELECTED_UPLOAD.set(previous);
}

pub(super) fn requested_resource(resource: usize) -> Option<Selection> {
    let (selected, expected) = SELECTED_UPLOAD.get()?;
    (resource == expected).then_some(selected)
}

pub(super) fn deferred(selected: Selection) -> Option<Selection> {
    if let Some((current, progress @ Progress::Queued(_))) = active().as_mut()
        && *current == selected
    {
        *progress = Progress::Deferred;
        tracing::warn!(?selected, "texture refresh: deferred to submission prelude");
        return Some(selected);
    }
    None
}

pub(super) fn preparing(selected: Selection) -> bool {
    active().as_ref().is_some_and(|(current, progress)| *current == selected && matches!(progress, Progress::Deferred))
}

pub(super) fn unavailable(selected: Selection, reason: &'static str) {
    if let Some((current, progress @ Progress::Deferred)) = active().as_mut()
        && *current == selected
    {
        *progress = Progress::Queued(reason);
        tracing::warn!(?selected, reason, "texture refresh: selected source was not refreshed");
    }
}

pub(crate) fn recorded(copy: &CopyRecord) {
    if let Some((selected, progress @ Progress::Deferred)) = active().as_mut()
        && *selected == copy.selection
    {
        *progress = Progress::Recorded;
        tracing::warn!(
            ?selected, host_copy = copy.serial, d3d_resource = copy.resource,
            source_address = copy.source.0, source_bytes = copy.source.1,
            source_global_map_epoch = copy.mapping_epoch,
            copy.first_subresource, copy.subresources, copy.title_mip,
            ?copy.held_levels, copy.tiles_waiting,
            "texture refresh: copies recorded in closed prelude"
        );
    }
}

/// Called only after ExecuteCommandLists. The signal can be the group's
/// final signal when there are earlier groups on the same queue.
pub(crate) fn submitted(copies: &[CopyRecord], signal: Option<u64>) {
    let mut ledger = active();
    if let Some((selected, progress @ Progress::Recorded)) = ledger.as_mut()
        && let Some(copy) = copies.iter().find(|c| c.selection == *selected)
    {
        if let Some(fence) = signal {
            let staging_source_verified = copy.staging.upgrade()
                .is_some_and(|staging| staging.selected_epoch() == Some(copy.mapping_epoch));
            *progress = Progress::Submitted(copy.clone(), fence);
            tracing::warn!(?selected, fence, staging_source_verified, "texture refresh: submitted and signalled");
        } else {
            tracing::warn!(?selected, "texture refresh: submitted, fence signal failed");
            finish(&mut ledger);
        }
    }
}

fn finish(ledger: &mut Option<(Selection, Progress)>) {
    *ledger = None;
    ACTIVE_HEAP.store(0, Relaxed);
    *SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn follow(host: &HostHeap, heap: &Heap, frame: u64) {
    if ACTIVE_HEAP.load(Relaxed) == 0 {
        return;
    }
    // Sample heap state outside the ledger lock. Submission records under
    // the queue lock, and no diagnostic reader needs to take it.
    let Some(selected) = active().as_ref().map(|(selected, _)| *selected) else { return };
    let matching_heap = selected.heap == host.id;
    let key = if matching_heap {
        heap.handle(selected.slot).map_or(0, crate::descriptor::host::record_key)
    } else {
        0
    };
    let completed = crate::host::texture_refresh_completed_fence();
    let mut ledger = active();
    let Some((current, progress)) = ledger.as_mut() else { return };
    if *current != selected {
        return;
    }
    if let Progress::Submitted(_, fence) = &*progress
        && let Some(done) = completed
    {
        if done == u64::MAX {
            tracing::warn!(?selected, fence, "texture refresh: device removed before completion could be verified");
            finish(&mut ledger);
            return;
        }
        if let Some((fence, serial)) = progress.fence_completed(done) {
            tracing::warn!(?selected, frame, fence, completed_fence = done, host_copy = serial,
                "texture refresh: GPU copy fence completed");
        }
    }
    let expired = frame > selected.frame + FRAMES;
    if let Progress::Completed(copy) = progress {
        if !matching_heap {
            if expired {
                tracing::warn!(?selected, frame, "texture refresh: selected heap no longer observed after copy completion");
                finish(&mut ledger);
            }
            return;
        }
        // Do not hold the ledger while taking the descriptor stripe. A
        // temporary weak upgrade prevents a recycled COM address from
        // making a prior host copy appear to be the one still published.
        let copy = copy.clone();
        drop(ledger);
        let live_copy = copy.live_copy.upgrade();
        let (published_key, published_resource) = host.texture_refresh_publication(selected.slot);
        let last_key = heap.handle(selected.slot).map_or(0, crate::descriptor::host::record_key);
        let map_epoch_now = crate::watch::changes();
        let overlap_notifications = SOURCE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .filter(|(current, _)| *current == selected)
            .map(|(_, source)| source.overlapping_map_notifications);
        let descriptor_matches = live_copy.is_some() && key == selected.key && last_key == selected.key
            && published_key == selected.key && published_resource == copy.resource;
        if descriptor_matches || expired || last_key != selected.key || live_copy.is_none() {
            tracing::warn!(
                ?selected, frame, host_copy = copy.serial, title_key = last_key, published_key, published_resource,
                descriptor_matches, host_copy_alive = live_copy.is_some(),
                ?overlap_notifications,
                source_global_map_epoch = copy.mapping_epoch, map_epoch_now,
                global_mapping_stable = copy.mapping_epoch == map_epoch_now && map_epoch_now % 2 == 0,
                "texture refresh: CPU descriptor snapshot after copy completion; shader sampling unverified"
            );
            finish(&mut active());
        }
        return;
    }
    if matching_heap && key != selected.key && matches!(progress, Progress::Queued(_)) {
        tracing::warn!(?selected, current_key = key, "texture refresh: selected title view was superseded before upload");
        finish(&mut ledger);
    } else if expired {
        let stage = match progress {
            Progress::Queued(reason) => *reason,
            Progress::Deferred => "prelude not verified (possibly reset or never submitted)",
            Progress::Recorded => "queue signal not verified",
            Progress::Submitted(..) => "fence completion not observed",
            Progress::Completed(..) => unreachable!(),
        };
        tracing::warn!(?selected, frame, stage, "texture refresh: observation window expired");
        finish(&mut ledger);
    }
}

fn parse_selection(marker: &str) -> Option<(u64, u32)> {
    let (heap, slot) = marker.trim().split_once(':')?;
    Some((heap.parse().ok()?, slot.parse().ok()?))
}

pub(crate) fn poll(host: &HostHeap, heap: &Heap, frame: u64, inventory: impl FnOnce(&std::path::Path)) {
    use std::path::PathBuf;
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    static MARKER: Mutex<()> = Mutex::new(());
    let Some(dir) = DIR.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("VICTORY_CAPTURE_DIR")?);
        if !dir.is_absolute() || victory_core::ensure_outside_repo(&dir).is_err() {
            tracing::warn!("texture capture: VICTORY_CAPTURE_DIR must be absolute and outside the repository");
            return None;
        }
        Some(dir)
    }) else { return };
    if !frame.is_multiple_of(30) && ACTIVE_HEAP.load(Relaxed) != host.id {
        return;
    }
    let Ok(_marker) = MARKER.try_lock() else { return };
    follow(host, heap, frame);
    if !frame.is_multiple_of(30) {
        return;
    }
    let go = dir.join("go");
    let Ok(file) = std::fs::File::open(&go) else { return };
    let mut text = String::new();
    let read = file.take(65).read_to_string(&mut text).is_ok();
    let target = parse_selection(&text);
    if read && text.len() <= 64 && target.is_some_and(|(id, _)| id != host.id) {
        return;
    }
    if std::fs::rename(&go, dir.join("go.done")).is_err() {
        return;
    }
    if !read || text.len() > 64 {
        tracing::warn!("texture refresh: invalid marker");
    } else if text.trim().is_empty() {
        inventory(dir);
    } else if let Some((id, slot)) = target {
        if ACTIVE_HEAP.load(Relaxed) != 0 {
            tracing::warn!(heap = id, slot, "texture refresh: an earlier selection is still active");
            return;
        }
        if crate::texture::ahead::on() || crate::texture::no_wait() {
            tracing::warn!("texture refresh: requires VICTORY_UPLOAD_AHEAD=0 and VICTORY_TEXTURE_NO_WAIT=0");
            return;
        }
        let Some(key) = host.texture_refresh_key(heap, slot) else {
            tracing::warn!(heap = id, slot, "texture refresh: selected slot has no placed SRV");
            return;
        };
        let selected = Selection { frame, heap: id, slot, key };
        *active() = Some((selected, Progress::Queued("not reached within the upload budget")));
        ACTIVE_HEAP.store(id, Relaxed);
        host.texture_refresh_due(slot, frame);
        tracing::warn!(?selected, "texture refresh: selected");
    } else {
        tracing::warn!("texture refresh: expected an empty marker or one decimal heap:slot pair");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_selects_exactly_one_heap_slot() {
        assert_eq!(parse_selection("9:42\r\n"), Some((9, 42)));
        for invalid in ["", "42", "9:42 43", "9:42\n9:43", "9:-1", "9:4294967296"] {
            assert_eq!(parse_selection(invalid), None);
        }
    }

    #[test]
    fn adjacent_and_empty_mapping_notifications_do_not_invalidate_source() {
        assert!(overlaps((100, 25), (124, 10)));
        assert!(overlaps((100, 25), (98, 3)));
        assert!(!overlaps((100, 25), (125, 10)));
        assert!(!overlaps((100, 25), (99, 1)));
        assert!(!overlaps((100, 25), (110, 0)));
    }

    #[test]
    fn completion_requires_this_copys_successful_signal_and_real_fence_value() {
        let mut progress = Progress::Recorded;
        assert_eq!(progress.fence_completed(10), None);
        let selection = Selection { frame: 1, heap: 2, slot: 3, key: 4 };
        let copy = CopyRecord {
            selection, serial: 5, resource: 6, live_copy: Weak::new(), staging: Weak::new(), source: (7, 8),
            mapping_epoch: 0, first_subresource: 0, subresources: 1, title_mip: 0, held_levels: None, tiles_waiting: false,
        };
        progress = Progress::Submitted(copy, 10);
        assert_eq!(progress.fence_completed(9), None);
        assert_eq!(progress.fence_completed(u64::MAX), None);
        assert_eq!(progress.fence_completed(10), Some((10, 5)));
        assert_eq!(progress.fence_completed(11), None);
    }
}
