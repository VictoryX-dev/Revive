//! Bounded, metadata-only observations of the title's denoising inputs.

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

use victory_shader::{ResourceType, RootType, UsedResource};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_UAV_DIMENSION_TEXTURE2D,
};

use crate::{
    ambient::Role,
    descriptor::{
        ObservedMemory, View,
        host::{ObservedPlacedBuffer, observed_placed_buffer},
    },
    host::HostList,
};

const DISPATCHES_PER_PASS: u32 = 8;
const BINDINGS_PER_DISPATCH: usize = 64;
const WRITER_DISPATCHES: u32 = 8192;
const WRITES_PER_DISPATCH: usize = 16;
const PLACED_WRITES_PER_DISPATCH: usize = 8;
const TRACKED_OBJECTS: usize = 4096;
const TRACKED_PLACED_RANGES: usize = 256;
const RESOLVE_ENQUEUES: u32 = 32;
const FOCUSED_SHADERS: usize = 8;
const FOCUSED_ENQUEUES: u32 = 64;
static RESOLVES: AtomicU32 = AtomicU32::new(0);
static CACHES: AtomicU32 = AtomicU32::new(0);
static WRITERS: AtomicU32 = AtomicU32::new(0);
static FOCUS_STARTED: AtomicBool = AtomicBool::new(false);

/// An exact match uses the title object, its backing identity and the same
/// texture subresource or explicit buffer byte range. View format changes
/// can legally reinterpret the same bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ObjectSlice {
    object: usize,
    backing: usize,
    region: Region,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Region {
    Texture {
        shape: [u32; 4],
        mip: u32,
        plane: u32,
    },
    Buffer {
        offset: u64,
        length: u64,
    },
}

impl ObjectSlice {
    fn of(view: &View, memory: &ObservedMemory) -> Option<Self> {
        if let &ObservedMemory::Buffer {
            backing,
            offset,
            length,
        } = memory
        {
            let object = match view {
                View::Shader(object, _) | View::Unordered(object, ..) => *object,
                _ => return None,
            };
            return Some(Self {
                object,
                backing,
                region: Region::Buffer { offset, length },
            });
        }
        let &ObservedMemory::Texture { backing, desc } = memory else {
            return None;
        };
        let (object, mip, plane) = match view {
            View::Shader(object, Some(desc))
                if desc[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32 && desc[5] == 1 =>
            {
                (*object, desc[4], desc[6])
            }
            View::Unordered(object, _, Some(desc))
                if desc[1] == D3D12_UAV_DIMENSION_TEXTURE2D.0 as u32 =>
            {
                (*object, desc[2], desc[3])
            }
            _ => return None,
        };
        Some(Self {
            object,
            backing,
            region: Region::Texture {
                shape: desc.shape(),
                mip,
                plane,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Slice {
    Object(ObjectSlice),
    PlacedBuffer(ObservedPlacedBuffer),
}

impl Slice {
    fn of(view: &View, memory: Option<&ObservedMemory>, kind: ResourceType) -> Option<Self> {
        match view {
            View::Placed(false, ..) if kind == ResourceType::Srv => {
                observed_placed_buffer(view).map(Self::PlacedBuffer)
            }
            View::Placed(true, ..) if kind == ResourceType::Uav => {
                observed_placed_buffer(view).map(Self::PlacedBuffer)
            }
            _ => ObjectSlice::of(view, memory?).map(Self::Object),
        }
    }
}

struct Input {
    slot: u8,
    dwords: u32,
    image: Slice,
}

struct Output {
    slot: u8,
    dwords: u32,
    image: Slice,
}

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Dispatch([u32; 3]),
    ExecuteIndirect { max_count: u32 },
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch(groups) => f.debug_tuple("Dispatch").field(groups).finish(),
            Self::ExecuteIndirect { max_count } => f
                .debug_struct("ExecuteIndirect")
                .field("max_count", max_count)
                .finish(),
        }
    }
}

struct Dispatch {
    shader: Arc<str>,
    command: Command,
    resolve_sample: Option<u32>,
    focus_sample: Option<u32>,
    reads: Vec<Input>,
    writes: Vec<Output>,
}

/// Kept with the CPU recording until reset, including when submitted again.
#[derive(Default)]
pub(crate) struct ListTrace(OnceLock<Mutex<Vec<Dispatch>>>);

impl ListTrace {
    pub(crate) fn reset(&self) {
        if let Some(events) = self.0.get() {
            events.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    fn push(&self, event: Dispatch) {
        self.0
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event);
    }
}

#[derive(Clone, Copy, Debug)]
struct Order {
    batch_first_fence: u64,
    list_index: usize,
    dispatch_index: usize,
}

struct Writer {
    shader: Arc<str>,
    command: Command,
    slot: u8,
    dwords: u32,
    order: Order,
}

#[derive(Default)]
struct OrderedTrace {
    object_writers: HashMap<Slice, Writer>,
    placed_writers: HashMap<Slice, Writer>,
}

impl OrderedTrace {
    fn begin_list(&mut self) {
        // Placed descriptors lack lifetime identity. Limit guest address
        // comparisons to the observed commands of one list execution.
        self.placed_writers.clear();
    }

    fn observe(&mut self, event: &Dispatch, order: Order, mut edge: impl FnMut(&Input, &Writer)) {
        for input in &event.reads {
            let writers = match input.image {
                Slice::Object(_) => &self.object_writers,
                Slice::PlacedBuffer(_) => &self.placed_writers,
            };
            if let Some(source) = writers.get(&input.image) {
                edge(input, source);
            }
        }
        for &Output {
            slot,
            dwords,
            image,
        } in &event.writes
        {
            let (writers, limit) = match image {
                Slice::Object(_) => (&mut self.object_writers, TRACKED_OBJECTS),
                Slice::PlacedBuffer(range) => {
                    // An observed partial or aliased write can change the
                    // earlier bytes. It cannot establish a full-range writer.
                    self.placed_writers.retain(|slice, _| {
                        !matches!(slice, Slice::PlacedBuffer(previous) if previous.overlaps(range))
                    });
                    // Descriptor order also cannot order aliases within
                    // this dispatch.
                    if event.writes.iter().any(|other| {
                        matches!(other.image, Slice::PlacedBuffer(alias) if alias != range && alias.overlaps(range))
                    }) {
                        continue;
                    }
                    (&mut self.placed_writers, TRACKED_PLACED_RANGES)
                }
            };
            if writers.len() < limit || writers.contains_key(&image) {
                writers.insert(
                    image,
                    Writer {
                        shader: event.shader.clone(),
                        command: event.command,
                        slot,
                        dwords,
                        order,
                    },
                );
            }
        }
    }
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_RR_TRACE"))
}

fn claim(samples: &AtomicU32, limit: u32) -> Option<u32> {
    samples
        .fetch_update(Relaxed, Relaxed, |count| (count < limit).then(|| count + 1))
        .ok()
        .map(|count| count + 1)
}

fn parse_focused_shaders(hashes: &str) -> HashMap<String, AtomicU32> {
    let mut targets = HashMap::new();
    for hash in hashes.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            targets
                .entry(hash.to_ascii_lowercase())
                .or_insert_with(AtomicU32::default);
            if targets.len() == FOCUSED_SHADERS {
                break;
            }
        }
    }
    targets
}

fn focused_shaders() -> &'static HashMap<String, AtomicU32> {
    static FOCUS: OnceLock<HashMap<String, AtomicU32>> = OnceLock::new();
    FOCUS.get_or_init(|| {
        parse_focused_shaders(&std::env::var("VICTORY_RR_TRACE_SHADERS").unwrap_or_default())
    })
}

/// Describe a successful recording; the list may run after this observation.
/// `table_handle` only resolves CPU descriptor records already known to the
/// translator. Nothing reads a resource's contents or changes its states.
pub(crate) fn record(
    role: Option<Role>,
    shader: &str,
    list: &HostList,
    command: Command,
    used: &[UsedResource],
    table_handle: impl Fn(u8, u32) -> Option<u64>,
) {
    if !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    let focus = focused_shaders();
    let watch_writers = (1..DISPATCHES_PER_PASS).contains(&RESOLVES.load(Relaxed))
        || (FOCUS_STARTED.load(Relaxed)
            && focus
                .values()
                .any(|samples| samples.load(Relaxed) < DISPATCHES_PER_PASS));
    let known = match role {
        Some(Role::Resolve) => claim(&RESOLVES, DISPATCHES_PER_PASS)
            .map(|sample| ("CS_ScreenProbes_TemporalResolve", sample)),
        Some(Role::Radiance) => claim(&CACHES, DISPATCHES_PER_PASS)
            .map(|sample| ("CS_CacheScreenSpaceRadiance", sample)),
        _ => None,
    };
    let resolve_sample = known
        .filter(|_| role == Some(Role::Resolve))
        .map(|(_, sample)| sample);
    let focus_sample = focus
        .get(shader)
        .and_then(|samples| claim(samples, DISPATCHES_PER_PASS));
    if focus_sample.is_some() {
        FOCUS_STARTED.store(true, Relaxed);
    }
    let known = known.or_else(|| focus_sample.map(|sample| ("selected shader", sample)));
    if known.is_none()
        && !(watch_writers
            && used
                .iter()
                .take(BINDINGS_PER_DISPATCH)
                .any(|binding| binding.kind == ResourceType::Uav)
            && claim(&WRITERS, WRITER_DISPATCHES).is_some())
    {
        return;
    }
    let list_id = std::ptr::from_ref(list) as usize;
    if let Some((name, sample)) = known {
        tracing::info!(
            pass = name,
            shader,
            sample,
            list = format_args!("{list_id:#x}"),
            presented = crate::queue::presented(),
            ?command,
            declared_bindings = used.len(),
            "ray regeneration pass recording"
        );
    }
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let (mut object_writes, mut placed_writes) = (0, 0);
    for binding in used.iter().take(BINDINGS_PER_DISPATCH) {
        if known.is_none()
            && (binding.kind != ResourceType::Uav
                || (object_writes == WRITES_PER_DISPATCH
                    && placed_writes == PLACED_WRITES_PER_DISPATCH))
        {
            continue;
        }
        let descriptor = (binding.root == RootType::Table)
            .then(|| table_handle(binding.slot, binding.table_offset_dwords))
            .flatten();
        let (view, memory) = match descriptor.and_then(crate::descriptor::observed_view) {
            Some((view, memory)) => (Some(view), memory),
            None => (None, None),
        };
        if let Some(image) = view
            .as_ref()
            .and_then(|view| Slice::of(view, memory.as_ref(), binding.kind))
        {
            if binding.kind == ResourceType::Srv
                && (resolve_sample.is_some() || focus_sample.is_some())
            {
                reads.push(Input {
                    slot: binding.slot,
                    dwords: binding.table_offset_dwords,
                    image,
                });
            }
            if binding.kind == ResourceType::Uav {
                let (count, limit) = match image {
                    Slice::Object(_) => (&mut object_writes, WRITES_PER_DISPATCH),
                    Slice::PlacedBuffer(_) => (&mut placed_writes, PLACED_WRITES_PER_DISPATCH),
                };
                if *count < limit && !writes.iter().any(|output: &Output| output.image == image) {
                    *count += 1;
                    writes.push(Output {
                        slot: binding.slot,
                        dwords: binding.table_offset_dwords,
                        image,
                    });
                }
            }
        }
        if let Some((name, sample)) = known {
            tracing::info!(
                pass = name,
                shader,
                sample,
                list = format_args!("{list_id:#x}"),
                ?descriptor,
                ?binding,
                ?view,
                ?memory,
                "ray regeneration pass binding metadata"
            );
        }
    }
    if resolve_sample.is_some() || focus_sample.is_some() || !writes.is_empty() {
        list.rr_trace.push(Dispatch {
            shader: Arc::from(shader),
            command,
            resolve_sample,
            focus_sample,
            reads,
            writes,
        });
    }
}

/// Observe list order under the host's serialized submission lock, just
/// before enqueue. This is neither GPU completion nor proof of a UAV store.
pub(crate) fn submitting(runs: &[&HostList], batch_first_fence: u64) {
    static ENQUEUED: AtomicU32 = AtomicU32::new(0);
    static FOCUS_ENQUEUED: AtomicU32 = AtomicU32::new(0);
    if !enabled()
        || (ENQUEUED.load(Relaxed) >= RESOLVE_ENQUEUES
            && (focused_shaders().is_empty() || FOCUS_ENQUEUED.load(Relaxed) >= FOCUSED_ENQUEUES))
        || !runs.iter().any(|list| list.rr_trace.0.get().is_some())
    {
        return;
    }
    static TRACE: OnceLock<Mutex<OrderedTrace>> = OnceLock::new();
    let mut trace = TRACE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (list_index, list) in runs.iter().enumerate() {
        let Some(events) = list.rr_trace.0.get() else {
            continue;
        };
        trace.begin_list();
        let events = events.lock().unwrap_or_else(|e| e.into_inner());
        for (dispatch_index, event) in events.iter().enumerate() {
            let resolve = event
                .resolve_sample
                .filter(|_| claim(&ENQUEUED, RESOLVE_ENQUEUES).is_some());
            let focus = event
                .focus_sample
                .filter(|_| claim(&FOCUS_ENQUEUED, FOCUSED_ENQUEUES).is_some());
            let order = Order {
                batch_first_fence,
                list_index,
                dispatch_index,
            };
            let mut matches = 0;
            let mut placed_matches = 0;
            trace.observe(event, order, |input, source| {
                if resolve.is_none() && focus.is_none() {
                    return;
                }
                let message = match input.image {
                    Slice::Object(_) => {
                        matches += 1;
                        "ray regeneration same-range UAV candidate"
                    }
                    Slice::PlacedBuffer(_) => {
                        placed_matches += 1;
                        "ray regeneration same-list placed-buffer guest-range candidate"
                    }
                };
                tracing::info!(
                    consumer = &*event.shader, sample = resolve.or(focus),
                    consumer_command = ?event.command,
                    order = ?(order.batch_first_fence, order.list_index, order.dispatch_index),
                    producer_candidate = &*source.shader,
                    producer_command = ?source.command,
                    producer_slot = source.slot, producer_table_offset_dwords = source.dwords,
                    producer_order = ?(source.order.batch_first_fence, source.order.list_index, source.order.dispatch_index),
                    slot = input.slot, table_offset_dwords = input.dwords,
                    image = ?input.image, "{message}"
                );
            });
            let placed_inputs = event
                .reads
                .iter()
                .filter(|input| matches!(input.image, Slice::PlacedBuffer(_)))
                .count();
            let typed_inputs = event.reads.len() - placed_inputs;
            if let Some(sample) = resolve {
                tracing::info!(
                    sample,
                    batch_first_fence,
                    list_index,
                    dispatch_index,
                    matched = matches,
                    typed_inputs,
                    placed_matches,
                    placed_inputs,
                    "ray regeneration resolve enqueue"
                );
            }
            if let Some(sample) = focus {
                tracing::info!(
                    shader = &*event.shader, sample,
                    command = ?event.command,
                    batch_first_fence, list_index, dispatch_index,
                    matched = matches, typed_inputs, placed_matches, placed_inputs,
                    "ray regeneration selected shader enqueue"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_observations_stop_at_the_sample_limit() {
        let samples = AtomicU32::new(0);
        for sample in 1..=DISPATCHES_PER_PASS {
            assert_eq!(claim(&samples, DISPATCHES_PER_PASS), Some(sample));
        }
        assert_eq!(claim(&samples, DISPATCHES_PER_PASS), None);
        assert_eq!(samples.load(Relaxed), DISPATCHES_PER_PASS);
    }

    #[test]
    fn focused_hashes_are_valid_deduplicated_and_bounded() {
        let mut input = String::from("bad f0c91b4D2578F5BF,f0c91b4d2578f5bf\n");
        for hash in 0..16 {
            input.push_str(&format!("{hash:016x} "));
        }
        let hashes = parse_focused_shaders(&input);
        assert_eq!(hashes.len(), FOCUSED_SHADERS);
        assert!(hashes.contains_key("f0c91b4d2578f5bf"));
        assert!(!hashes.contains_key("bad"));
    }

    #[test]
    fn an_observed_write_matches_later_reads_of_the_exact_slice_only() {
        let image = ObjectSlice {
            object: 1,
            backing: 2,
            region: Region::Texture {
                shape: [64, 64, 26, 1],
                mip: 0,
                plane: 0,
            },
        };
        let event = Dispatch {
            shader: Arc::from("candidate"),
            command: Command::Dispatch([1, 1, 1]),
            resolve_sample: Some(1),
            focus_sample: None,
            reads: vec![
                Input {
                    slot: 0,
                    dwords: 4,
                    image: Slice::Object(image),
                },
                Input {
                    slot: 0,
                    dwords: 8,
                    image: Slice::Object(ObjectSlice {
                        region: Region::Texture {
                            shape: [64, 64, 26, 1],
                            mip: 0,
                            plane: 1,
                        },
                        ..image
                    }),
                },
                Input {
                    slot: 0,
                    dwords: 12,
                    image: Slice::Object(ObjectSlice { object: 3, ..image }),
                },
            ],
            writes: vec![Output {
                slot: 1,
                dwords: 24,
                image: Slice::Object(image),
            }],
        };
        let mut trace = OrderedTrace::default();
        let order = Order {
            batch_first_fence: 9,
            list_index: 2,
            dispatch_index: 0,
        };
        trace.observe(&event, order, |_, _| {
            panic!("read cannot pair with its own later declaration")
        });
        let mut found = Vec::new();
        trace.observe(
            &event,
            Order {
                batch_first_fence: 10,
                ..order
            },
            |input, source| {
                found.push((
                    input.dwords,
                    source.slot,
                    source.dwords,
                    source.order.batch_first_fence,
                ));
            },
        );
        assert_eq!(found, [(4, 1, 24, 9)]);
    }

    #[test]
    fn placed_buffer_matches_require_a_same_list_and_exact_declared_range() {
        let make = |unordered, extent, first, count| {
            let mut resource = [0; 14];
            resource[0] = 1;
            resource[4] = extent;
            let mut words = [0; 16];
            words[..10].copy_from_slice(&if unordered {
                [0, 1, first, 0, count, 16, 0, 0, 0, 0]
            } else {
                [0, 1, 0, 0, first, 0, count, 16, 0, 0]
            });
            words[10] = 0x2000;
            View::Placed(unordered, resource, words)
        };
        let write_view = make(true, 128, 2, 4);
        assert_eq!(Slice::of(&write_view, None, ResourceType::Srv), None);
        let placed = |view| Slice::of(&view, None, ResourceType::Srv).unwrap();
        let exact = placed(make(false, 128, 2, 4));
        let wrong_extent = placed(make(false, 96, 2, 4));
        let overlapping = placed(make(false, 128, 3, 3));
        let object = Slice::Object(ObjectSlice {
            object: 1,
            backing: 0x2000,
            region: Region::Buffer { offset: 32, length: 64 },
        });
        let mut event = Dispatch {
            shader: Arc::from("producer"),
            command: Command::Dispatch([1, 1, 1]),
            resolve_sample: None,
            focus_sample: None,
            reads: Vec::new(),
            writes: vec![Output {
                slot: 1,
                dwords: 40,
                image: Slice::of(&write_view, None, ResourceType::Uav).unwrap(),
            }],
        };
        let mut trace = OrderedTrace::default();
        let order = Order {
            batch_first_fence: 9,
            list_index: 2,
            dispatch_index: 0,
        };
        trace.begin_list();
        trace.observe(&event, order, |_, _| panic!("producer declares no SRV"));
        event.writes.clear();
        for (dwords, image) in [exact, wrong_extent, overlapping, object].into_iter().enumerate() {
            event.reads.push(Input { slot: 0, dwords: dwords as u32, image });
        }
        let mut found = Vec::new();
        trace.observe(&event, Order { dispatch_index: 1, ..order }, |input, source| {
            found.push((input.dwords, source.dwords));
        });
        assert_eq!(found, [(0, 40)]);
        event.writes.push(Output {
            slot: 1,
            dwords: 60,
            image: Slice::of(&make(true, 128, 3, 3), None, ResourceType::Uav).unwrap(),
        });
        trace.observe(&event, Order { dispatch_index: 2, ..order }, |_, _| {});
        event.writes.clear();
        found.clear();
        trace.observe(&event, Order { dispatch_index: 3, ..order }, |input, source| {
            found.push((input.dwords, source.dwords));
        });
        assert_eq!(found, [(2, 60)]);
        event.writes.extend([
            Output { slot: 1, dwords: 40, image: exact },
            Output { slot: 1, dwords: 60, image: overlapping },
        ]);
        trace.observe(&event, Order { dispatch_index: 4, ..order }, |_, _| {});
        event.writes.clear();
        trace.observe(&event, Order { dispatch_index: 5, ..order }, |_, _| {
            panic!("descriptor order cannot order overlapping writes within one dispatch")
        });
        event.writes.push(Output { slot: 1, dwords: 40, image: exact });
        trace.observe(&event, Order { dispatch_index: 6, ..order }, |_, _| {});
        event.writes.clear();
        trace.begin_list();
        trace.observe(&event, Order { list_index: 3, ..order }, |_, _| {
            panic!("placed descriptors cannot establish continuity across lists")
        });
    }
}
