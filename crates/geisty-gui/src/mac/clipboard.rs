//! The system clipboard (`NSPasteboard`).

use geisty_vim::Clipboard;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString, NSPasteboardTypeTabularText};
use objc2_foundation::NSString;

/// The general pasteboard, as plain text. Writes also offer the text as
/// tab-separated values, so spreadsheets paste it into cells.
#[derive(Debug, Default)]
pub(crate) struct Pasteboard;

impl Clipboard for Pasteboard {
    fn read(&mut self) -> Option<String> {
        let board = NSPasteboard::generalPasteboard();
        // SAFETY: NSPasteboardTypeString is an immutable framework constant.
        let kind = unsafe { NSPasteboardTypeString };
        board.stringForType(kind).map(|s| s.to_string())
    }

    fn write(&mut self, text: &str) {
        let board = NSPasteboard::generalPasteboard();
        // SAFETY: both are immutable framework constants.
        let (plain, tabular) = unsafe { (NSPasteboardTypeString, NSPasteboardTypeTabularText) };
        let text = NSString::from_str(text);
        board.clearContents();
        board.setString_forType(&text, plain);
        board.setString_forType(&text, tabular);
    }
}
