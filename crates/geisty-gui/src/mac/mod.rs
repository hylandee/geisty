//! Everything that touches Apple frameworks: the Core Text glyph atlas, the
//! Metal renderer and the AppKit application.

mod app;
mod atlas;
mod clipboard;
mod renderer;
mod view;

pub use app::run;
