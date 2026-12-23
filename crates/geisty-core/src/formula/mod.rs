//! The formula language: parsing, binding, values, functions and evaluation.
//!
//! See `docs/ARCHITECTURE.md` ("Formulas") for the design.

pub mod bind;
pub mod eval;
pub mod func;
pub mod parse;
pub mod value;

pub use bind::{Formula, Layout, Node, Ref};
pub use func::Function;
pub use parse::{Addr, BinOp, Expr, ParseError, Pin, UnOp, parse, shift_refs};
pub use value::{CHUNK_ROWS, CHUNK_ROWS_U32, Chunk, ErrorKind, Value, ValueRef, write_number};
