//! Wayland client (layer-shell, outputs, scale), EGL + egui, keyboard (xkb),
//! text-input-v3 (IME) and AccessKit.
//!
//! For now: the layer surface, rendering, keyboard, pointer, icons and the list of open
//! windows. IME, AccessKit and the choice of output come later.

mod clipboard;
mod fonts;
mod icons;
mod keys;
pub mod launcher;
mod raster;
mod scale;
mod shell;
mod shm;
mod windows;

pub use fonts::{Face, FontFace, find as find_font};
pub use shell::{Exit, Flow, Placement, Position, ShellError, View, run};
pub use windows::{Window, WindowId};
