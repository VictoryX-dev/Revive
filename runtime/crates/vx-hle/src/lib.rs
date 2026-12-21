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

/// The automated benchmark harness (`VICTORYX_BENCH`, `VICTORYX_BENCH_COORDS`).
pub mod bench;
pub mod firstperson;
mod host;
pub mod hostheap;
pub mod joinwake;
pub mod mousehook;
pub mod modules;
pub mod inputnames;
mod registry;
pub mod rainrange;
pub mod runtime;
pub mod mapmouse;
pub mod settings;
pub mod vehicle;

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

#[cfg(test)]
mod resolver_tests {
    use super::*;
    use vx_pe::ImportSymbol;

    fn name(name: &str) -> ImportSymbol {
        ImportSymbol::Name {
            hint: 0,
            name: name.to_owned(),
        }
    }

    fn only(dlls: &[&str]) -> HleResolver {
        HleResolver::new(HostPolicy {
            allow: dlls.iter().map(|s| (*s).to_owned()).collect(),
        })
    }

    #[test]
    fn hle_exports_win_over_the_host_policy() {
        let resolver = HleResolver::new(HostPolicy::default());
        let want =
            registry::lookup("kernel32.dll", "VirtualFree").expect("VirtualFree is an HLE export");
        for dll in [
            "kernel32.dll",
            "KERNEL32.DLL",
            "kernelbase.dll",
            "api-ms-win-core-memory-l1-1-0.dll",
            "API-MS-WIN-CORE-MEMORY-L1-2-0.DLL",
        ] {
            let found = Resolution::Found {
                address: want,
                provenance: Provenance::Hle,
            };
            assert_eq!(resolver.resolve(dll, &name("VirtualFree")), found, "{dll}");
            assert_eq!(
                resolver.classify(dll, &name("VirtualFree")),
                Some(Provenance::Hle),
                "{dll}"
            );
        }
    }

    #[test]
    fn unknown_imports_are_missing_without_a_host_policy() {
        let resolver = HleResolver::new(HostPolicy::none());
        assert_eq!(
            resolver.resolve("kernel32.dll", &name("VxNoSuchExport")),
            Resolution::Missing
        );
        // The module serves kernel32, kernelbase and the memory API set only.
        assert_eq!(
            resolver.resolve("user32.dll", &name("VirtualFree")),
            Resolution::Missing
        );
        // Ordinal imports look up `#n`; HLE exports are named.
        assert_eq!(
            resolver.resolve("kernel32.dll", &ImportSymbol::Ordinal(1)),
            Resolution::Missing
        );
        assert_eq!(
            resolver.classify("kernel32.dll", &name("VxNoSuchExport")),
            None
        );
    }

    #[test]
    fn host_policy_decides_what_passes_through() {
        let sym = name("GetTickCount64");
        assert_eq!(registry::lookup("kernel32.dll", "GetTickCount64"), None);
        let resolver = only(&["kernel32.dll"]);
        let Resolution::Found {
            address,
            provenance,
        } = resolver.resolve("kernel32.dll", &sym)
        else {
            panic!("GetTickCount64 should come from the host");
        };
        assert_eq!(provenance, Provenance::Host);
        assert_ne!(address, 0);
        assert_eq!(
            resolver.resolve("KERNEL32.DLL", &sym),
            Resolution::Found {
                address,
                provenance: Provenance::Host
            }
        );
        assert_eq!(
            resolver.classify("kernel32.dll", &sym),
            Some(Provenance::Host)
        );
        // A DLL the policy does not allow is never asked of the host, even for a real export.
        assert_eq!(
            resolver.resolve("user32.dll", &name("GetDesktopWindow")),
            Resolution::Missing
        );
        // An allowed DLL whose symbol the host does not export is missing too.
        assert_eq!(
            resolver.resolve("kernel32.dll", &name("VxNoSuchExport")),
            Resolution::Missing
        );
        // The default policy allows kernel32, and HLE still wins for a symbol both could answer.
        let default = HleResolver::new(HostPolicy::default());
        assert_eq!(
            default.classify("kernel32.dll", &sym),
            Some(Provenance::Host)
        );
        assert_eq!(
            default.classify("kernel32.dll", &name("VirtualFree")),
            Some(Provenance::Hle)
        );
    }
}
