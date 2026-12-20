//! The modal (vim) state machine: turns key events into motions, operators
//! and `geisty-core` document edits. Pure logic, no rendering, so behaviour
//! is specified by headless keystroke tests.

pub mod cell_edit;
pub mod editor;
pub mod key;
pub mod motion;
pub mod normal;
pub mod register;
#[cfg(test)]
mod testing;

pub use cell_edit::{CellEditor, EditMode};
pub use editor::{Effect, Env, ExCommand, MAX_CELLS, Selection, Vim};
pub use key::{Key, parse_keys};
pub use motion::{Motion, MotionContext, apply_motion};
pub use normal::{Command, NormalMode};
pub use register::{Clipboard, MemoryClipboard, Register, Registers, Shape};
