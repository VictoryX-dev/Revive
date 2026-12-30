//! What the launcher remembers between starts (`%LOCALAPPDATA%\ReVIve\state.json`)
//! and where it writes its logs.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The runtime exe's `--version`, asked once per build (by its hash).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProbe {
    pub runtime_hash: String,
    pub version: String,
}

/// Keys of earlier launchers' state (their pre-build records) are ignored.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub launches: u64,
    pub runtime_probe: Option<RuntimeProbe>,
}

pub fn state_path() -> PathBuf {
    crate::settings::app_dir().join("state.json")
}

impl State {
    pub fn load() -> Self {
        let _ = crate::settings::ensure_legacy_migrated();
        std::fs::read_to_string(state_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let p = state_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `YYYYMMDD-HHMMSS` (UTC) for log file names.
pub fn stamp() -> String {
    let secs = now() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn logs_dir() -> PathBuf {
    crate::settings::app_dir().join("logs")
}

/// BLAKE3 of a file, hex.
pub fn file_hash(p: &Path) -> Option<String> {
    let mut h = blake3::Hasher::new();
    let mut f = std::fs::File::open(p).ok()?;
    std::io::copy(&mut f, &mut h).ok()?;
    Some(h.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_state_json_keeps_its_launch_count() {
        let old = r#"{"stores":{"x":{}},"capabilities":null,"last_shader_total":26000,"launches":7}"#;
        let s: State = serde_json::from_str(old).unwrap();
        assert_eq!(s.launches, 7);
        assert!(s.runtime_probe.is_none());
    }

    #[test]
    fn stamp_is_a_date_and_time() {
        let s = stamp();
        assert_eq!(s.len(), 15);
        assert_eq!(&s[8..9], "-");
    }
}
