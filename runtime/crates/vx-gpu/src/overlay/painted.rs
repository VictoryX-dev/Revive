//! Pictures painted on the processor with Windows' own fonts (GDI): the performance HUD's
//! (`super::hud`), which the overlay blends over the output. The drawing of text is the author's
//! own, ported from his panels for VIctory and Darner (`painted/canvas.rs`).

pub(super) mod canvas;
