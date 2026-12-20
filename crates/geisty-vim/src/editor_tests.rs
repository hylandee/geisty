//! Keystroke tests: a sheet, some keys, the expected sheet and cursor.

use std::sync::Arc;

use geisty_core::csv::{CsvTable, DialectHint, HeaderRow};
use geisty_core::doc::Document;
use geisty_core::{CellSource, Cursor, Row};

use super::*;
use crate::key::parse_keys;
use crate::register::MemoryClipboard;

struct T {
    doc: Document,
    clip: MemoryClipboard,
    vim: Vim,
}

/// A sheet from CSV lines joined by `/`: `"a,b/1,2"`.
fn t(sheet: &str) -> T {
    let text = sheet.replace('/', "\n") + "\n";
    let doc = if sheet.is_empty() {
        Document::empty()
    } else {
        let hint = DialectHint {
            delimiter: Some(b','),
        };
        Document::from_table(Arc::new(
            CsvTable::from_bytes(text.into_bytes(), hint).expect("valid test CSV"),
        ))
    };
    T {
        doc,
        clip: MemoryClipboard::default(),
        vim: Vim::default(),
    }
}

/// `rows` rows of 26 `x` cells.
fn full(rows: usize) -> T {
    t(&vec![vec!["x"; 26].join(","); rows].join("/"))
}

impl T {
    fn keys(&mut self, keys: &str) -> Effect {
        let mut env = Env {
            doc: &mut self.doc,
            clipboard: &mut self.clip,
            top_row: Row(0),
            page_rows: 20,
        };
        let mut last = Effect::None;
        for key in parse_keys(keys) {
            last = self.vim.handle(key, &mut env);
        }
        last
    }

    fn at(mut self, row: u32, col: u32) -> Self {
        self.vim.cursor = Cursor::new(row, col);
        self
    }

    /// The sheet back as `/`-joined CSV lines (cells without commas).
    fn sheet(&self) -> String {
        let size = self.doc.size();
        self.doc
            .block(0..size.rows, 0..size.cols)
            .iter()
            .map(|r| r.join(","))
            .collect::<Vec<_>>()
            .join("/")
    }

    fn cursor(&self) -> (u32, u32) {
        (self.vim.cursor.row.0, self.vim.cursor.col.0)
    }
}

/// Starts on `sheet` at `start`, types `keys`, and checks the sheet and
/// cursor.
#[track_caller]
fn check(sheet: &str, start: (u32, u32), keys: &str, expected: &str, cursor: (u32, u32)) {
    let mut t = t(sheet).at(start.0, start.1);
    t.keys(keys);
    assert_eq!(t.sheet(), expected, "sheet after {keys:?}");
    assert_eq!(t.cursor(), cursor, "cursor after {keys:?}");
}

#[track_caller]
fn moves(start: (u32, u32), keys: &str, expected: (u32, u32)) {
    let mut t = full(1000).at(start.0, start.1);
    t.keys(keys);
    assert_eq!(t.cursor(), expected, "keys {keys:?} from {start:?}");
}

// ----- Moving -----

#[test]
fn hjkl_arrows_and_counts() {
    moves((5, 5), "h", (5, 4));
    moves((5, 5), "l", (5, 6));
    moves((5, 5), "k", (4, 5));
    moves((5, 5), "j", (6, 5));
    moves((5, 5), "<Left><Down><Down><Right><Up>", (6, 5));
    moves((0, 0), "3j12l", (3, 12));
    moves((0, 0), "hk", (0, 0));
    moves((0, 0), "5000j99l", (999, 25));
    moves((0, 0), "99999999999999j", (999, 0));
}

#[test]
fn line_and_sheet_motions() {
    moves((4, 10), "0", (4, 0));
    moves((4, 3), "$", (4, 25));
    moves((500, 3), "gg", (0, 3));
    moves((5, 3), "G", (999, 3));
    moves((0, 3), "42G", (41, 3));
    moves((0, 3), "42gg", (41, 3));
    moves((5, 5), "gxj", (6, 5));
    moves((0, 0), "5<Esc>j", (1, 0));
}

#[test]
fn page_motions_use_screen_height() {
    moves((0, 0), "<C-d>", (10, 0));
    moves((50, 0), "<C-u>", (40, 0));
    moves((0, 0), "<C-f>", (20, 0));
    moves((50, 0), "<C-b>", (30, 0));
    moves((0, 0), "2<C-f><PageDown>", (60, 0));
}

#[test]
fn data_motions_take_counts() {
    let mut t = t("x,,x,,x,,x,,x");
    t.keys("3w");
    assert_eq!(t.cursor(), (0, 6));
    t.keys("2b");
    assert_eq!(t.cursor(), (0, 2));
}

#[test]
fn empty_sheet_keeps_cursor_at_origin() {
    let mut t = t("");
    t.keys("jjlG$w}");
    assert_eq!(t.cursor(), (0, 0));
}

#[test]
fn jumps_go_back_and_forward() {
    let mut t = full(1000).at(5, 2);
    t.keys("G");
    t.keys("gg");
    t.keys("<C-o>");
    assert_eq!(t.cursor(), (999, 2));
    t.keys("<C-o>");
    assert_eq!(t.cursor(), (5, 2));
    t.keys("<C-o>");
    assert_eq!(t.cursor(), (5, 2), "nothing older");
    t.keys("<Tab>");
    assert_eq!(t.cursor(), (999, 2));
    t.keys("<C-i>");
    assert_eq!(t.cursor(), (0, 2));
    t.keys(":500<CR>3j<C-o>");
    assert_eq!(t.cursor(), (0, 2), ":N is a jump, j is not");
}

// ----- Editing cells -----

#[test]
fn insert_and_append_edit_the_cell() {
    check("a,b/1,2", (1, 1), "i9<Esc><Esc>", "a,b/1,92", (1, 1));
    check("a,b/1,2", (1, 1), "a9<Esc><Esc>", "a,b/1,29", (1, 1));
    check("a,b/1,2", (0, 0), "a!<CR>", "a!,b/1,2", (1, 0));
    check("a,b/1,2", (0, 0), "ix<Tab>", "xa,b/1,2", (0, 1));
}

#[test]
fn the_cell_editor_has_its_own_normal_mode() {
    check(
        "hello world",
        (0, 0),
        "i<Esc>wcwthere<Esc><Esc>",
        "hello there",
        (0, 0),
    );
    let mut t = t("a");
    t.keys("ix");
    assert_eq!(t.vim.mode_label(), "-- INSERT --");
    t.keys("<Esc>");
    assert_eq!(t.vim.mode_label(), "-- EDIT --");
    assert!(t.vim.editing().is_some());
    t.keys("<Esc>");
    assert_eq!(t.vim.mode_label(), "");
    assert_eq!(t.sheet(), "xa");
}

#[test]
fn cancelling_an_edit_changes_nothing() {
    check("a,b", (0, 1), "ixyz<C-c>", "a,b", (0, 1));
    check("a,b", (0, 1), "sxyz<C-c>", "a,b", (0, 1));
    check("a,b/c,d", (0, 0), "oxyz<C-c>", "a,b/c,d", (0, 0));
    let mut t = t("a,b");
    t.keys("sx<C-c>u");
    assert_eq!(t.sheet(), "a,b", "and leaves nothing to undo");
}

#[test]
fn change_commands_clear_then_edit() {
    check("a,b,c", (0, 0), "s1<CR>", "1,b,c", (1, 0));
    check("a,b,c", (0, 0), "2s1<Esc><Esc>", "1,,c", (0, 0));
    check("a,b,c/d,e,f", (0, 1), "C1<Esc><Esc>", "a,1,/d,e,f", (0, 1));
    check("a,b,c/d,e,f", (0, 1), "S1<Esc><Esc>", ",1,/d,e,f", (0, 1));
    check("a,b,c/d,e,f", (0, 1), "cc1<Esc><Esc>", ",1,/d,e,f", (0, 1));
    check("a,b,,c", (0, 0), "cw1<Esc><Esc>", "1,,,c", (0, 0));
}

#[test]
fn open_inserts_a_row_and_edits_it() {
    check("a/b", (0, 0), "onew<Esc><Esc>", "a/new/b", (1, 0));
    check("a/b", (1, 0), "Onew<Esc><Esc>", "a/new/b", (1, 0));
    check("a/b", (1, 0), "onew<CR>", "a/b/new", (3, 0));
}

#[test]
fn editing_an_empty_sheet_grows_it() {
    check("", (0, 0), "ihello<CR>", "hello", (1, 0));
    let mut t = t("");
    t.keys("ia<Tab>ib<CR>");
    assert_eq!(t.sheet(), "a,b", "Tab steps into a new column");
    assert_eq!(t.cursor(), (1, 1), "and Enter into a new row");
    t.keys("ic<CR>");
    assert_eq!(t.sheet(), "a,b/,c");
}

// ----- Operators -----

#[test]
fn x_and_d_clear_cells_in_the_row() {
    check("a,b,c,d", (0, 1), "x", "a,,c,d", (0, 1));
    check("a,b,c,d", (0, 1), "2x", "a,,,d", (0, 1));
    check("a,b,c,d", (0, 1), "D", "a,,,", (0, 1));
    check("a,b,c,d", (0, 2), "d0", ",,c,d", (0, 0));
    check("a,b,c,d", (0, 1), "d$", "a,,,", (0, 1));
    check("a,b,c,d", (0, 1), "dl", "a,,c,d", (0, 1));
    check("a,b,c,d", (0, 3), "dl", "a,b,c,", (0, 3));
    check("a,b,c,d", (0, 2), "dh", "a,,c,d", (0, 1));
}

#[test]
fn word_operators_follow_runs_of_data() {
    check("a,b,,c,d", (0, 0), "dw", ",,,c,d", (0, 0));
    check("a,b,,c,d", (0, 0), "de", ",,,c,d", (0, 0));
    check("a,b,,c,d", (0, 3), "dw", "a,b,,,", (0, 3));
    check("a,b,,c,d", (0, 4), "db", "a,b,,,d", (0, 3));
}

#[test]
fn vertical_operators_delete_whole_rows() {
    check("1/2/3/4/5", (1, 0), "dd", "1/3/4/5", (1, 0));
    check("1/2/3/4/5", (1, 0), "2dd", "1/4/5", (1, 0));
    check("1/2/3/4/5", (1, 0), "dj", "1/4/5", (1, 0));
    check("1/2/3/4/5", (2, 0), "dk", "1/4/5", (1, 0));
    check("1/2/3/4/5", (2, 0), "dG", "1/2", (1, 0));
    check("1/2/3/4/5", (2, 0), "dgg", "4/5", (0, 0));
    check("1/2/3", (2, 0), "dd", "1/2", (1, 0));
    check("1/2/3", (0, 0), "dir", "2/3", (0, 0));
}

#[test]
fn column_operators() {
    check("a,b,c/1,2,3", (0, 1), "dc", "a,c/1,3", (0, 1));
    check("a,b,c/1,2,3", (0, 0), "d2c", "c/3", (0, 0));
    check("a,b,c/1,2,3", (1, 2), "dac", "a,b/1,2", (1, 1));
    check("a,b,c/1,2,3", (0, 0), "ycp", "a,a,b,c/1,1,2,3", (0, 1));
    check("a,b,c/1,2,3", (0, 2), "ycP", "a,b,c,c/1,2,3,3", (0, 2));
}

#[test]
fn yank_and_put_rows() {
    check("1/2/3", (0, 0), "yyp", "1/1/2/3", (1, 0));
    check("1/2/3", (1, 0), "yyP", "1/2/2/3", (1, 0));
    check("1/2/3", (0, 0), "yj2p", "1/1/2/1/2/2/3", (1, 0));
    check("1/2/3", (0, 0), "yGGp", "1/2/3/1/2/3", (3, 0));
}

#[test]
fn yank_and_put_cells_overwrite() {
    check("a,b,c/1,2,3", (0, 0), "yljp", "a,b,c/a,2,3", (1, 0));
    check("a,b,c/1,2,3", (0, 0), "y2ljp", "a,b,c/a,b,3", (1, 0));
    check("a,b,,c", (0, 0), "yejjp", "a,b,,c", (0, 0));
}

#[test]
fn ip_selects_the_block_of_data_around_the_cursor() {
    let mut t = t("a,b,,z/c,d,,z/,,,z/e,f,,z").at(1, 1);
    t.keys("yip");
    assert_eq!(t.cursor(), (0, 0));
    assert_eq!(t.clip.0.as_deref(), Some("a\tb\nc\td"));
}

#[test]
fn deleting_does_not_clobber_what_was_yanked() {
    let mut t = t("1/2/3");
    t.keys("yyjddp");
    assert_eq!(
        t.sheet(),
        "1/3/1",
        "p puts the yanked row, not the deleted one"
    );
    t.keys("\"1p");
    assert_eq!(t.sheet(), "1/3/1/2", "\"1 has the deleted row");
}

#[test]
fn named_registers() {
    let mut t = t("1/2/3");
    t.keys("\"ayyj\"Ayy");
    t.keys("G\"ap");
    assert_eq!(t.sheet(), "1/2/3/1/2");
    assert_eq!(t.clip.0, None, "named registers leave the clipboard alone");
    t.keys("\"_dd");
    assert_eq!(t.sheet(), "1/2/3/2");
    assert_eq!(
        t.keys("\"1p"),
        Effect::Message("Nothing in register 1".into()),
        "the black hole register kept the delete out of \"1"
    );
}

#[test]
fn clipboard_off_makes_p_use_the_last_delete() {
    let mut t = t("1/2/3");
    t.keys(":set clipboard=<CR>ddp");
    assert_eq!(t.sheet(), "2/1/3");
}

#[test]
fn system_clipboard_copy_cut_and_paste() {
    let mut t = t("a,b/c,d");
    t.keys("<D-c>j<D-v>");
    assert_eq!(t.sheet(), "a,b/a,d");
    assert_eq!(t.clip.0.as_deref(), Some("a"));
    t.keys("l<D-x>");
    assert_eq!(t.sheet(), "a,b/a,");
    assert_eq!(t.clip.0.as_deref(), Some("d"));

    t.clip.0 = Some("x\ty\nz\tw\n".into());
    t.keys("gg0p");
    assert_eq!(t.sheet(), "x,y/z,w", "text from other apps splits on tabs");
}

#[test]
fn yanked_rows_go_to_the_clipboard_as_tsv() {
    let mut t = t("a,b/c,d");
    t.keys("yj");
    assert_eq!(t.clip.0.as_deref(), Some("a\tb\nc\td"));
}

// ----- Visual mode -----

#[test]
fn visual_cells_yank_delete_and_change() {
    let mut t = t("a,b,c/d,e,f/g,h,i").at(0, 1);
    t.keys("vjly");
    assert_eq!(t.clip.0.as_deref(), Some("b\tc\ne\tf"));
    assert_eq!(t.cursor(), (0, 1));
    t.keys("vjd");
    assert_eq!(t.sheet(), "a,,c/d,,f/g,h,i");
    t.keys("vjlcX<Esc><Esc>");
    assert_eq!(t.sheet(), "a,X,/d,,/g,h,i");
}

#[test]
fn visual_rows_delete_rows() {
    check("1/2/3/4", (1, 0), "Vjd", "1/4", (1, 0));
    check("1/2/3/4", (1, 0), "Vjoky", "1/2/3/4", (0, 0));
}

#[test]
fn visual_put_replaces_and_a_single_cell_fills() {
    let mut t = t("a,b,c/d,e,f");
    t.keys("yl");
    t.keys("lvjlp");
    assert_eq!(t.sheet(), "a,a,a/d,a,a");
    t.keys("u");
    assert_eq!(t.sheet(), "a,b,c/d,e,f", "one undo step");
}

#[test]
fn visual_mode_switches_and_exits() {
    let mut t = t("a,b");
    t.keys("v");
    assert_eq!(t.vim.mode_label(), "-- VISUAL --");
    t.keys("V");
    assert_eq!(t.vim.mode_label(), "-- VISUAL ROW --");
    let size = t.doc.size();
    assert_eq!(t.vim.selection(size).map(|s| s.cols), Some(0..2));
    t.keys("V");
    assert_eq!(t.vim.mode_label(), "");
    t.keys("vl<Esc>");
    assert_eq!(t.vim.selection(size), None);
    assert_eq!(t.cursor(), (0, 1));
}

// ----- Undo and repeat -----

#[test]
fn undo_redo_and_time_travel() {
    let mut t = t("1/2/3");
    t.keys("ddx");
    assert_eq!(t.sheet(), "/3");
    t.keys("u");
    assert_eq!(t.sheet(), "2/3");
    t.keys("u");
    assert_eq!(t.sheet(), "1/2/3");
    assert_eq!(
        t.keys("u"),
        Effect::Message("Already at oldest change".into())
    );
    t.keys("<C-r>");
    assert_eq!(t.sheet(), "2/3");
    t.keys("u");
    t.keys("jdd");
    assert_eq!(t.sheet(), "1/3");
    t.keys("g-");
    assert_eq!(t.sheet(), "/3", "g- reaches the undone branch");
    t.keys(":earlier 9<CR>");
    assert_eq!(t.sheet(), "1/2/3");
    t.keys(":later 9<CR>");
    assert_eq!(t.sheet(), "1/3");
}

#[test]
fn undo_puts_the_cursor_where_the_change_was() {
    let mut t = t("a,b/c,d").at(1, 1);
    t.keys("ix<CR>gg0");
    t.keys("u");
    assert_eq!(t.cursor(), (1, 1));
}

#[test]
fn dot_repeats_the_last_change() {
    check("a,b,c,d", (0, 0), "x.", ",b,c,d", (0, 0));
    check("a,b,c,d", (0, 0), "xl.", ",,c,d", (0, 1));
    check("1/2/3/4/5", (0, 0), "dd.", "3/4/5", (0, 0));
    check("1/2/3/4/5/6", (0, 0), "dd3.", "5/6", (0, 0));
    check("a/b/c", (0, 0), "a!<CR>.", "a!/b!/c", (2, 0));
    check("a,b", (0, 0), "yl.", "a,b", (0, 0));
}

// ----- Command line -----

#[test]
fn command_line_is_edited_and_cancelled() {
    let mut t = full(10);
    t.keys(":set heax<BS>");
    assert_eq!(t.vim.command_line(), Some("set hea"));
    t.keys("<Esc>");
    assert_eq!(t.vim.command_line(), None);
    t.keys(":<BS>");
    assert_eq!(t.vim.command_line(), None);
    t.keys(":12<C-c>j");
    assert_eq!(t.cursor(), (1, 0));
    t.keys(":jjj<Esc>");
    assert_eq!(
        t.cursor(),
        (1, 0),
        "keys on the command line aren't motions"
    );
}

#[test]
fn colon_number_goes_to_that_row() {
    moves((500, 3), ":42<CR>", (41, 3));
    moves((500, 3), ":0<CR>", (0, 3));
    moves((5, 3), ":99999<CR>", (999, 3));
}

#[test]
fn quitting_and_writing() {
    let mut t = t("a");
    assert_eq!(t.keys(":q<CR>"), Effect::Run(ExCommand::Quit));
    assert_eq!(
        t.keys(":x<CR>"),
        Effect::Run(ExCommand::Quit),
        "nothing to write"
    );
    t.keys("x");
    assert_eq!(
        t.keys(":q<CR>"),
        Effect::Message("E37: No write since last change (add ! to override)".into())
    );
    assert_eq!(t.keys(":q!<CR>"), Effect::Run(ExCommand::Quit));
    let write = |path: Option<&str>, force, quit| {
        Effect::Run(ExCommand::Write {
            path: path.map(str::to_owned),
            force,
            quit,
        })
    };
    assert_eq!(t.keys(":w<CR>"), write(None, false, false));
    assert_eq!(
        t.keys(":w! out file.csv<CR>"),
        write(Some("out file.csv"), true, false)
    );
    assert_eq!(t.keys(":wq<CR>"), write(None, false, true));
    assert_eq!(t.keys(":x<CR>"), write(None, false, true));
}

#[test]
fn set_commands() {
    let mut t = t("a");
    assert_eq!(
        t.keys(":set noheader<CR>"),
        Effect::Run(ExCommand::SetHeader(HeaderRow::Absent))
    );
    assert_eq!(
        t.keys(":se header<CR>"),
        Effect::Run(ExCommand::SetHeader(HeaderRow::Present))
    );
    assert_eq!(
        t.keys(":frob<CR>"),
        Effect::Message("Not an editor command: frob".into())
    );
}

// ----- Limits -----

#[test]
fn huge_yanks_are_refused_but_row_deletes_still_work() {
    let mut t = t(&vec!["x"; 1_000_001].join("/"));
    assert_eq!(
        t.keys("yG"),
        Effect::Message("Too many cells to yank: 1000001 (the limit is 1000000)".into())
    );
    assert!(matches!(t.keys("dG"), Effect::Message(m) if m.starts_with("Deleted 1000001 cells")));
    assert_eq!(t.doc.size().rows, 0);
    t.keys("u");
    assert_eq!(t.doc.size().rows, 1_000_001);
}

// ----- Formulas -----

impl T {
    /// The sheet as shown, after recalculating.
    fn shown(&mut self) -> String {
        self.doc.recalc_now();
        let size = self.doc.size();
        self.doc
            .value_block(0..size.rows, 0..size.cols)
            .iter()
            .map(|r| r.join(","))
            .collect::<Vec<_>>()
            .join("/")
    }

    fn with_header(mut self) -> Self {
        self.doc.set_header(true);
        self
    }
}

#[test]
fn typing_an_equals_sign_makes_a_formula() {
    let mut t = t("price,qty/2,3/4,5").with_header().at(1, 0);
    t.keys("o=sum(price)<Esc><Esc>");
    assert_eq!(t.shown(), "price,qty/2,3/6,/4,5");
    assert_eq!(
        t.sheet(),
        "price,qty/2,3/=sum(price),/4,5",
        "it edits as typed"
    );
    t.keys("a * 10<Esc><Esc>");
    assert_eq!(t.shown(), "price,qty/2,3/60,/4,5");
}

#[test]
fn a_formula_that_doesnt_parse_says_why() {
    let mut t = t("a/1").at(1, 0);
    let effect = t.keys("s=1 +<CR>");
    assert_eq!(
        effect,
        Effect::Message("Formula: unexpected end of formula (at character 4)".into())
    );
    assert_eq!(t.shown(), "a/#SYNTAX");
}

#[test]
fn col_makes_a_column_formula() {
    let mut t = t("price,qty/2,3/4,5").with_header();
    t.keys(":col total = price * qty<CR>");
    assert_eq!(t.shown(), "price,qty,total/2,3,6/4,5,20");
    assert_eq!(t.cursor(), (0, 2), "on the new column");
    assert_eq!(
        t.keys(":col total<CR>"),
        Effect::Message(":col total = price * qty".into())
    );
    t.keys("js9<Esc><Esc>");
    assert_eq!(
        t.shown(),
        "price,qty,total/2,3,6/4,5,20",
        "computed cells stay"
    );
    t.keys("u");
    assert_eq!(t.shown(), "price,qty/2,3/4,5");
}

#[test]
fn editing_a_computed_cell_says_where_its_value_comes_from() {
    let mut t = t("price/2").with_header();
    t.keys(":col {double} = price * 2<CR>");
    assert_eq!(
        t.keys("ji"),
        Effect::Message(
            "double is computed by :col double = price * 2 (:col! double removes it)".into()
        )
    );
    t.keys("x");
    assert_eq!(t.shown(), "price,double/2,4", "x leaves it alone");
    t.keys(":col! double<CR>");
    assert_eq!(t.shown(), "price,double/2,");
    assert_eq!(
        t.keys(":col nope = 1 +<CR>"),
        Effect::Message("E: unexpected end of formula (at character 4)".into())
    );
}

#[test]
fn yanking_formulas_puts_formulas_and_copies_values_out() {
    let mut t = t("a,b/1,=a*2").with_header();
    // The test sheet comes from a file, so "=a*2" there is text: type it.
    t.keys("jls=a * 2<Esc><Esc>");
    t.shown();
    t.keys("yy");
    assert_eq!(t.clip.0.as_deref(), Some("1\t2"), "other apps get values");
    t.keys("p");
    assert_eq!(t.sheet(), "a,b/1,=a * 2/1,=a * 2");
    assert_eq!(t.shown(), "a,b/1,2/1,2");
}

#[test]
fn text_from_the_file_that_looks_like_a_formula_stays_text() {
    let mut t = t("=1+1").at(0, 0);
    assert_eq!(t.sheet(), "'=1+1");
    t.keys("yyp");
    assert_eq!(t.shown(), "=1+1/=1+1");
}

#[test]
fn putting_a_yanked_formula_moves_its_relative_references() {
    let mut t = t("x,y/1,/2,/3,").with_header().at(1, 1);
    t.keys("s=A2 * 10 + $A$2<Esc><Esc>");
    t.keys("yljp");
    assert_eq!(t.sheet(), "x,y/1,=A2 * 10 + $A$2/2,=A3 * 10 + $A$2/3,");
    assert_eq!(t.shown(), "x,y/1,11/2,21/3,");
    t.keys("kyyjp");
    assert_eq!(
        t.sheet(),
        "x,y/1,=A2 * 10 + $A$2/2,=A3 * 10 + $A$2/1,=A4 * 10 + $A$2/3,",
        "a yanked row moves by the rows between"
    );
    t.keys("gg0jlylkp");
    assert_eq!(t.sheet().split('/').next(), Some("x,=A1 * 10 + $A$2"));
    t.keys("js=A1<Esc><Esc>ylkp");
    assert_eq!(t.sheet().split('/').next(), Some("x,=#REF"), "off the top");
    assert_eq!(t.shown().split('/').next(), Some("x,#REF"));
}

#[test]
fn a_count_fills_down_like_a_spreadsheet() {
    let mut t = t("a,b/1,=A1 * 2/2,/3,").at(1, 1);
    t.keys("s=A2 * 2<Esc><Esc>");
    t.keys("yy2p");
    assert_eq!(t.sheet(), "a,b/1,=A2 * 2/1,=A3 * 2/1,=A4 * 2/2,/3,");
}

#[test]
fn deleting_and_putting_keeps_references_as_they_were() {
    let mut t = t("a,b/1,/2,").at(1, 1);
    t.keys("s=A2 + 1<Esc><Esc>");
    t.keys("dd\"1p");
    assert_eq!(t.sheet(), "a,b/2,/1,=A2 + 1");
    assert_eq!(t.shown(), "a,b/2,/1,3");
}
