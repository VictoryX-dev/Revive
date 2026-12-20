//! Pass-through to the host's own implementation of shared APIs.

use vx_pe::ImportSymbol;

/// Which DLLs may be satisfied by the host's own implementation.
///
/// Console titles link mostly against Windows API sets that behave the same
/// on PC. Passing those through lets bring-up focus on what really differs.
/// Anything whose semantics differ on console (memory, files, threads) is
/// overridden in `modules`, which always wins over the host.
#[derive(Debug, Clone)]
pub struct HostPolicy {
    /// Lower-case patterns; a trailing `*` matches a prefix.
    pub allow: Vec<String>,
}

impl Default for HostPolicy {
    fn default() -> Self {
        let allow = [
            "api-ms-win-core-*",
            "api-ms-win-eventing-*",
            "api-ms-win-security-*",
            "api-ms-win-crt-*",
            "kernel32.dll",
            "kernelbase.dll",
            "ntdll.dll",
            "ucrtbase.dll",
            "vcruntime140*",
            "msvcp140*",
            // Off-machine traffic is refused in `modules::net`.
            "ws2_32.dll",
            "bcrypt.dll",
            "crypt32.dll",
            "ncrypt.dll",
            "winhttp.dll",
            "sspicli.dll",
            "cabinet.dll",
            "avrt.dll",
            // Window, message and shell APIs: the host's desktop window
            // stands in for the console's single core window.
            "ext-ms-win-rtcore-ntuser-*",
            "api-ms-win-shcore-*",
            "msvcp_win.dll",
            "ole32.dll",
            "advapi32.dll",
            "iphlpapi.dll",
            // The title's crash handler writes minidumps with it (loaded by name).
            "dbghelp.dll",
            // Same APIs as the console's (XAudio2 ordinal 1 is XAudio2Create
            // on both); Media Foundation reads local media files.
            "xaudio2_9.dll",
            "mfplat.dll",
            "mfreadwrite.dll",
        ];
        HostPolicy {
            allow: allow.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl HostPolicy {
    /// No pass-through at all: shows the full surface a title needs.
    pub fn none() -> Self {
        HostPolicy { allow: Vec::new() }
    }

    pub fn allows(&self, dll: &str) -> bool {
        let dll = dll.to_ascii_lowercase();
        self.allow
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => dll.starts_with(prefix),
                None => dll == *pattern,
            })
    }

    pub(crate) fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Option<usize> {
        if !self.allows(dll) {
            return None;
        }
        imp::resolve(dll, symbol)
    }
}

/// The host's own `name` from the System32 DLL `dll`: what a title import
/// of it is bound to when we do not override it.
pub(crate) fn function(dll: &str, name: &str) -> Option<usize> {
    let name = ImportSymbol::Name {
        hint: 0,
        name: name.into(),
    };
    imp::resolve(dll, &name)
}

#[cfg(test)]
mod host_policy_tests {
    use super::*;

    #[test]
    fn default_policy_allows_its_patterns_and_exact_names() {
        let allow = HostPolicy::default();
        for dll in [
            "api-ms-win-core-file-l1-1-0.dll",
            "api-ms-win-eventing-classicprovider-l1-1-0.dll",
            "api-ms-win-security-base-l1-1-0.dll",
            "api-ms-win-crt-runtime-l1-1-0.dll",
            "kernel32.dll",
            "kernelbase.dll",
            "ntdll.dll",
            "ucrtbase.dll",
            "vcruntime140.dll",
            "vcruntime140_1.dll",
            "msvcp140.dll",
            "msvcp140_atomic_wait.dll",
            "ws2_32.dll",
            "bcrypt.dll",
            "crypt32.dll",
            "ncrypt.dll",
            "winhttp.dll",
            "sspicli.dll",
            "cabinet.dll",
            "avrt.dll",
            "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll",
            "api-ms-win-shcore-scaling-l1-1-1.dll",
            "msvcp_win.dll",
            "ole32.dll",
            "advapi32.dll",
            "iphlpapi.dll",
            "dbghelp.dll",
            "xaudio2_9.dll",
            "mfplat.dll",
            "mfreadwrite.dll",
        ] {
            assert!(allow.allows(dll), "{dll}");
        }
    }

    #[test]
    fn allows_matches_case_insensitively_and_prefixes_only_with_star() {
        let allow = HostPolicy::default();
        assert!(allow.allows("KERNEL32.DLL"));
        assert!(allow.allows("API-MS-WIN-CORE-SYNCH-L1-2-0.DLL"));
        assert!(allow.allows("VCRUNTIME140D.DLL"));
        assert!(allow.allows("api-ms-win-core-"));
        assert!(!allow.allows("Kernel32.dll2"));
        assert!(!allow.allows("xkernel32.dll"));
        assert!(!allow.allows("kernel32.dl"));
        assert!(!allow.allows("api-ms-win-coreXfile.dll"));
        assert!(!allow.allows("api-ms-win-core"));
        assert!(!allow.allows(""));
    }

    #[test]
    fn default_policy_rejects_overridden_and_unknown_dlls() {
        let allow = HostPolicy::default();
        for dll in [
            "d3d12.dll",
            "d3d12_xs.dll",
            "dxgi.dll",
            "xg_xs.dll",
            "xgameruntime.dll",
            "xmem.dll",
            "xaudio2_8.dll",
            "user32.dll",
            "shell32.dll",
            "api-ms-win-appmodel-identity-l1-1-0.dll",
            "unknown.dll",
            "",
        ] {
            assert!(!allow.allows(dll), "{dll}");
        }
    }

    #[test]
    fn none_policy_allows_nothing_but_explicit_entries_work() {
        let none = HostPolicy::none();
        for dll in [
            "kernel32.dll",
            "api-ms-win-core-file-l1-1-0.dll",
            "ws2_32.dll",
            "",
        ] {
            assert!(!none.allows(dll), "{dll}");
        }
        let custom = HostPolicy {
            allow: vec!["foo*".into(), "bar.dll".into(), "Upper.dll".into()],
        };
        assert!(custom.allows("FooBar"));
        assert!(custom.allows("foo_BAR.DLL"));
        assert!(custom.allows("foo"));
        assert!(!custom.allows("fo"));
        assert!(custom.allows("bar.DLL"));
        assert!(!custom.allows("barbar.dll"));
        assert!(!custom.allows("kernel32.dll"));
        assert!(
            !custom.allows("upper.dll"),
            "patterns are documented lower-case"
        );
        let star = HostPolicy {
            allow: vec!["*".into()],
        };
        assert!(star.allows("anything.dll"));
        assert!(star.allows(""));
        let literal_star = HostPolicy {
            allow: vec!["foo*bar".into()],
        };
        assert!(
            !literal_star.allows("foobar"),
            "a star anywhere but the end is literal"
        );
        assert!(literal_star.allows("foo*bar"));
        assert!(!literal_star.allows("foo*baz"));
    }
}

mod imp {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::sync::{LazyLock, Mutex};

    use vx_pe::ImportSymbol;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA,
    };

    /// Module handles by lower-case DLL name (stored as usize: Send + Sync).
    static MODULES: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    pub(super) fn resolve(dll: &str, symbol: &ImportSymbol) -> Option<usize> {
        let module = module(dll)?;
        let proc = match symbol {
            ImportSymbol::Name { name, .. } => {
                let name = CString::new(name.as_str()).ok()?;
                // SAFETY: valid module handle, NUL-terminated name.
                unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
            }
            // SAFETY: MAKEINTRESOURCE-style ordinal lookup on a valid module.
            ImportSymbol::Ordinal(o) => unsafe { GetProcAddress(module as _, *o as usize as _) },
        };
        proc.map(|f| f as *const () as usize)
    }

    fn module(dll: &str) -> Option<usize> {
        let key = dll.to_ascii_lowercase();
        let mut cache = MODULES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&m) = cache.get(&key) {
            return Some(m);
        }
        let name = CString::new(key.as_str()).ok()?;
        // System32 only: never pick up a same-named DLL from the current folder or PATH.
        // SAFETY: NUL-terminated DLL name; only allow-listed system DLLs get here.
        let handle = unsafe {
            LoadLibraryExA(
                name.as_ptr().cast(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        } as usize;
        (handle != 0).then(|| *cache.entry(key).or_insert(handle))
    }
}
