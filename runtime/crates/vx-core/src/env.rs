//! Startup promotion and library lookups use the same precedence:
//! `REVIVE_*`, then `VICTORYX_*`, then `VICTORY_*`. Presence alone wins,
//! even for empty, zero or non-Unicode values.

use std::env::VarError;
use std::ffi::OsString;

/// Current environment variable prefix for Project ReVIve.
pub const PREFIX: &str = "REVIVE_";

/// Legacy environment variable prefix accepted as a fallback when the
/// corresponding [`PREFIX`] variable is unset.
pub const LEGACY_PREFIX: &str = "VICTORYX_";
const FALLBACKS: [&str; 2] = [LEGACY_PREFIX, "VICTORY_"];

fn suffix<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    name.get(..prefix.len())?
        .eq_ignore_ascii_case(prefix)
        .then(|| &name[prefix.len()..])
}

/// Returns the legacy `VICTORYX_<REST>` variable name when `name` starts with
/// `"REVIVE_"` (ASCII case-insensitive), or `None` otherwise.
pub fn legacy_name(name: &str) -> Option<String> {
    Some(format!("{LEGACY_PREFIX}{}", suffix(name, PREFIX)?))
}

/// Uppercase ASCII letters and canonicalize either legacy prefix.
pub fn canonical_upper(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    match FALLBACKS
        .iter()
        .find_map(|prefix| upper.strip_prefix(prefix))
    {
        Some(rest) => format!("{PREFIX}{rest}"),
        None => upper,
    }
}

/// Read a variable, trying older names only for missing ReVIve variables.
pub fn var_os(name: &str) -> Option<OsString> {
    std::env::var_os(name).or_else(|| {
        let rest = suffix(name, PREFIX)?;
        FALLBACKS
            .iter()
            .find_map(|prefix| std::env::var_os(format!("{prefix}{rest}")))
    })
}

/// Convert only the winning value to UTF-8.
pub fn var(name: &str) -> Result<String, VarError> {
    var_os(name)
        .ok_or(VarError::NotPresent)?
        .into_string()
        .map_err(VarError::NotUnicode)
}

/// Promotes either generation of legacy variables in the process environment into
/// `REVIVE_<SUFFIX>` (ASCII-uppercased) when `REVIVE_<SUFFIX>` is not already
/// present.
///
/// # Safety
/// Must be called while the process is strictly single-threaded (as the very
/// first statement of `main`, before spawning any threads or pipe relays),
/// because `std::env::set_var` mutates the process environment block.
pub unsafe fn promote_legacy_process_env() {
    let mut legacy: Vec<_> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let key = k.to_str()?;
            let (priority, rest) = FALLBACKS
                .iter()
                .enumerate()
                .find_map(|(i, prefix)| Some((i, suffix(key, prefix)?)))?;
            let suffix_upper = rest.to_ascii_uppercase();
            if suffix_upper.is_empty() || suffix_upper.contains('=') || suffix_upper.contains('\0')
            {
                return None;
            }
            Some((priority, format!("{PREFIX}{suffix_upper}"), v))
        })
        .collect();
    // Environment block enumeration order is independent of precedence.
    legacy.sort_by_key(|entry| entry.0);
    for (_, revive_key, value) in legacy {
        if std::env::var_os(&revive_key).is_none() {
            // SAFETY: single-threaded process startup guaranteed by caller;
            // `revive_key` is non-empty ASCII without `=` or NUL.
            unsafe { std::env::set_var(&revive_key, value) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn legacy_name_rewrites_revive_prefix_case_insensitively() {
        assert_eq!(
            legacy_name("REVIVE_BENCH").as_deref(),
            Some("VICTORYX_BENCH")
        );
        assert_eq!(legacy_name("revive_log").as_deref(), Some("VICTORYX_log"));
        assert_eq!(
            legacy_name("Revive_Pipeline_Blobs").as_deref(),
            Some("VICTORYX_Pipeline_Blobs")
        );
        assert_eq!(legacy_name("VICTORYX_BENCH"), None);
        assert_eq!(legacy_name("REVIVEX"), None);
        assert_eq!(legacy_name("PATH"), None);
        assert_eq!(legacy_name("ééééééé"), None);
    }

    #[test]
    fn canonical_upper_normalizes_legacy_and_mixed_case_keys() {
        assert_eq!(canonical_upper("VICTORYX_BENCH"), "REVIVE_BENCH");
        assert_eq!(canonical_upper("victoryx_log"), "REVIVE_LOG");
        assert_eq!(canonical_upper("Victory_load_dlls"), "REVIVE_LOAD_DLLS");
        assert_eq!(canonical_upper("victory"), "VICTORY");
        assert_eq!(
            canonical_upper("Victoryx_Pipeline_Blobs"),
            "REVIVE_PIPELINE_BLOBS"
        );
        assert_eq!(canonical_upper("Revive_View_Age"), "REVIVE_VIEW_AGE");
        assert_eq!(canonical_upper("VICTORYXX"), "VICTORYXX");
        assert_eq!(canonical_upper("VKD3D_CONFIG"), "VKD3D_CONFIG");
        assert_eq!(canonical_upper("path"), "PATH");
    }

    #[test]
    fn var_and_var_os_fallback_to_legacy_only_when_revive_is_unset() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const NEW: &str = "REVIVE_LOG_ENV_UNIT_FALLBACK";
        const OLD: &str = "VICTORYX_LOG_ENV_UNIT_FALLBACK";
        const FIRST: &str = "VICTORY_LOG_ENV_UNIT_FALLBACK";

        // SAFETY: serialized by `ENV_LOCK`, using test-only variable names.
        unsafe {
            std::env::remove_var(NEW);
            std::env::remove_var(OLD);
            std::env::remove_var(FIRST);
        }
        assert_eq!(var_os(NEW), None);
        assert_eq!(var(NEW), Err(VarError::NotPresent));

        unsafe { std::env::set_var(FIRST, "original") };
        assert_eq!(var(NEW).as_deref(), Ok("original"));
        assert_eq!(var_os(NEW), Some("original".into()));
        for value in ["", "0"] {
            unsafe { std::env::set_var(OLD, value) };
            assert_eq!(var(NEW).as_deref(), Ok(value));
            assert_eq!(var_os(NEW), Some(value.into()));
        }
        unsafe { std::env::set_var(OLD, "from_legacy") };
        assert_eq!(
            var_os(NEW).as_deref(),
            Some(std::ffi::OsStr::new("from_legacy"))
        );
        assert_eq!(var(NEW).as_deref(), Ok("from_legacy"));

        // REVIVE_* set to "0" -> wins unconditionally over legacy.
        unsafe { std::env::set_var(NEW, "0") };
        assert_eq!(var_os(NEW).as_deref(), Some(std::ffi::OsStr::new("0")));
        assert_eq!(var(NEW).as_deref(), Ok("0"));

        // REVIVE_* set to "" (empty) -> still wins unconditionally over legacy!
        unsafe { std::env::set_var(NEW, "") };
        assert_eq!(var_os(NEW).as_deref(), Some(std::ffi::OsStr::new("")));
        assert_eq!(var(NEW).as_deref(), Ok(""));

        unsafe {
            std::env::remove_var(NEW);
            std::env::remove_var(OLD);
            std::env::remove_var(FIRST);
        }
    }

    #[test]
    fn promote_legacy_process_env_copies_missing_keys_without_clobbering_revive() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const NEW_A: &str = "REVIVE_LOG_ENV_PROMOTE_A";
        const OLD_A: &str = "VICTORYX_LOG_ENV_PROMOTE_A";
        const NEW_B: &str = "REVIVE_LOG_ENV_PROMOTE_B";
        const OLD_B: &str = "VICTORYX_LOG_ENV_PROMOTE_B";
        const FIRST_A: &str = "VICTORY_LOG_ENV_PROMOTE_A";
        const FIRST_C: &str = "VICTORY_LOG_ENV_PROMOTE_C";
        const NEW_C: &str = "REVIVE_LOG_ENV_PROMOTE_C";

        // SAFETY: serialized by `ENV_LOCK`, using test-only variable names.
        unsafe {
            std::env::remove_var(NEW_A);
            std::env::remove_var(NEW_C);
            std::env::set_var(FIRST_C, "original");
            std::env::set_var(FIRST_A, "lower_priority");
            std::env::set_var(OLD_A, "legacy_a");
            std::env::set_var(NEW_B, "");
            std::env::set_var(OLD_B, "legacy_b");

            promote_legacy_process_env();
        }

        assert_eq!(std::env::var(NEW_A).as_deref(), Ok("legacy_a"));
        assert_eq!(std::env::var(NEW_C).as_deref(), Ok("original"));
        for value in ["", "0"] {
            unsafe {
                std::env::remove_var(NEW_A);
                std::env::set_var(OLD_A, value);
                promote_legacy_process_env();
            }
            assert_eq!(std::env::var(NEW_A).as_deref(), Ok(value));
        }
        assert_eq!(
            std::env::var(NEW_B).as_deref(),
            Ok(""),
            "explicit empty REVIVE_* must not be overwritten by VICTORYX_*"
        );

        unsafe {
            std::env::remove_var(NEW_A);
            std::env::remove_var(OLD_A);
            std::env::remove_var(NEW_B);
            std::env::remove_var(OLD_B);
            std::env::remove_var(FIRST_A);
            std::env::remove_var(FIRST_C);
            std::env::remove_var(NEW_C);
        }
    }
}
