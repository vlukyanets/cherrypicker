//! Wayland client (layer-shell, outputs, scale), EGL + egui, keyboard (xkb),
//! text-input-v3 (IME) and AccessKit.
//!
//! For now: the layer surface, rendering, keyboard and pointer. IME, AccessKit, icons
//! and the choice of output come later.

mod clipboard;
mod fonts;
mod icons;
mod keys;
pub mod launcher;
mod raster;
mod scale;
mod shell;
mod shm;

pub use fonts::FontFace;
pub use shell::{Exit, Flow, ShellError, View, run};
