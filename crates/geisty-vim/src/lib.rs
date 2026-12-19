//! The modal (vim) state machine: turns key events into motions, operators
//! and `geisty-core` commands. Pure logic, no rendering, so behaviour is
//! specified by headless keystroke tests.

pub mod key;
pub mod motion;
pub mod normal;
#[cfg(test)]
mod testing;

pub use key::{Key, parse_keys};
pub use motion::{Motion, MotionContext, apply_motion};
pub use normal::{Command, Effect, ExCommand, NormalMode, Vim};
