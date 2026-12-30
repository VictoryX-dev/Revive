//! Environment variable lookup with backward-compatible `VICTORYX_*` fallback.
//!
//! External harnesses, scripts and older launchers may still pass `VICTORYX_*`
//! variables. At process startup `revive-runtime` promotes legacy variables
//! into `REVIVE_*` via [`promote_legacy_process_env`], while library readers
//! ([`crate::switch`], [`crate::Config`], `vx_hle::settings`) also query
//! [`var_os`] and [`var`] directly so unit tests without `main()` resolve
//! legacy variables identically. Whenever a `REVIVE_*` variable is set—even to
//! an empty string or `"0"`—it wins unconditionally over `VICTORYX_*`.

use std::env::VarError;
use std::ffi::OsString;

/// Current environment variable prefix for Project ReVIve.
pub const PREFIX: &str = "REVIVE_";

/// Legacy environment variable prefix accepted as a fallback when the
/// corresponding [`PREFIX`] variable is unset.
pub const LEGACY_PREFIX: &str = "VICTORYX_";

/// Returns the legacy `VICTORYX_<REST>` variable name when `name` starts with
/// `"REVIVE_"` (ASCII case-insensitive), or `None` otherwise.
pub fn legacy_name(name: &str) -> Option<String> {
    if name
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    {
        Some(format!("{LEGACY_PREFIX}{}", &name[PREFIX.len()..]))
    } else {
        None
    }
}

/// Uppercases ASCII letters in `name` and rewrites a leading `"VICTORYX_"` to
/// `"REVIVE_"`.
pub fn canonical_upper(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    match upper.strip_prefix(LEGACY_PREFIX) {
        Some(rest) => format!("{PREFIX}{rest}"),
        None => upper,
    }
}

/// Reads `name` from the process environment, falling back to [`legacy_name`]
/// only when `name` is not set at all (`None`). If `name` is set (including to
/// `""` or `"0"`), its value wins unconditionally.
pub fn var_os(name: &str) -> Option<OsString> {
    std::env::var_os(name).or_else(|| {
        let old = legacy_name(name)?;
        std::env::var_os(old)
    })
}

/// Reads `name` from the process environment as UTF-8, falling back to
/// [`legacy_name`] only when `name` is `Err(VarError::NotPresent)`. If `name`
/// is set (even to `""`, `"0"`, or invalid UTF-16), `name` wins unconditionally.
pub fn var(name: &str) -> Result<String, VarError> {
    match std::env::var(name) {
        Err(VarError::NotPresent) => match legacy_name(name) {
            Some(old) => std::env::var(old),
            None => Err(VarError::NotPresent),
        },
        res => res,
    }
}

/// Promotes any `VICTORYX_<SUFFIX>` variables in the process environment into
/// `REVIVE_<SUFFIX>` (ASCII-uppercased) when `REVIVE_<SUFFIX>` is not already
/// present.
///
/// # Safety
/// Must be called while the process is strictly single-threaded (as the very
/// first statement of `main`, before spawning any threads or pipe relays),
/// because `std::env::set_var` mutates the process environment block.
pub unsafe fn promote_legacy_process_env() {
    let legacy: Vec<(String, OsString)> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let lossy = k.to_string_lossy();
            if !lossy
                .get(..LEGACY_PREFIX.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(LEGACY_PREFIX))
            {
                return None;
            }
            let suffix_upper = lossy[LEGACY_PREFIX.len()..].to_ascii_uppercase();
            if suffix_upper.is_empty()
                || suffix_upper.contains('=')
                || suffix_upper.contains('\0')
            {
                return None;
            }
            Some((format!("{PREFIX}{suffix_upper}"), v))
        })
        .collect();
    for (revive_key, value) in legacy {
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
        assert_eq!(legacy_name("REVIVE_BENCH").as_deref(), Some("VICTORYX_BENCH"));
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

        // SAFETY: serialized by `ENV_LOCK`, using test-only variable names.
        unsafe {
            std::env::remove_var(NEW);
            std::env::remove_var(OLD);
        }
        assert_eq!(var_os(NEW), None);
        assert_eq!(var(NEW), Err(VarError::NotPresent));

        // Legacy set, REVIVE_* unset -> resolves legacy.
        unsafe { std::env::set_var(OLD, "from_legacy") };
        assert_eq!(var_os(NEW).as_deref(), Some(std::ffi::OsStr::new("from_legacy")));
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
        }
    }

    #[test]
    fn promote_legacy_process_env_copies_missing_keys_without_clobbering_revive() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const NEW_A: &str = "REVIVE_LOG_ENV_PROMOTE_A";
        const OLD_A: &str = "VICTORYX_LOG_ENV_PROMOTE_A";
        const NEW_B: &str = "REVIVE_LOG_ENV_PROMOTE_B";
        const OLD_B: &str = "VICTORYX_LOG_ENV_PROMOTE_B";

        // SAFETY: serialized by `ENV_LOCK`, using test-only variable names.
        unsafe {
            std::env::remove_var(NEW_A);
            std::env::set_var(OLD_A, "legacy_a");
            std::env::set_var(NEW_B, "");
            std::env::set_var(OLD_B, "legacy_b");

            promote_legacy_process_env();
        }

        assert_eq!(std::env::var(NEW_A).as_deref(), Ok("legacy_a"));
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
        }
    }
}
