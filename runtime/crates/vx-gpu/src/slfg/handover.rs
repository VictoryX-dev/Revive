//! What a frame is given to Streamline with at its present, on a list of ours
//! right before it: its depth and motion vectors, its picture before the
//! interface went over it, and how much of each pixel the interface covers.
//!
//! Each is tagged on that list as valid there and then, so Streamline takes its
//! own copy at a point where the contents are this frame's for certain. With the
//! picture without the interface and the cover of it, DLSS-G moves the scene and
//! leaves the interface and the layer's own panels where they are.
//!
//! [`Recovery`] says when frame generation has to start afresh: after the window
//! was out of focus, and when it shows nothing for a second though it is on.
//!
//! Ported from Tequila 1.1.0 (`dlssfg.rs` `streamline_frame`, `slfg.rs`), whose
//! parts come from VODKA and larp-more-better (all GPL-3.0-or-later). Streamline's
//! frame generation runs on NVIDIA cards only, and so does all of this.

use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;

use super::abi;
use crate::dlssfg::{ForStreamline, Over};
use crate::host::{Host, transition};

/// The frame about to be presented.
pub(crate) struct Presented<'a> {
    pub host: &'a Host,
    pub swap_chain: &'a IDXGISwapChain3,
    /// The title's picture, and the planes it has laid over it.
    pub shown: &'a crate::resource::HostTexture,
    pub over: &'a [Over<'a>],
    /// The back buffer's size and format.
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    /// The picture is copied into the back buffer as it is, not drawn.
    pub whole: bool,
}

/// The state our textures here are in between lists: one a compute queue can
/// take them out of.
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
);

/// A render target of ours of the back buffer's size.
type Kept = Option<(ID3D12Resource, [u32; 2], DXGI_FORMAT)>;

struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

pub(super) struct Handover {
    fence: ID3D12Fence,
    sent: u64,
    lists: Vec<OwnList>,
    hudless: Kept,
    cover: Kept,
    /// What lists of ours read, each until the fence has passed its value.
    held: Vec<(u64, Box<dyn std::any::Any + Send>)>,
}

/// What a frame was given with.
#[derive(Clone, Copy, Default)]
pub(super) struct Given {
    pub tagged: bool,
    pub hudless: bool,
    pub cover: bool,
}

fn target(kept: &mut Kept, size: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    if let Some((texture, s, f)) = kept.as_ref()
        && (*s, *f) == (size, format)
    {
        return Some(texture.clone());
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let made = crate::dlssfg::texture(&desc, REST)?;
    // (Lists in flight may still read the one before.)
    if let Some((old, ..)) = kept.replace((made.clone(), size, format)) {
        crate::host::retire(old);
    }
    Some(made)
}

impl Handover {
    pub(super) fn new(host: &Host) -> Option<Handover> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .inspect_err(|e| tracing::warn!(error = %e, "Streamline: no fence for the frame generation's inputs"))
            .ok()?;
        Some(Handover {
            fence,
            sent: 0,
            lists: Vec::new(),
            hudless: None,
            cover: None,
            held: Vec::new(),
        })
    }

    /// The swap chain's buffers are made again: the interface's cover is given
    /// again only once there is an interface.
    pub(super) fn resizing(&mut self) {
        for (old, ..) in [self.hudless.take(), self.cover.take()]
            .into_iter()
            .flatten()
        {
            crate::host::retire(old);
        }
    }

    /// A closed list of ours whose last run has finished: its place.
    fn list(&mut self, host: &Host) -> Option<usize> {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.held.retain(|(value, _)| *value > finished);
        if let Some(i) = self.lists.iter().position(|l| l.sent <= finished) {
            return Some(i);
        }
        // SAFETY: plain object creation.
        let made = unsafe {
            (|| -> windows::core::Result<OwnList> {
                let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
                let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind)?;
                let list: ID3D12GraphicsCommandList =
                    host.device.CreateCommandList(0, kind, &allocator, None)?;
                list.Close()?;
                Ok(OwnList {
                    allocator,
                    list,
                    sent: 0,
                })
            })()
        };
        match made {
            Ok(list) => self.lists.push(list),
            Err(e) => {
                tracing::warn!(error = %e, "Streamline: no list for the frame generation's inputs");
                return None;
            }
        }
        Some(self.lists.len() - 1)
    }

    /// Records and runs the list that gives `frame`'s inputs to Streamline.
    /// `before`: the title's picture from in front of the interface it drew
    /// into it, where it has no plane for that (`crate::hudless`).
    /// `tag` is called with the open list and the tags.
    pub(super) fn give(
        &mut self,
        now: &Presented,
        frame: &ForStreamline,
        before: Option<ID3D12Resource>,
        tag: impl FnOnce(&ID3D12GraphicsCommandList, &[abi::ResourceTag]) -> bool,
    ) -> Given {
        let Some(at) = self.list(now.host) else {
            return Given::default();
        };
        let before = before.filter(|t| {
            // SAFETY: a live texture of ours.
            let desc = unsafe { t.GetDesc() };
            now.over.is_empty()
                && now.whole
                && desc.Width == u64::from(now.size[0])
                && desc.Height == now.size[1]
        });
        let hudless = target(&mut self.hudless, now.size, now.format);
        // Once there is a cover it is given with every frame, empty for one
        // without an interface: DLSS-G would be made anew at each change.
        let apart = !now.over.is_empty() || self.cover.is_some();
        let cover = (hudless.is_some() && apart)
            .then(|| target(&mut self.cover, now.size, DXGI_FORMAT_R8_UNORM))
            .flatten();
        let OwnList {
            allocator, list, ..
        } = &self.lists[at];
        // SAFETY: a list of ours that has run and its allocator.
        let open = unsafe {
            allocator
                .Reset()
                .and_then(|()| list.Reset(&*allocator, None))
        };
        if let Err(e) = open {
            tracing::warn!(error = %e, "Streamline: the list for the frame generation's inputs did not open");
            return Given::default();
        }
        let list = list.clone();
        let mut panels = Vec::new();
        // SAFETY: an open list of ours; the title's textures read where their
        // layout allows it or bracketed to where it does; ours in their states
        // of rest, left in them.
        unsafe {
            if let Some(kept) = &hudless {
                scene(now, &list, kept, before.as_ref());
            }
            if let Some(cover) = &cover {
                panels = covered(now, &list, cover);
            }
        }
        let input = crate::dlssfg::INPUT_REST.0 as u32;
        let mut depth = abi::Resource::texture(raw(&frame.depth), input);
        let mut vectors = abi::Resource::texture(raw(&frame.vectors), input);
        let mut picture = hudless
            .as_ref()
            .map(|t| abi::Resource::texture(raw(t), REST.0 as u32));
        let mut alpha = cover
            .as_ref()
            .map(|t| abi::Resource::texture(raw(t), REST.0 as u32));
        let now_valid = abi::ONLY_VALID_NOW;
        let mut tags = smallvec::SmallVec::<[abi::ResourceTag; 4]>::new();
        tags.push(abi::ResourceTag::new(
            &mut depth,
            abi::BUFFER_DEPTH,
            now_valid,
            abi::Extent::sized(frame.render),
        ));
        tags.push(abi::ResourceTag::new(
            &mut vectors,
            abi::BUFFER_MOTION_VECTORS,
            now_valid,
            abi::Extent::sized(frame.vectors_size),
        ));
        if let Some(r) = picture.as_mut() {
            tags.push(abi::ResourceTag::new(
                r,
                abi::BUFFER_HUDLESS_COLOR,
                now_valid,
                abi::Extent::sized(now.size),
            ));
        }
        if let Some(r) = alpha.as_mut() {
            tags.push(abi::ResourceTag::new(
                r,
                abi::BUFFER_UI_ALPHA,
                now_valid,
                abi::Extent::sized(now.size),
            ));
        }
        let tagged = tag(&list, &tags);
        // SAFETY: the open list.
        if let Err(e) = unsafe { list.Close() } {
            tracing::warn!(error = %e, "Streamline: the list for the frame generation's inputs did not close");
            return Given::default();
        }
        let value = self.sent + 1;
        if let Err(e) = now.host.run_own(&list, &self.fence, value) {
            tracing::warn!(error = %e, "Streamline: the list for the frame generation's inputs did not run");
            return Given::default();
        }
        self.sent = value;
        self.lists[at].sent = value;
        let given = Given {
            tagged,
            hudless: hudless.is_some(),
            cover: cover.is_some(),
        };
        self.held.push((
            value,
            Box::new((
                frame.keep.clone(),
                before,
                hudless,
                cover,
                panels,
                now.shown.texture.clone(),
            )),
        ));
        given
    }
}

fn raw(texture: &ID3D12Resource) -> *mut std::ffi::c_void {
    windows::core::Interface::as_raw(texture)
}

/// The title's picture into `kept`, as it goes into the back buffer, without
/// the planes over it; `before`, the copy of it from in front of its own
/// interface, in its place where there is one.
///
/// # Safety
/// `list` is an open list of ours and `kept` in its state of rest in it.
unsafe fn scene(
    now: &Presented,
    list: &ID3D12GraphicsCommandList,
    kept: &ID3D12Resource,
    before: Option<&ID3D12Resource>,
) {
    // SAFETY: the caller's list and textures.
    unsafe {
        if let Some(before) = before {
            let (written, read) = (
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            list.ResourceBarrier(&[
                transition(before, written, read),
                transition(kept, REST, written),
            ]);
            list.CopyResource(kept, before);
            list.ResourceBarrier(&[
                transition(before, read, written),
                transition(kept, written, REST),
            ]);
            return;
        }
        let (access, state) = if now.whole {
            (
                crate::barriers::ACCESS_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )
        } else {
            (
                crate::barriers::ACCESS_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )
        };
        let (read, unread) = crate::barriers::bracket(now.shown, access);
        crate::barriers::record_textures(list, &read);
        list.ResourceBarrier(&[transition(kept, REST, state)]);
        if now.whole {
            list.CopyResource(kept, &now.shown.texture);
        } else {
            let picture = &now.shown.texture;
            crate::planes::record(
                now.host,
                list,
                kept,
                now.size,
                now.format,
                picture,
                now.format,
                crate::planes::Layer::Scene,
            );
        }
        list.ResourceBarrier(&[transition(kept, state, REST)]);
        crate::barriers::record_textures(list, &unread);
    }
}

/// How much the title's planes hide of each pixel, then the layer's own panels,
/// into `cover`. Returns the buffers read for those.
///
/// # Safety
/// As for [`scene`].
unsafe fn covered(
    now: &Presented,
    list: &ID3D12GraphicsCommandList,
    cover: &ID3D12Resource,
) -> Vec<ID3D12Resource> {
    let (mut read, mut unread) = (Vec::new(), Vec::new());
    for (plane, _) in now.over {
        let (there, back) =
            crate::barriers::bracket(plane, crate::barriers::ACCESS_SHADER_RESOURCE);
        read.extend(there);
        unread.extend(back);
    }
    let view = now.host.rtv(0, Some(cover), None);
    crate::barriers::record_textures(list, &read);
    // SAFETY: the caller's list and texture, and a view of that texture.
    let panels = unsafe {
        list.ResourceBarrier(&[transition(cover, REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
        list.ClearRenderTargetView(view, &[0.0; 4], None);
        for (plane, viewed) in now.over {
            crate::planes::record_cover(now.host, list, cover, now.size, &plane.texture, *viewed);
        }
        // (The panels take it in a copy's state, as they do the back buffer.)
        list.ResourceBarrier(&[transition(
            cover,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        let panels = crate::overlay::record_cover(now.host, list, cover, now.size);
        list.ResourceBarrier(&[transition(cover, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
        panels
    };
    crate::barriers::record_textures(list, &unread);
    panels
}

/// Tagged presents that DLSS-G stays off for after an untagged one, so that
/// frames which come with and without inputs in turn (a cutscene, an interface)
/// do not switch it at every present.
pub(super) const AFTER_UNTAGGED: u32 = 2;

/// A tagged present while `wait` are left: whether DLSS-G stays off for it, and
/// what is left after it.
pub(super) const fn waits(wait: u32) -> (bool, u32) {
    if wait == 0 {
        (false, 0)
    } else {
        (true, wait - 1)
    }
}

/// Presents in a row that show no generated frame, before it is switched again.
const STALL_FRAMES: u32 = 60;
const COOLDOWN: Duration = Duration::from_secs(2);
const MOST_TRIES: u32 = 3;
/// After so many tries without effect, how long before more.
const REST_AFTER_TRIES: Duration = Duration::from_secs(15);

/// When DLSS-G is switched off and on again.
#[derive(Default)]
pub(super) struct Recovery {
    unfocused: bool,
    pending: bool,
    stalls: u32,
    tries: u32,
    last: Option<Instant>,
}

impl Recovery {
    /// Looked at at every present, before anything else. True from when the
    /// focus is back until [`Self::rearmed`], over any untagged presents.
    pub(super) fn focus(&mut self, focused: bool) -> bool {
        if !focused {
            self.stalls = 0;
        } else if self.unfocused {
            self.pending = true;
            self.tries = 0;
            self.last = None;
        }
        self.unfocused = !focused;
        focused && self.pending
    }

    pub(super) fn rearmed(&mut self, now: Instant) {
        self.pending = false;
        self.stalls = 0;
        self.last = Some(now);
    }

    pub(super) fn pause(&mut self) {
        self.stalls = 0;
    }

    /// `shown` frames were shown for the last present with DLSS-G on, its status
    /// `status` (0: fine): whether it is stuck.
    pub(super) fn stuck(&mut self, shown: u32, status: u32, now: Instant) -> bool {
        if self.unfocused || self.pending {
            self.stalls = 0;
            return false;
        }
        if shown > 1 {
            self.stalls = 0;
            self.tries = 0;
            return false;
        }
        let since = |at: Instant| now.saturating_duration_since(at);
        if self.tries >= MOST_TRIES {
            if self.last.is_some_and(|at| since(at) < REST_AFTER_TRIES) {
                return false;
            }
            self.tries = 0;
        }
        if status != 0 {
            self.stalls = 0;
            return false;
        }
        self.stalls = self.stalls.saturating_add(1);
        if self.stalls >= STALL_FRAMES && self.last.is_none_or(|at| since(at) >= COOLDOWN) {
            self.tries += 1;
            self.rearmed(now);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_tagged_presents_wait_after_an_untagged_one() {
        let (off, left) = waits(AFTER_UNTAGGED);
        assert!(off);
        let (off, left) = waits(left);
        assert!(off);
        assert_eq!(waits(left), (false, 0));
    }

    #[test]
    fn focus_is_pending_until_rearmed() {
        let mut r = Recovery::default();
        assert!(!r.focus(true));
        assert!(!r.focus(false));
        assert!(r.focus(true));
        r.pause();
        assert!(r.focus(true));
        r.rearmed(Instant::now());
        assert!(!r.focus(true));
    }

    #[test]
    fn stuck_after_a_run_of_presents_then_a_cooldown_then_a_rest() {
        let mut r = Recovery::default();
        let mut now = Instant::now();
        for _ in 0..MOST_TRIES {
            for _ in 1..STALL_FRAMES {
                assert!(!r.stuck(1, 0, now));
            }
            assert!(r.stuck(1, 0, now));
            now += COOLDOWN;
        }
        for _ in 0..2 * STALL_FRAMES {
            assert!(!r.stuck(1, 0, now));
        }
        now += REST_AFTER_TRIES;
        for _ in 1..STALL_FRAMES {
            assert!(!r.stuck(1, 0, now));
        }
        // A generated frame, or a status that says why not, starts the count anew.
        assert!(!r.stuck(2, 0, now));
        assert!(!r.stuck(1, 0, now));
        assert!(!r.stuck(1, 1, now));
        for _ in 1..STALL_FRAMES {
            assert!(!r.stuck(1, 0, now));
        }
        assert!(r.stuck(1, 0, now));
    }
}
