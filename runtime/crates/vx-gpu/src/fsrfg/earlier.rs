//! What AMD's frame generation gets of a frame's depth and motion
//! (`REVIVE_FSR_FG_CAR_GHOSTS`). Ported from Xiaohu (GPL-3.0-or-later); the
//! approach is Darner's (CREDITS.md).
//!
//! With them as they are, the back of a car driving ahead is drawn a second time
//! on the road that has just come out from under it, and its shadow once more
//! behind it. `earlier.hlsl` says why, and what is given instead: a small
//! program of ours writes both anew, on the list that generates, before the
//! library sees them. It needs the frame's picture before this one, of which a
//! copy is kept.
//!
//! For the 3.1 generator (`1`). Its learned one of the RX 9000 goes by the
//! picture more than by these; `all` gives them to it, too, to try. Off unless
//! asked, as it is where it came from, until it was seen in the game: then on
//! for the 3.1 generator by default, or gone.
//!
//! Without an earlier frame (a cut, a change of size) the library gets the
//! title's own, and for good where something of ours cannot be made.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT};

use super::Frame;
use crate::host::transition;
use crate::mvfg::{HISTORY_REST as REST, make_resource, read_format, texture_desc};

const SOURCE: &str = include_str!("earlier.hlsl");
const SWITCH: &str = "REVIVE_FSR_FG_CAR_GHOSTS";

/// Off until it was seen in the game.
const BY_ITSELF: Given = Given::No;

/// To which generator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Given {
    No,
    Analytical,
    All,
}

impl Given {
    fn to(self, learned: bool) -> bool {
        match self {
            Given::No => false,
            Given::Analytical => !learned,
            Given::All => true,
        }
    }
}

/// `REVIVE_FSR_FG_CAR_GHOSTS`: `1`/`on` the 3.1 generator, `all` both, `0`/`off`
/// none; quotes around it are left out; anything else as unset.
fn given_of(value: Option<&str>) -> Given {
    let value = value.unwrap_or_default().trim();
    let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value).trim();
    match value.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Given::Analytical,
        "0" | "off" | "false" | "no" => Given::No,
        "all" => Given::All,
        _ => BY_ITSELF,
    }
}

fn given() -> Given {
    static GIVEN: OnceLock<Given> = OnceLock::new();
    *GIVEN.get_or_init(|| given_of(std::env::var(SWITCH).ok().as_deref()))
}

/// The program's constants, as `earlier.hlsl` has them.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Constants {
    to_earlier: [[f32; 4]; 4],
    render: [u32; 2],
    scale: [f32; 2],
    shown: [u32; 2],
    unused: [u32; 2],
}

const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(CONSTANTS == 24);

/// None: this frame is given as it is. An earlier camera nobody can reckon with
/// is none, and motion of the picture's size is not what the program writes.
fn constants(f: &Frame) -> Option<Constants> {
    let to_earlier = f.to_earlier.filter(|m| !f.reset && !f.vectors_at_output && m.iter().flatten().all(|v| v.is_finite()))?;
    (f.render[0] > 0 && f.render[1] > 0).then_some(Constants {
        to_earlier,
        render: f.render,
        scale: f.vectors_scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 }),
        shown: [0; 2],
        unused: [0; 2],
    })
}

/// Of a list's: depth, motion, the picture and the one before; both that are written.
const PER_LIST: u32 = 6;
/// More lists than can wait for the card at once.
const LISTS: u32 = 64;

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

// SAFETY: D3D12 device objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Pass, String> {
        use windows::core::s;
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 4, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 2, 4)];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let code = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1")).map_err(|e| format!("it did not compile ({e})"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the descriptions point at the live parameters, ranges and code through the calls that read
        // them; the blob's bytes are used before it is dropped; plain heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("its root signature ({e})"))?;
            let pipeline: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("its pipeline ({e})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: LISTS * PER_LIST,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipeline,
            })
        }
    }
}

fn pass(device: &ID3D12Device) -> Result<&'static Pass, String> {
    static PASS: OnceLock<Result<Pass, String>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device)).as_ref().map_err(String::clone)
}

/// The first descriptor of the `PER_LIST` a list of number `count` names.
fn slot_of(count: u32) -> u32 {
    count % LISTS * PER_LIST
}

#[derive(Clone)]
struct Pair {
    written: [ID3D12Resource; 2],
    given: [ID3D12Resource; 2],
}

/// The pictures kept, by size and format, and what the last frame left.
struct Kept {
    pictures: Vec<([u32; 2], DXGI_FORMAT, ID3D12Resource)>,
    /// The place of its picture, and whether that was one without the interface.
    left: Option<(usize, bool)>,
    /// Depth and motion as the program writes them, and the copies the library
    /// is given, by size. It is not given the first: see
    /// [`super::plain_picture`], which is as true of these.
    pairs: Vec<([u32; 2], Pair)>,
}

/// A context's: its textures go with it, when the lists that name them have run.
pub(super) struct Earlier {
    kept: Mutex<Kept>,
    /// Something of ours cannot be made: the title's own from now on.
    broken: AtomicBool,
}

impl Earlier {
    pub(super) const fn new() -> Earlier {
        Earlier {
            kept: Mutex::new(Kept { pictures: Vec::new(), left: None, pairs: Vec::new() }),
            broken: AtomicBool::new(false),
        }
    }

    /// Records the program on `list` and gives what it writes, in the state the
    /// title's own copies are in; none: those are to be given. Nothing past a
    /// load where it is off.
    pub(super) fn given(
        &self,
        list: &ID3D12GraphicsCommandList,
        f: &Frame,
        hudless: Option<&ID3D12Resource>,
        learned: bool,
    ) -> Option<[ID3D12Resource; 2]> {
        if !given().to(learned) || self.broken.load(Relaxed) {
            return None;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        let Some(constants) = constants(f) else {
            kept.left = None;
            return None;
        };
        let bare = hudless.is_some();
        match kept.record(list, f, hudless.unwrap_or(f.picture), bare, constants) {
            Ok(pair) => Some(pair),
            Err(why) => {
                kept.left = None;
                self.broken.store(true, Relaxed);
                tracing::warn!(
                    "FSR frame generation: depth and motion are given as the title has them, cars may leave ghosts on the road: {why}"
                );
                None
            }
        }
    }
}

fn size_of_texture(texture: &ID3D12Resource) -> ([u32; 2], DXGI_FORMAT) {
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    ([desc.Width as u32, desc.Height], desc.Format)
}

impl Kept {
    /// All that can fail comes before the first word on the list.
    fn record(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        f: &Frame,
        picture: &ID3D12Resource,
        bare: bool,
        mut constants: Constants,
    ) -> Result<[ID3D12Resource; 2], String> {
        let device = &crate::host::host().ok_or("no host device")?.device;
        let pass = pass(device)?;
        let (size, _) = size_of_texture(f.depth);
        let pair = match self.pairs.iter().find(|p| p.0 == size) {
            Some((_, pair)) => pair.clone(),
            None => {
                let made = |flags| {
                    let one = |format, what| make_resource(&texture_desc(size, format, flags), REST, what);
                    Ok::<_, String>([
                        one(DXGI_FORMAT_R32_FLOAT, "the earlier depth")?,
                        one(DXGI_FORMAT_R16G16_FLOAT, "its motion")?,
                    ])
                };
                let pair = Pair {
                    written: made(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?,
                    given: made(D3D12_RESOURCE_FLAG_NONE)?,
                };
                self.pairs.push((size, pair.clone()));
                pair
            }
        };
        let (shown, format) = size_of_texture(picture);
        let place = match self.pictures.iter().position(|p| (p.0, p.1) == (shown, format)) {
            Some(place) => place,
            None => {
                let made = make_resource(&texture_desc(shown, format, D3D12_RESOURCE_FLAG_NONE), REST, "the picture before")?;
                self.pictures.push((shown, format, made));
                self.pictures.len() - 1
            }
        };
        let before = &self.pictures[place].2;
        if self.left == Some((place, bare)) {
            constants.shown = shown;
        }

        let slot = slot_of(pass.next.fetch_add(1, Relaxed));
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
        for (at, texture) in [f.depth, f.vectors, picture, before].into_iter().enumerate() {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read_format(size_of_texture(texture).1),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a live texture and a slot of our heap no list on its way names.
            unsafe { device.CreateShaderResourceView(texture, Some(&desc), cpu(at as u32)) };
        }
        for (at, (texture, format)) in pair.written.iter().zip([DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R16G16_FLOAT]).enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            // SAFETY: as above.
            unsafe { device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&desc), cpu(4 + at as u32)) };
        }
        let written = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let (from, into) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: an open list of ours. What is read is in the state of a shader's read outside the pixel stage
        // (`Frame`), as ours are at rest, and is left in it.
        unsafe {
            list.ResourceBarrier(&pair.written.each_ref().map(|t| transition(t, REST, written)));
            list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pipeline);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) });
            list.Dispatch(constants.render[0].div_ceil(8), constants.render[1].div_ceil(8), 1);
            let [made, given] = [&pair.written, &pair.given];
            list.ResourceBarrier(&[
                transition(&made[0], written, from),
                transition(&made[1], written, from),
                transition(&given[0], REST, into),
                transition(&given[1], REST, into),
                transition(picture, REST, from),
                transition(before, REST, into),
            ]);
            list.CopyResource(&given[0], &made[0]);
            list.CopyResource(&given[1], &made[1]);
            list.CopyResource(before, picture);
            list.ResourceBarrier(&[
                transition(&made[0], from, REST),
                transition(&made[1], from, REST),
                transition(&given[0], into, REST),
                transition(&given[1], into, REST),
                transition(picture, from, REST),
                transition(before, into, REST),
            ]);
        }
        self.left = Some((place, bare));
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                render = ?constants.render,
                picture = ?shown,
                without_interface = bare,
                "FSR frame generation: depth and motion are made anew, so that cars leave no ghosts on the road ({SWITCH}; said once)"
            );
        });
        Ok(pair.given)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_the_generator() {
        for (value, want) in [
            (None, BY_ITSELF),
            (Some(""), BY_ITSELF),
            (Some("what"), BY_ITSELF),
            (Some("0"), Given::No),
            (Some("off"), Given::No),
            (Some("\"1\""), Given::Analytical),
            (Some(" On "), Given::Analytical),
            (Some(" ALL "), Given::All),
        ] {
            assert_eq!(given_of(value), want, "{value:?}");
        }
        assert_eq!(BY_ITSELF, Given::No, "off unless asked until it was seen in the game");
        assert!(
            [Given::No, Given::Analytical, Given::All].map(|g| (g.to(false), g.to(true)))
                == [(false, false), (true, false), (true, true)]
        );
    }

    #[test]
    fn each_list_in_flight_names_its_own_views() {
        assert_eq!(slot_of(0), 0);
        assert_eq!(slot_of(1), PER_LIST);
        assert_eq!(slot_of(LISTS - 1), (LISTS - 1) * PER_LIST);
        assert_eq!(slot_of(LISTS), 0, "the ring comes round");
        // The count wraps at a whole round (2^32 is a multiple of `LISTS`).
        assert_eq!(slot_of(u32::MAX), (LISTS - 1) * PER_LIST);
        assert_eq!(slot_of(u32::MAX.wrapping_add(1)), 0);
        assert!((0..LISTS * 3).all(|n| slot_of(n) + PER_LIST <= LISTS * PER_LIST));
    }

    #[test]
    fn the_program_compiles_for_every_card() {
        use windows::core::s;
        assert!(crate::host::compile(SOURCE, s!("main"), s!("cs_5_1")).expect("it compiles").len() > 64);
    }
}
