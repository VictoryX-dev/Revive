//! r6's options of the performance panels (`panel_corner`, `panel_scale`, `panel_opacity`,
//! `panel_color`, set by the settings menu or at the start by `VICTORYX_PANEL_*`): now the
//! performance HUD's (`super::hud`), which reads the variables at its start and takes these keys
//! here as what they became; and where the HUD's picture goes on the output.

/// Sets one of r6's panel options by its key in the menu's file, at once (as the HUD option it
/// became). False if the key is not one of theirs.
pub fn set(key: &str, value: &str) -> bool {
    super::hud::set_legacy(key, value)
}

/// Where a box `(w, h)` goes in an output `(width, height)`: at the HUD's place, `margin` from
/// the edges it is held against (at the edge where it does not fit).
pub(crate) fn place(size: (u32, u32), output: (u32, u32), margin: u32) -> (u32, u32) {
    super::hud::place(size, output, margin)
}
