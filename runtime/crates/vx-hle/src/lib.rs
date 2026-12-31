//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

/// Asserts a struct's size and field offsets against the Xbox console ABI.
#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

/// The automated benchmark harness (`REVIVE_BENCH`, `REVIVE_BENCH_COORDS`).
pub mod bench;
pub mod crashguard;
pub mod firstperson;
pub mod heatmirage;
mod host;
pub mod hostheap;
pub mod joinwake;
pub mod mousehook;
pub mod modules;
pub mod inputnames;
mod registry;
pub mod rainrange;
pub mod rawmouse;
pub mod recguard;
pub mod runtime;
pub mod mapmouse;
pub mod settings;
pub mod vehicle;
pub mod water_order;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use vx_gpu::bvh;
pub use vx_gpu::cardmem;
pub use vx_gpu::cardzones;
pub use vx_gpu::dlss;
pub use vx_gpu::dlssfg;
pub use vx_gpu::mfg;
pub use vx_gpu::ffx;
pub use vx_gpu::fsr;
pub use vx_gpu::rr;
pub use vx_gpu::sharpen;
pub use vx_gpu::slfg;
pub use vx_gpu::xess;
pub use vx_gpu::console;
pub use vx_gpu::copyback;
pub use vx_gpu::descriptor::translate_as_host;
pub use vx_gpu::reflex;
pub use vx_gpu::antilag;
pub use modules::xmem::alias_pool_pages;
pub use vx_gpu::title_wc_heap;
pub use vx_gpu::wcdemand;
pub use vx_gpu::descriptor::view_slot_freed;
pub use vx_gpu::descriptor::view_slot_freeing;
pub use vx_gpu::heapfeed;
pub use vx_gpu::mips;
pub use vx_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use vx_gpu::tableslots;
pub use vx_gpu::rootsize;
pub use vx_gpu::pager;
pub use vx_gpu::pieces;
pub use vx_gpu::streamed;
pub use vx_gpu::list::thin_drain;
pub use vx_gpu::tablefill;
pub use vx_gpu::texevents;
pub use vx_gpu::wcheap;

/// What the title's task-queue function calls first
/// (`vx_loader::queue_hook`, patched only with the benchmark harness
/// on): its call-in on threads with the game's queues. Must not unwind.
#[cfg(windows)]
pub extern "system" fn title_queue_hook(phase: i32, closure: usize) {
    let _ = (phase, closure);
    #[cfg(target_arch = "x86_64")]
    bench::queue_point();
}

use vx_loader::{ImportResolver, Provenance, Resolution};
use vx_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}
