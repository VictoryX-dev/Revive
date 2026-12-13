//! Export and Import of the settings, to take them to another PC or keep a copy: the launcher's
//! choices (not its paths, test switches or first-run answers, which belong to this PC) and the
//! text of the game's two settings files, in one TOML file. Imported game settings become unsaved
//! changes on the Settings page, so nothing is written before Save.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::settings::{BudgetChoice, ConsoleChoice, DisplayChoice, Pick, PromptsChoice, UserSettings};

/// The launcher's choices that travel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub console: ConsoleChoice,
    pub stream_budget: BudgetChoice,
    pub stream_budget_mb: u32,
    pub frame_rate: u32,
    pub intro_video: bool,
    pub trainer: bool,
    pub ds_triggers: Pick,
    pub prompts: PromptsChoice,
    pub perf_overlay: Pick,
    pub display_mode: DisplayChoice,
    pub fixes: BTreeMap<String, String>,
    pub plain_background: bool,
}

impl Choices {
    pub fn of(u: &UserSettings) -> Self {
        Choices {
            console: u.console,
            stream_budget: u.stream_budget,
            stream_budget_mb: u.stream_budget_mb,
            frame_rate: u.frame_rate,
            intro_video: u.intro_video,
            trainer: u.trainer,
            ds_triggers: u.ds_triggers,
            prompts: u.prompts,
            perf_overlay: u.perf_overlay,
            display_mode: u.display_mode,
            fixes: u.fixes.clone(),
            plain_background: u.plain_background,
        }
    }

    pub fn apply(&self, u: &mut UserSettings) {
        u.console = self.console;
        u.stream_budget = self.stream_budget;
        u.stream_budget_mb = self.stream_budget_mb;
        u.frame_rate = self.frame_rate;
        u.intro_video = self.intro_video;
        u.trainer = self.trainer;
        u.ds_triggers = self.ds_triggers;
        u.prompts = self.prompts;
        u.perf_overlay = self.perf_overlay;
        u.display_mode = self.display_mode;
        u.fixes = self.fixes.clone();
        u.plain_background = self.plain_background;
    }
}

/// The exported file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bundle {
    /// Marks the file as ReVIve's (and its format's version).
    pub revive_settings: u32,
    pub launcher: Choices,
    /// `settings.ini`'s text.
    #[serde(default)]
    pub game_settings: String,
    /// `menu_style.ini`'s text.
    #[serde(default)]
    pub menu_style: String,
}

impl Bundle {
    pub fn gather(user: &UserSettings, data: &Path) -> Self {
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        Bundle {
            revive_settings: 1,
            launcher: Choices::of(user),
            game_settings: read(&crate::gamesettings::settings_path(data)),
            menu_style: read(&crate::gamesettings::menu_path(data)),
        }
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let b: Bundle = toml::from_str(&text).map_err(|_| {
            format!(
                "{} is not a ReVIve settings file (made with Export on the Settings page)",
                path.display()
            )
        })?;
        if b.revive_settings == 0 {
            return Err("not a ReVIve settings file".into());
        }
        Ok(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_round_trips_and_leaves_paths_alone() {
        let mut u = UserSettings {
            console: ConsoleChoice::SeriesS,
            frame_rate: 40,
            ..Default::default()
        };
        u.fixes.insert("dred".into(), "1".into());
        let b = Bundle {
            revive_settings: 1,
            launcher: Choices::of(&u),
            game_settings: "[picture]\nupscaler = fsr\n".into(),
            menu_style: "style = new\n".into(),
        };
        let p = std::env::temp_dir().join(format!("vx-bundle-{}.toml", std::process::id()));
        b.write(&p).unwrap();
        let back = Bundle::read(&p).unwrap();
        assert_eq!(back, b);
        let mut other = UserSettings {
            game_exe: Some("D:\\game.exe".into()),
            ..Default::default()
        };
        back.launcher.apply(&mut other);
        assert_eq!(other.console, ConsoleChoice::SeriesS);
        assert_eq!(other.frame_rate, 40);
        assert_eq!(other.game_exe.as_deref(), Some(Path::new("D:\\game.exe")));
        std::fs::write(&p, "frame_rate = 3").unwrap();
        assert!(Bundle::read(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }
}
