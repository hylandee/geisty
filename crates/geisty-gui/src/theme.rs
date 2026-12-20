//! Colours. M0 ships one dark theme; light/dark following the system comes
//! with config (M6).

/// An RGBA colour with components in 0..=1 (sRGB-encoded, straight alpha).
pub type Rgba = [f32; 4];

/// Colours used by the grid renderer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// Window background (also the cell background).
    pub background: Rgba,
    /// Cell text.
    pub text: Rgba,
    /// Grid lines between cells.
    pub grid_line: Rgba,
    /// Column header and row gutter background.
    pub header_bg: Rgba,
    /// Column header and row gutter text.
    pub header_text: Rgba,
    /// Header cell of the cursor's row/column.
    pub header_active_bg: Rgba,
    /// Cursor cell fill.
    pub cursor_fill: Rgba,
    /// Cursor cell border.
    pub cursor_border: Rgba,
    /// Status line background.
    pub status_bg: Rgba,
    /// Status line text.
    pub status_text: Rgba,
    /// Background of pinned rows (the header row).
    pub pinned_bg: Rgba,
    /// Line under the pinned rows.
    pub pinned_rule: Rgba,
    /// Visual selection fill.
    pub selection_fill: Rgba,
    /// Background of the cell editor.
    pub edit_bg: Rgba,
    /// The editor's caret in insert mode.
    pub caret: Rgba,
    /// The editor's caret in its normal mode, over a character.
    pub caret_block: Rgba,
}

const fn hex(rgb: u32) -> Rgba {
    #[expect(clippy::cast_precision_loss, reason = "a u8 value is exact in f32")]
    const fn ch(v: u32) -> f32 {
        (v & 0xff) as f32 / 255.0
    }
    [ch(rgb >> 16), ch(rgb >> 8), ch(rgb), 1.0]
}

impl Theme {
    /// The default dark theme.
    pub const DARK: Self = Self {
        background: hex(0x1d_1f_23),
        text: hex(0xd8_dc_e2),
        grid_line: hex(0x2c_2f_35),
        header_bg: hex(0x25_28_2d),
        header_text: hex(0x8b_92_9c),
        header_active_bg: hex(0x34_3a_44),
        cursor_fill: [0.30, 0.55, 0.95, 0.18],
        cursor_border: hex(0x4d_8c_f2),
        status_bg: hex(0x25_28_2d),
        status_text: hex(0xb8_bf_c9),
        pinned_bg: hex(0x23_27_2e),
        pinned_rule: hex(0x4a_50_5a),
        selection_fill: [0.30, 0.55, 0.95, 0.30],
        edit_bg: hex(0x2b_30_38),
        caret: hex(0xe6_ea_ef),
        caret_block: [0.85, 0.88, 0.92, 0.45],
    };
}
