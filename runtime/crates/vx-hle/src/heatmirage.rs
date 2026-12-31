//! Optional native gate for the title's sunny-weather `HeatHaze` / inferior
//! road-mirage pass (`vx_game::hooks::Hooks::heat_mirage`, `heat_mirage` in
//! `settings.ini` / `F10`, or `REVIVE_HEAT_MIRAGE`).
//!
//! Enabled (`true`) by default so stock console visual parity and benchmark
//! runs remain 100% authentic unless the user turns it off (`heat_mirage = off`
//! or `REVIVE_HEAT_MIRAGE=0`). When disabled, the title's master
//! `postfx_heat_haze_is_active_q` predicate returns `false`, skipping the
//! screen-space `HeatHaze` / road-mirage render pass, binding the title's own
//! null fallback texture, and selecting the stock non-`HeatHaze` volumetric
//! scattering and early-composite passes.

use std::sync::atomic::{AtomicU8, Ordering};

const UNSET: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

static STATE: AtomicU8 = AtomicU8::new(UNSET);

/// Sets the live option value (`None` restores the stock `on` default while
/// still honoring `REVIVE_HEAT_MIRAGE` when present).
pub fn set(value: Option<bool>) {
    let next = match value {
        Some(false) => OFF,
        Some(true) => ON,
        None => UNSET,
    };
    STATE.store(next, Ordering::Release);
}

/// Whether sunny-weather road heat mirage and heat-haze refraction run.
pub fn on() -> bool {
    match STATE.load(Ordering::Acquire) {
        OFF => false,
        ON => true,
        _ => vx_core::switch::on_unless_off("REVIVE_HEAT_MIRAGE"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_on_for_console_parity_and_toggles_live() {
        set(None);
        if std::env::var_os("REVIVE_HEAT_MIRAGE").is_none() {
            assert!(on(), "heat mirage defaults on to preserve stock console visuals");
        }
        set(Some(false));
        assert!(!on());
        set(Some(true));
        assert!(on());
        set(None);
    }
}
