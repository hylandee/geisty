//! Opening a sheet in the background.
//!
//! Loading runs on its own thread and reports progress as [`LoadEvent`]s,
//! which the app forwards to the main thread. The window is usable from the
//! first event on: the row index arrives first, and the summary (exact
//! column count, data-motion shortcuts) follows.

use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Arc;

use geisty_core::csv::{CsvTable, DialectHint, Summary, summarize};

/// What to show in the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Generated demo data (no file given).
    Demo,
    /// A CSV file.
    File(PathBuf),
    /// CSV read from standard input (`geisty -`).
    Stdin,
}

impl Source {
    /// A short name for the title bar and status line.
    pub fn name(&self) -> String {
        match self {
            Self::Demo => "demo".to_owned(),
            Self::Stdin => "stdin".to_owned(),
            Self::File(path) => path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        }
    }
}

/// Progress from a background load.
#[derive(Debug)]
pub enum LoadEvent {
    /// Rows are indexed: the sheet can be shown and scrolled.
    Indexed(Arc<CsvTable>),
    /// Every row has been read: exact column count and motion shortcuts.
    Summarized(Arc<Summary>),
    /// The file couldn't be read.
    Failed(String),
}

/// Loads `source`, calling `send` with each event. Blocks for the whole load;
/// run it off the main thread. Does nothing for [`Source::Demo`].
pub fn load(source: &Source, send: impl Fn(LoadEvent)) {
    let table = match source {
        Source::Demo => return,
        Source::File(path) => CsvTable::open(path),
        Source::Stdin => {
            let mut bytes = Vec::new();
            match std::io::stdin().lock().read_to_end(&mut bytes) {
                Ok(_) => CsvTable::from_bytes(bytes, DialectHint::default()),
                Err(e) => Err(e.into()),
            }
        }
    };
    match table {
        Ok(table) => {
            let table = Arc::new(table);
            send(LoadEvent::Indexed(Arc::clone(&table)));
            send(LoadEvent::Summarized(Arc::new(summarize(&table))));
        }
        Err(e) => send(LoadEvent::Failed(format!("{}: {e}", source.name()))),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn loading_a_file_reports_index_then_summary() {
        let path = std::env::temp_dir().join(format!("geisty-load-{}.csv", std::process::id()));
        std::fs::write(&path, "a,b\n1,2,3\n").expect("write");
        let events = RefCell::new(Vec::new());
        load(&Source::File(path.clone()), |e| events.borrow_mut().push(e));
        std::fs::remove_file(&path).expect("cleanup");
        let events = events.into_inner();
        assert!(matches!(&events[0], LoadEvent::Indexed(t) if t.row_count() == 2));
        assert!(matches!(&events[1], LoadEvent::Summarized(s) if s.cols() == 3));
    }

    #[test]
    fn a_missing_file_fails_with_its_name() {
        let events = RefCell::new(Vec::new());
        let source = Source::File("/nonexistent/x.csv".into());
        load(&source, |e| events.borrow_mut().push(e));
        let events = events.into_inner();
        assert!(matches!(&events[..], [LoadEvent::Failed(m)] if m.starts_with("x.csv: ")));
    }

    #[test]
    fn names() {
        assert_eq!(
            Source::File("/tmp/data/sales.csv".into()).name(),
            "sales.csv"
        );
        assert_eq!(Source::Stdin.name(), "stdin");
    }
}
