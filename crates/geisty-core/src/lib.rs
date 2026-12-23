//! Workbook model, CSV and `.geisty` I/O, and the formula engine.
//!
//! This crate must never depend on UI or platform crates: everything here is
//! testable headlessly and benchmarkable in isolation.

pub mod coord;
pub mod csv;
pub mod doc;
pub mod formula;
pub mod layout;
pub mod sheet;
pub mod store;
pub mod synthetic;
pub mod viewport;

pub use coord::{Col, Cursor, GridSize, Row};
pub use layout::{ColumnLayout, GridMetrics};
pub use sheet::{Align, CellSource, Direction};
pub use synthetic::SyntheticSheet;
pub use viewport::{Viewport, VisibleRange};
