//! The bounced light fix's switch (`vx_shader::emit::bounced_light`): what the player chose, or
//! the card's own default. NVIDIA cards only.

use std::sync::atomic::{AtomicU8, Ordering};

const BY_CARD: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

/// The settings file's choice.
static ASKED: AtomicU8 = AtomicU8::new(BY_CARD);

/// The player's choice (`None`: the card's default). Called by `vx_hle::settings` before the
/// host device is made; a later change is for the next start.
pub fn ask(on: Option<bool>) {
    let v = match on {
        None => BY_CARD,
        Some(false) => OFF,
        Some(true) => ON,
    };
    ASKED.store(v, Ordering::Relaxed);
}

/// `REVIVE_BOUNCED_LIGHT` (`0` or `1`), which wins over the settings file.
fn from_env(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn resolve(vendor: u32, device: u32, choice: Option<bool>) -> bool {
    vendor == 0x10de && choice.unwrap_or_else(|| vx_shader::emit::needs_bounced_light_fix(vendor, device))
}

/// Whether the fix is on for this card in this run.
pub(crate) fn wanted(vendor: u32, device: u32) -> bool {
    let asked = match ASKED.load(Ordering::Relaxed) {
        OFF => Some(false),
        ON => Some(true),
        _ => None,
    };
    let choice = from_env(std::env::var("REVIVE_BOUNCED_LIGHT").ok().as_deref()).or(asked);
    resolve(vendor, device, choice)
}

/// The menu's line: whether this run has it.
pub fn status() -> String {
    if vx_shader::emit::bounced_light_fix() { "on in this run" } else { "off in this run" }.to_owned()
}

#[cfg(test)]
mod tests {
    use super::{from_env, resolve};

    #[test]
    fn a_choice_wins_over_the_list_and_other_makers_never_get_it() {
        assert!(resolve(0x10de, 0x2208, None));
        assert!(!resolve(0x10de, 0x2208, Some(false)));
        assert!(!resolve(0x10de, 0x2204, None));
        assert!(resolve(0x10de, 0x2204, Some(true)));
        assert!(!resolve(0x1002, 0x73bf, None));
        assert!(!resolve(0x1002, 0x73bf, Some(true)));
    }

    #[test]
    fn the_variable_takes_the_usual_words() {
        assert_eq!(from_env(None), None);
        assert_eq!(from_env(Some(" 1 ")), Some(true));
        assert_eq!(from_env(Some("OFF")), Some(false));
        assert_eq!(from_env(Some("maybe")), None);
    }
}
