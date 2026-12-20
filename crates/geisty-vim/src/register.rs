//! Registers and the system clipboard.
//!
//! As decided in the architecture: plain `y` and `p` use the system
//! clipboard (vim's `clipboard=unnamedplus`), but `d`, `x` and `c` don't, so
//! deleting never clobbers what you copied. Deletes go to `"1` (shifting
//! `"1`..`"8` down) and yanks to `"0`. `:set clipboard=` keeps everything
//! internal, and then `p` uses the last yank or delete, as in plain vim.

use std::borrow::Cow;
use std::sync::Arc;

use geisty_core::csv::{CsvTable, DialectHint};
use geisty_core::doc::{Block, Document};
use geisty_core::formula::shift_refs;
use geisty_core::{CellSource, GridSize};

/// The system clipboard, as plain text.
pub trait Clipboard {
    /// The clipboard's text, if it holds any.
    fn read(&mut self) -> Option<String>;
    /// Replaces the clipboard's contents with `text`.
    fn write(&mut self, text: &str);
}

/// A clipboard held in memory, for tests and headless use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryClipboard(pub Option<String>);

impl Clipboard for MemoryClipboard {
    fn read(&mut self) -> Option<String> {
        self.0.clone()
    }

    fn write(&mut self, text: &str) {
        self.0 = Some(text.to_owned());
    }
}

/// What a register's cells were taken from, which decides how they are put.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A rectangle of cells: put overwrites cells at the cursor.
    Cells,
    /// Whole rows: put inserts rows below (`p`) or above (`P`).
    Rows,
    /// Whole columns: put inserts columns right (`p`) or left (`P`).
    Cols,
}

/// A register's contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Register {
    /// How to put it.
    pub shape: Shape,
    /// The cells as typed (formulas as `=...`), row by row. For
    /// [`Shape::Cols`], each row holds the columns' cells at that height.
    pub block: Block,
    /// The cells as shown, when that differs (formulas' values): what other
    /// apps get on the clipboard.
    pub shown: Option<Block>,
    /// Where a yank's top-left cell was (row, column). Putting the block
    /// elsewhere moves the relative references in its formulas by the
    /// distance. `None` (deletes, other apps' text) puts formulas unchanged,
    /// so moving cells with a delete and a put keeps what they refer to.
    pub origin: Option<(u32, u32)>,
}

impl Register {
    /// The register as tab-separated text, for other apps: rows on lines,
    /// cells split by tabs, quoted only if a cell holds a tab, line break or
    /// quote.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (i, row) in self
            .shown
            .as_ref()
            .unwrap_or(&self.block)
            .iter()
            .enumerate()
        {
            if i > 0 {
                out.push('\n');
            }
            for (j, cell) in row.iter().enumerate() {
                if j > 0 {
                    out.push('\t');
                }
                if cell.contains(['\t', '\n', '\r', '"']) {
                    out.push('"');
                    out.push_str(&cell.replace('"', "\"\""));
                    out.push('"');
                } else {
                    out.push_str(cell);
                }
            }
        }
        out
    }

    /// Cells from another app's text. Text with tabs (or a leading quote) is
    /// read as tab-separated values; anything else is one cell per line, so
    /// commas in pasted prose don't split it.
    pub fn from_text(text: &str) -> Self {
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
        let block = if text.contains('\t') || text.starts_with('"') {
            parse_tsv(text)
        } else {
            text.split('\n')
                .map(|line| vec![line.strip_suffix('\r').unwrap_or(line).to_owned()])
                .collect()
        };
        Self {
            shape: Shape::Cells,
            block,
            shown: None,
            origin: None,
        }
    }

    /// The cells to put with the top-left at (`row`, `col`): formulas with
    /// their relative references moved, when the block was yanked from
    /// elsewhere.
    pub fn block_at(&self, row: u32, col: u32) -> Cow<'_, Block> {
        let Some((from_row, from_col)) = self.origin else {
            return Cow::Borrowed(&self.block);
        };
        let rows = i64::from(row) - i64::from(from_row);
        let cols = i64::from(col) - i64::from(from_col);
        let has_formula = self.block.iter().flatten().any(|c| c.starts_with('='));
        if (rows, cols) == (0, 0) || !has_formula {
            return Cow::Borrowed(&self.block);
        }
        Cow::Owned(
            self.block
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|cell| match cell.strip_prefix('=') {
                            Some(f) => format!("={}", shift_refs(f, rows, cols)),
                            None => cell.clone(),
                        })
                        .collect()
                })
                .collect(),
        )
    }

    /// Number of cells.
    pub fn cells(&self) -> usize {
        self.block.iter().map(Vec::len).sum()
    }
}

fn parse_tsv(text: &str) -> Block {
    let hint = DialectHint {
        delimiter: Some(b'\t'),
    };
    match CsvTable::from_bytes(text.as_bytes().to_vec(), hint) {
        Ok(table) => {
            // As the other app showed them: a cell `=x+1` from a spreadsheet
            // becomes a formula here too.
            let doc = Document::from_table(Arc::new(table));
            let GridSize { rows, cols } = doc.size();
            doc.value_block(0..rows, 0..cols)
        }
        Err(_) => vec![vec![text.to_owned()]],
    }
}

/// Where a register name points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Name {
    Named(usize),
    Append(usize),
    Yank,
    Delete(usize),
    Clipboard,
    BlackHole,
    Unnamed,
}

impl Name {
    fn parse(c: char) -> Option<Self> {
        Some(match c {
            'a'..='z' => Self::Named(c as usize - 'a' as usize),
            'A'..='Z' => Self::Append(c as usize - 'A' as usize),
            '0' => Self::Yank,
            '1'..='9' => Self::Delete(c as usize - '1' as usize),
            '+' | '*' => Self::Clipboard,
            '_' => Self::BlackHole,
            '"' => Self::Unnamed,
            _ => return None,
        })
    }
}

/// Whether text went into a register by yanking or deleting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `y`, Cmd-C.
    Yank,
    /// `d`, `x`, `c`, Cmd-X.
    Delete,
}

/// All registers.
#[derive(Clone, Debug)]
pub struct Registers {
    unnamed: Option<Register>,
    yank: Option<Register>,
    deletes: [Option<Register>; 9],
    named: [Option<Register>; 26],
    /// What geisty last put on the clipboard, to recover its shape when it
    /// is pasted back.
    last_clip: Option<(String, Register)>,
    /// `:set clipboard=unnamedplus` (the default): `y` and `p` use the system
    /// clipboard.
    pub use_clipboard: bool,
}

impl Default for Registers {
    fn default() -> Self {
        Self {
            unnamed: None,
            yank: None,
            deletes: Default::default(),
            named: Default::default(),
            last_clip: None,
            use_clipboard: true,
        }
    }
}

impl Registers {
    /// Whether `c` names a register (after `"`).
    pub fn is_name(c: char) -> bool {
        Name::parse(c).is_some()
    }

    /// Stores `reg` from a yank or delete into register `name` (`None` for
    /// no `"x` prefix).
    pub fn store(
        &mut self,
        name: Option<char>,
        kind: Kind,
        mut reg: Register,
        clip: &mut dyn Clipboard,
    ) {
        if kind == Kind::Delete {
            reg.origin = None;
        }
        match name.and_then(Name::parse).unwrap_or(Name::Unnamed) {
            Name::Unnamed => {
                match kind {
                    Kind::Yank => {
                        self.yank = Some(reg.clone());
                        if self.use_clipboard {
                            self.put_on_clipboard(&reg, clip);
                        }
                    }
                    Kind::Delete => {
                        self.deletes.rotate_right(1);
                        self.deletes[0] = Some(reg.clone());
                    }
                }
                self.unnamed = Some(reg);
            }
            Name::Named(i) => {
                self.named[i] = Some(reg.clone());
                self.unnamed = Some(reg);
            }
            Name::Append(i) => {
                let combined = match self.named[i].take() {
                    Some(mut old) if old.shape == reg.shape && reg.shape != Shape::Cols => {
                        if old.shown.is_some() || reg.shown.is_some() {
                            let mut shown = old.shown.take().unwrap_or_else(|| old.block.clone());
                            shown.extend(reg.shown.unwrap_or_else(|| reg.block.clone()));
                            old.shown = Some(shown);
                        }
                        old.block.extend(reg.block);
                        // Pieces from different places: put them unchanged.
                        old.origin = None;
                        old
                    }
                    _ => reg,
                };
                self.named[i] = Some(combined.clone());
                self.unnamed = Some(combined);
            }
            Name::Yank => self.yank = Some(reg),
            Name::Delete(i) => self.deletes[i] = Some(reg),
            Name::Clipboard => {
                if kind == Kind::Yank {
                    self.yank = Some(reg.clone());
                }
                self.put_on_clipboard(&reg, clip);
            }
            Name::BlackHole => {}
        }
    }

    /// The contents of register `name` (`None` for no `"x` prefix).
    pub fn get(&mut self, name: Option<char>, clip: &mut dyn Clipboard) -> Option<Register> {
        match name.and_then(Name::parse).unwrap_or(Name::Unnamed) {
            Name::Unnamed if self.use_clipboard => self.read_clipboard(clip),
            Name::Unnamed => self.unnamed.clone(),
            Name::Named(i) | Name::Append(i) => self.named[i].clone(),
            Name::Yank => self.yank.clone(),
            Name::Delete(i) => self.deletes[i].clone(),
            Name::Clipboard => self.read_clipboard(clip),
            Name::BlackHole => None,
        }
    }

    fn put_on_clipboard(&mut self, reg: &Register, clip: &mut dyn Clipboard) {
        let text = reg.to_text();
        clip.write(&text);
        self.last_clip = Some((text, reg.clone()));
    }

    fn read_clipboard(&self, clip: &mut dyn Clipboard) -> Option<Register> {
        let text = clip.read()?;
        match &self.last_clip {
            Some((ours, reg)) if *ours == text => Some(reg.clone()),
            _ if text.is_empty() => None,
            _ => Some(Register::from_text(&text)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(rows: &[&[&str]]) -> Register {
        Register {
            shape: Shape::Cells,
            block: rows
                .iter()
                .map(|r| r.iter().map(|s| (*s).to_owned()).collect())
                .collect(),
            shown: None,
            origin: None,
        }
    }

    #[test]
    fn other_apps_get_values_and_puts_keep_formulas() {
        let mut regs = Registers::default();
        let mut clip = MemoryClipboard::default();
        let mut reg = cells(&[&["=1+1", "x"]]);
        reg.shown = Some(vec![vec!["2".into(), "x".into()]]);
        regs.store(None, Kind::Yank, reg.clone(), &mut clip);
        assert_eq!(clip.0.as_deref(), Some("2\tx"));
        assert_eq!(
            regs.get(None, &mut clip),
            Some(reg),
            "our own copy comes back whole"
        );
    }

    #[test]
    fn text_round_trips_through_tsv() {
        let reg = cells(&[&["a", "tab\there", "say \"hi\""], &["two\nlines", "", "z"]]);
        let text = reg.to_text();
        assert_eq!(
            text,
            "a\t\"tab\there\"\t\"say \"\"hi\"\"\"\n\"two\nlines\"\t\tz"
        );
        assert_eq!(Register::from_text(&text), reg);
    }

    #[test]
    fn text_without_tabs_is_one_cell_per_line() {
        assert_eq!(
            Register::from_text("Smith, John\r\nDoe, Jane\n"),
            cells(&[&["Smith, John"], &["Doe, Jane"]])
        );
        assert_eq!(Register::from_text("one"), cells(&[&["one"]]));
    }

    #[test]
    fn yank_uses_the_clipboard_but_delete_does_not() {
        let mut regs = Registers::default();
        let mut clip = MemoryClipboard::default();
        let mut rows = cells(&[&["r"]]);
        rows.shape = Shape::Rows;
        regs.store(None, Kind::Yank, rows.clone(), &mut clip);
        regs.store(None, Kind::Delete, cells(&[&["gone"]]), &mut clip);
        assert_eq!(clip.0.as_deref(), Some("r"));
        assert_eq!(regs.get(None, &mut clip), Some(rows.clone()), "shape kept");
        assert_eq!(regs.get(Some('1'), &mut clip), Some(cells(&[&["gone"]])));
        assert_eq!(regs.get(Some('0'), &mut clip), Some(rows));

        clip.write("from\tanother app");
        assert_eq!(
            regs.get(None, &mut clip),
            Some(cells(&[&["from", "another app"]]))
        );
    }

    #[test]
    fn deletes_shift_through_the_numbered_registers() {
        let mut regs = Registers::default();
        let mut clip = MemoryClipboard::default();
        for t in ["1", "2", "3"] {
            regs.store(None, Kind::Delete, cells(&[&[t]]), &mut clip);
        }
        assert_eq!(regs.get(Some('1'), &mut clip), Some(cells(&[&["3"]])));
        assert_eq!(regs.get(Some('3'), &mut clip), Some(cells(&[&["1"]])));
    }

    #[test]
    fn named_registers_and_appending() {
        let mut regs = Registers::default();
        let mut clip = MemoryClipboard::default();
        regs.store(Some('a'), Kind::Yank, cells(&[&["x"]]), &mut clip);
        regs.store(Some('A'), Kind::Yank, cells(&[&["y"]]), &mut clip);
        assert_eq!(
            regs.get(Some('a'), &mut clip),
            Some(cells(&[&["x"], &["y"]]))
        );
        assert_eq!(clip.0, None, "named registers leave the clipboard alone");
        regs.store(Some('_'), Kind::Delete, cells(&[&["void"]]), &mut clip);
        assert_eq!(regs.get(Some('1'), &mut clip), None);
    }

    #[test]
    fn without_the_clipboard_p_uses_the_last_yank_or_delete() {
        let mut regs = Registers {
            use_clipboard: false,
            ..Registers::default()
        };
        let mut clip = MemoryClipboard::default();
        regs.store(None, Kind::Delete, cells(&[&["d"]]), &mut clip);
        assert_eq!(regs.get(None, &mut clip), Some(cells(&[&["d"]])));
        assert_eq!(clip.0, None);
    }
}
