//! AppKit window, Metal grid renderer and the main-thread event loop.
//! macOS only.
//!
//! `glyphs`, `load`, `pane`, `scene` and `theme` are platform-independent
//! (tested and benchmarked headlessly); everything that touches Apple APIs
//! lives in `mac`.

pub mod glyphs;
pub mod load;
pub mod pane;
pub mod scene;
pub mod theme;

#[cfg(target_os = "macos")]
pub mod mac;
