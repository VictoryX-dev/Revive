//! The table of everything we implement.

use std::sync::LazyLock;

use crate::modules;

/// One function we implement, under the name the title imports (`#n` for an
/// ordinal).
#[derive(Debug, Clone, Copy)]
pub struct HleExport {
    pub name: &'static str,
    pub address: usize,
}

/// A group of implementations and the DLL names they answer for.
#[derive(Debug)]
pub struct HleModule {
    /// Human-readable name, e.g. "kernel".
    pub name: &'static str,
    /// Lower-case DLL names served. A trailing `*` matches a prefix, which
    /// covers versioned API sets (`api-ms-win-core-libraryloader-l1-2-0.dll`).
    pub dlls: &'static [&'static str],
    pub exports: Vec<HleExport>,
}

impl HleModule {
    pub fn serves(&self, dll: &str) -> bool {
        let dll = dll.to_ascii_lowercase();
        self.dlls
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => dll.starts_with(prefix),
                None => dll == *pattern,
            })
    }
}

/// Declares an export whose Rust name equals the imported name.
#[macro_export]
macro_rules! hle_export {
    ($f:ident) => {
        $crate::HleExport {
            name: stringify!($f),
            address: $f as *const () as usize,
        }
    };
}

static REGISTRY: LazyLock<Vec<HleModule>> = LazyLock::new(modules::all);

/// All modules we implement.
pub fn registry() -> &'static [HleModule] {
    &REGISTRY
}

pub(crate) fn lookup(dll: &str, name: &str) -> Option<usize> {
    registry()
        .iter()
        .filter(|m| m.serves(dll))
        .flat_map(|m| m.exports.iter())
        .find(|e| e.name == name)
        .map(|e| e.address)
}

#[cfg(test)]
mod tests {
    use super::{HleModule, lookup};

    fn module(name: &'static str, dlls: &'static [&'static str]) -> HleModule {
        HleModule {
            name,
            dlls,
            exports: Vec::new(),
        }
    }

    #[test]
    fn serves_matches_names_case_insensitively_and_wildcards_only_as_a_prefix() {
        let exact = module("exact", &["kernel32.dll"]);
        assert!(exact.serves("kernel32.dll"));
        assert!(exact.serves("KERNEL32.DLL"));
        assert!(!exact.serves("kernel32"));
        assert!(!exact.serves("kernel32.dll "));
        let wild = module("wild", &["api-ms-win-core-*", "kernelbase.dll"]);
        assert!(wild.serves("API-MS-WIN-CORE-LIBRARYLOADER-L1-2-0.DLL"));
        assert!(wild.serves("api-ms-win-core-"));
        assert!(wild.serves("kernelbase.dll"));
        assert!(!wild.serves("api-ms-win-corex"));
        assert!(!wild.serves("api-ms-win-core.dll"));
        let literal_star = module("literal", &["api-ms-win-*.dll"]);
        assert!(literal_star.serves("api-ms-win-*.dll"));
        assert!(!literal_star.serves("api-ms-win-core-x.dll"));
    }

    #[test]
    fn lookup_finds_an_export_under_every_served_dll_of_its_module() {
        let by_alias = lookup("KERNELBASE.DLL", "GetModuleHandleW");
        assert!(by_alias.is_some());
        assert_eq!(lookup("kernel32.dll", "GetModuleHandleW"), by_alias);
        assert_eq!(lookup("kernel32.dll", "NoSuchExportVx"), None);
        assert_eq!(lookup("no-such-module.dll", "GetModuleHandleW"), None);
    }
}
