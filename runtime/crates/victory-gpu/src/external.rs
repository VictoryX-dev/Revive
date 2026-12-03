//! Host work that a host library records into a title's command list in
//! place of a console one (the host's FidelityFX upscaler, say): the host
//! device, a title texture's host copy in the state the library is told,
//! and the host list itself.

use windows::Win32::Graphics::Direct3D12::{
    ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};

use crate::object::This;

/// The host D3D12 device, created on first use; `None` without a host GPU.
pub fn host_device() -> Option<ID3D12Device> {
    crate::host::host().map(|h| h.device.clone())
}

/// Latch the diagnostic capture key from the focused title window.
#[cfg(feature = "diagnostics")]
pub fn request_fsr_color_capture() {
    crate::capture::fsr_color::request_from_window();
}

/// The active host list for one synchronous external recording call.
pub struct Recording<'a>(&'a crate::host::HostList);

/// The two title resources and the active rectangles of a PC FSR dispatch.
#[cfg(feature = "diagnostics")]
pub struct FsrColor {
    pub input: (This, u32),
    pub output: (This, u32),
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub pre_exposure: f32,
    pub jitter: [f32; 2],
    pub title_list: usize,
}

impl Recording<'_> {
    /// Move a title texture to the state the provider will see. The list
    /// holds the backing resource through submission.
    pub fn texture(&self, resource: This, state: u32) -> Option<(ID3D12Resource, u32)> {
        let texture = crate::resource::host_resource_for(self.0, resource)?.clone();
        // (Handed out for the provider's commands to name.)
        crate::host::audit::named(self.0, &texture);
        crate::list::ensure_state(self.0, resource, state);
        let state = crate::host::legal_state(&texture, state);
        Some((texture, state))
    }

    /// Prepare aliases, mip uploads and depth twins like a compute SRV.
    pub fn prepare_input(&self, resource: This) -> Option<()> {
        let texture = crate::resource::host_resource_for(self.0, resource)?;
        let aliased = crate::resource::alias_of(resource)
            .is_some_and(|source| crate::texture::alias(self.0, resource, source.get()));
        if !aliased && crate::texture::title_written(texture) {
            crate::texture::upload_from(self.0, resource, 0);
        }
        self.0.twin_use(resource, false, false);
        Some(())
    }

    /// Access flushes any pending host barriers before the provider runs.
    pub fn commands(&self) -> &ID3D12GraphicsCommandList {
        &self.0.list
    }

    /// Record colour readbacks immediately around one PC FSR dispatch, on
    /// its own list. The submission path observes their physical fence.
    #[cfg(feature = "diagnostics")]
    pub fn observe_fsr_color(&self, color: FsrColor, dispatch: impl FnOnce() -> u32) -> u32 {
        use crate::capture::fsr_color;
        let Some(dir) = fsr_color::claim() else { return dispatch() };
        let Some(host) = crate::host::host() else { return dispatch() };
        let asked_when_recorded = crate::queue::presents_asked();
        let input = self.read_fsr_color(&host.device, color.input, color.render);
        let result = dispatch();
        if let Some(input) = input {
            let output = if result == 0 {
                self.read_fsr_color(&host.device, color.output, color.upscale)
            } else {
                tracing::warn!(result, "FSR colour capture: provider rejected dispatch");
                None
            };
            let probe = fsr_color::Probe {
                dir, input, output,
                render: color.render,
                upscale: color.upscale,
                pre_exposure: color.pre_exposure,
                jitter: color.jitter,
                title_list: color.title_list,
                asked_when_recorded,
            };
            let mut attached = self.0.fsr_color.lock().unwrap_or_else(|e| e.into_inner());
            *attached = Some(probe);
            fsr_color::recorded();
        }
        result
    }

    #[cfg(feature = "diagnostics")]
    fn read_fsr_color(
        &self,
        device: &ID3D12Device,
        (resource, restore): (This, u32),
        extent: [u32; 2],
    ) -> Option<crate::capture::fsr_color::Readback> {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_SOURCE;
        let copy_source = D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32;
        let (texture, state) = self.texture(resource, copy_source)?;
        let readback = if state == copy_source {
            crate::capture::fsr_color::record(self.0, device, &texture, extent)
        } else {
            tracing::warn!(state, "FSR colour capture: texture cannot enter COPY_SOURCE");
            None
        };
        let _ = self.texture(resource, restore);
        readback
    }
}

/// The producer recorded its output on the host's command list.
pub fn output_written(resource: This) {
    crate::texture::host_written(resource);
    // Not known in which list: the card's at once, whole, as the record
    // made it before (`crate::texture::levels`).
    if crate::texture::levels::on() {
        crate::texture::levels::publish_now(resource as usize);
    }
}

/// Settle submitted title work before releasing a provider's private GPU resources.
pub fn finish_submitted() {
    crate::queue::before_sync();
    crate::host::settle_for_fence();
}

/// Runs `f` with the host list behind the title list `list` (open for
/// recording); `None` without one. What `f` binds (descriptor heaps, root
/// signatures, pipeline) is replaced before the list's next draw or
/// dispatch.
pub fn record<R>(list: This, f: impl FnOnce(&Recording<'_>) -> R) -> Option<R> {
    let list = crate::list::thin::for_external(list)?;
    let mut out = None;
    crate::list::with_state(list, |host, state| {
        out = Some(f(&Recording(host)));
        state.external_compute();
    });
    out
}
