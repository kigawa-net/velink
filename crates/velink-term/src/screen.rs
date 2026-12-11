//! Terminal screen: grid of cells, cursor, scrollback and SGR attributes.
//!
//! The grid is always `cols x rows`. Lines scrolled off the top go into a
//! bounded scrollback buffer. Coordinates are 0-based; the cursor is
//! clamped into the grid on every operation.

use crate::vt::{Attributes, Op};

/// A 256-color ANSI index (0-7 normal, 8-15 bright). `None` is the default.
/// A terminal color: default, palette index, or direct RGB.
///
/// `Indexed` covers the full 0-255 ANSI palette (0-7 normal, 8-15 bright,
/// 16-231 6x6x6 cube, 232-255 grayscale ramp). Stored per cell so the
/// shell can render it without re-parsing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    /// Terminal default (theme foreground/background).
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Mouse reporting mode selected by DECSET 1000/1002/1003.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseMode {
    /// No reports: the application never sees the pointer.
    #[default]
    Off,
    /// 1000: button press and release only.
    Press,
    /// 1002: buttons plus motion while one is held.
    Drag,
    /// 1003: buttons plus any motion.
    Motion,
}

/// Cursor rendering shape (DECSCUSR). The blink bit is tracked
/// separately on the screen; see [`Screen::cursor_blink`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

/// One literal search hit: buffer line (`0..` over scrollback, then the
/// live grid), starting cell column, and length in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub line: usize,
    pub col: usize,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub bold: bool,
    pub dim: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikethrough: bool,
    pub fg: Color,
    pub bg: Color,
    /// Underline color (SGR 58). `Default` follows the text color.
    pub ul: Color,
    /// Blinking text (SGR 5/6). The shell hides it on the off phase.
    pub blink: bool,
    /// Concealed text (SGR 8). The shell paints the background but
    /// never the glyphs; selection and search still see the text.
    pub conceal: bool,
    /// Overline (SGR 53). Drawn like the underline, at the top.
    pub overline: bool,
    /// Hyperlink from OSC 8, as an index into the screen's link table.
    /// `None` is plain text; scrolling moves cells with their links.
    pub link: Option<u32>,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            bold: false,
            dim: false,
            blink: false,
            conceal: false,
            overline: false,
            underline: false,
            inverse: false,
            strikethrough: false,
            fg: Color::Default,
            bg: Color::Default,
            ul: Color::Default,
            link: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub struct Screen {
    cols: usize,
    rows: usize,
    grid: Vec<Vec<Cell>>,
    cursor: Cursor,
    attrs: Attributes,
    scrollback: Vec<Vec<Cell>>,
    scrollback_limit: usize,
    /// Lines scrolled up from the live view. 0 means following the bottom.
    scroll_offset: usize,
    /// Last window title from OSC 0/1/2. None until the application sets one.
    title: Option<String>,
    /// Saved titles from `CSI 22 t`. `CSI 23 t` restores the newest.
    title_stack: Vec<String>,
    /// Bracketed paste mode (DEC 2004). When the application enables it,
    /// pasted text is wrapped in `ESC [ 200 ~` ... `ESC [ 201 ~`.
    bracketed_paste: bool,
    /// Cursor visibility (DECTCEM ?25). Full-screen apps hide it.
    cursor_visible: bool,
    /// Cursor shape (DECSCUSR). TUI apps switch it per editing mode.
    cursor_shape: CursorShape,
    /// Cursor blink (DECSCUSR odd values: 0/1/3/5). On by default, the
    /// way hardware terminals blink until the application asks for
    /// steady (2/4/6).
    cursor_blink: bool,
    /// Automatic line wrap (DECAWM ?7, on by default).
    autowrap: bool,
    /// Application cursor keys (DECCKM ?1). Full-screen apps send `SS3`
    /// (`ESC O A`) for arrows instead of `CSI A`.
    app_cursor_keys: bool,
    /// Insert/replace mode (IRM 4). While set, printed characters push
    /// the rest of the line right instead of overwriting it.
    insert_mode: bool,
    /// Last printed graphic character, for REP (`CSI b`). `None` until
    /// the first print and after a full reset.
    last_char: Option<char>,
    /// Tab stops by column (HTS / TBC). Defaults to every 8 columns.
    tab_stops: Vec<bool>,
    /// Mouse reporting mode (DECSET 1000/1002/1003).
    mouse_mode: MouseMode,
    /// SGR mouse encoding (DECSET 1006) instead of the legacy byte form.
    mouse_sgr: bool,
    /// Focus reporting (DECSET 1004): tell the application `ESC [ I` on
    /// focus in and `ESC [ O` on focus out.
    focus_report: bool,
    /// Origin mode (DECOM ?6): cursor addressing is relative to the top
    /// of the scroll region and cannot leave it.
    origin_mode: bool,
    /// Synchronized output (DEC 2026). The shell draws every frame
    /// atomically, so this is tracked (and reported) but needs no
    /// extra rendering work.
    sync_updates: bool,
    /// Palette overrides from `OSC 4` (`None` means the built-in color).
    palette: [Option<[u8; 3]>; 256],
    /// Hyperlink currently open from `OSC 8`, as a link table index.
    current_link: Option<u32>,
    /// Interned hyperlink targets, deduplicated. Capped so a runaway
    /// application cannot grow memory without bound.
    link_table: Vec<String>,
    /// Default foreground override from `OSC 10`.
    default_fg: Option<[u8; 3]>,
    /// Default background override from `OSC 11`.
    default_bg: Option<[u8; 3]>,
    /// Alternate screen grid (DEC 1047/1049). Swapped with `grid`
    /// while active so the main screen is preserved underneath.
    alt_grid: Vec<Vec<Cell>>,
    alt_cursor: Cursor,
    /// Whether the alternate screen is currently shown.
    use_alt: bool,
    /// Cursor saved by 1048/1049, restored on exit.
    saved_cursor: Cursor,
    /// Top of the scroll region (DECSTBM). 0-based, inclusive.
    scroll_top: usize,
    /// Bottom of the scroll region (DECSTBM). 0-based, inclusive.
    scroll_bottom: usize,
}

impl Screen {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            grid: vec![vec![Cell::default(); cols]; rows],
            cursor: Cursor { row: 0, col: 0 },
            attrs: Attributes::default(),
            scrollback: Vec::new(),
            scrollback_limit: 1000,
            scroll_offset: 0,
            title: None,
            title_stack: Vec::new(),
            bracketed_paste: false,
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            cursor_blink: true,
            autowrap: true,
            app_cursor_keys: false,
            insert_mode: false,
            last_char: None,
            tab_stops: default_tab_stops(cols),
            mouse_mode: MouseMode::Off,
            mouse_sgr: false,
            focus_report: false,
            origin_mode: false,
            sync_updates: false,
            palette: [None; 256],
            current_link: None,
            link_table: Vec::new(),
            default_fg: None,
            default_bg: None,
            alt_grid: vec![vec![Cell::default(); cols]; rows],
            alt_cursor: Cursor { row: 0, col: 0 },
            use_alt: false,
            saved_cursor: Cursor { row: 0, col: 0 },
            scroll_top: 0,
            scroll_bottom: rows - 1,
        }
    }

    /// Last window title from OSC 0/2. None until the application sets one.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Whether the application enabled bracketed paste (DEC 2004).
    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    /// Whether the cursor is shown (DECTCEM ?25, on by default).
    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// Cursor shape requested by the application (DECSCUSR).
    pub fn cursor_shape(&self) -> CursorShape {
        self.cursor_shape
    }

    /// Whether the cursor blinks (DECSCUSR 0/1/3/5). The shell hides it
    /// on the off phase of the same 1 Hz wave as blinking text.
    pub fn cursor_blink(&self) -> bool {
        self.cursor_blink
    }

    /// Whether text wraps at the right edge (DECAWM ?7, on by default).
    pub fn autowrap(&self) -> bool {
        self.autowrap
    }

    /// Whether cursor addressing is relative to the scroll region.
    pub fn origin_mode(&self) -> bool {
        self.origin_mode
    }

    /// Palette override for an index (`OSC 4`), if the application set one.
    pub fn palette_override(&self, index: u8) -> Option<[u8; 3]> {
        self.palette[index as usize]
    }

    /// Default foreground override (`OSC 10`), if set.
    pub fn default_fg_override(&self) -> Option<[u8; 3]> {
        self.default_fg
    }

    /// Default background override (`OSC 11`), if set.
    pub fn default_bg_override(&self) -> Option<[u8; 3]> {
        self.default_bg
    }

    /// Whether the application asked for focus reports (DECSET 1004).
    pub fn focus_report(&self) -> bool {
        self.focus_report
    }

    /// Whether synchronized output is active (DEC 2026).
    pub fn sync_updates(&self) -> bool {
        self.sync_updates
    }

    /// Look up an interned hyperlink target (`None` for a bad index).
    pub fn link_uri(&self, id: u32) -> Option<&str> {
        self.link_table.get(id as usize).map(String::as_str)
    }

    /// Intern a hyperlink target, deduplicating repeats. Past the cap
    /// the URI is dropped (`None` renders plain text) instead of
    /// growing the table forever.
    fn intern_link(&mut self, uri: &str) -> Option<u32> {
        if let Some(id) = self.link_table.iter().position(|known| known == uri) {
            return Some(id as u32);
        }
        if self.link_table.len() >= 256 {
            return None;
        }
        self.link_table.push(uri.to_owned());
        Some(self.link_table.len() as u32 - 1)
    }

    /// Mouse reporting mode the application asked for.
    pub fn mouse_mode(&self) -> MouseMode {
        self.mouse_mode
    }

    /// Whether reports use the SGR form (DECSET 1006).
    pub fn mouse_sgr(&self) -> bool {
        self.mouse_sgr
    }

    /// Whether arrows should be sent as `ESC O A` (DECCKM ?1).
    pub fn app_cursor_keys(&self) -> bool {
        self.app_cursor_keys
    }

    /// Whether printed characters insert rather than overwrite (IRM 4).
    pub fn insert_mode(&self) -> bool {
        self.insert_mode
    }

    /// DECRPM state for a mode: 1 set, 2 reset, 0 not recognized here.
    /// Only the modes this screen tracks report 1 or 2.
    pub fn mode_report_state(&self, private: bool, mode: u16) -> u8 {
        let set = |on: bool| if on { 1 } else { 2 };
        if private {
            match mode {
                1 => set(self.app_cursor_keys),
                6 => set(self.origin_mode),
                7 => set(self.autowrap),
                25 => set(self.cursor_visible),
                1000 => set(self.mouse_mode == MouseMode::Press),
                1002 => set(self.mouse_mode == MouseMode::Drag),
                1003 => set(self.mouse_mode == MouseMode::Motion),
                1004 => set(self.focus_report),
                1006 => set(self.mouse_sgr),
                1047 | 1049 => set(self.use_alt),
                2004 => set(self.bracketed_paste),
                2026 => set(self.sync_updates),
                _ => 0,
            }
        } else {
            match mode {
                4 => set(self.insert_mode),
                _ => 0,
            }
        }
    }

    /// Lines currently scrolled up from the live view. 0 follows output.
    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    /// Scroll the view, clamping to available history. Positive scrolls up.
    /// Returns the applied offset.
    pub fn scroll(&mut self, lines: i32) -> usize {
        let offset = self.scroll_offset as i32 + lines;
        self.scroll_offset = offset.clamp(0, self.scrollback.len() as i32) as usize;
        self.scroll_offset
    }

    /// A row of the *visible* view: scrollback history when scrolled up,
    /// live grid otherwise. Returns `None` past the bottom.
    pub fn visible_line(&self, view_row: usize) -> Option<&[Cell]> {
        if view_row >= self.rows {
            return None;
        }
        let history = self.scrollback.len().saturating_sub(self.scroll_offset);
        let index = history + view_row;
        if index < self.scrollback.len() {
            Some(&self.scrollback[index])
        } else {
            self.grid
                .get(index - self.scrollback.len())
                .map(Vec::as_slice)
        }
    }

    /// Whether the view follows live output (not scrolled up).
    pub fn is_live(&self) -> bool {
        self.scroll_offset == 0
    }

    /// Visible row as trimmed text, like [`Screen::line_text`] but honoring
    /// the scroll offset. Spacer cells are skipped.
    pub fn visible_text(&self, view_row: usize) -> Option<String> {
        self.visible_line(view_row).map(|line| {
            line.iter()
                .filter(|cell| cell.ch != '\0')
                .map(|cell| cell.ch)
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
    }

    /// Text inside a visible-cell rectangle, either corner first.
    /// Wide-character spacers are skipped, each line is right-trimmed,
    /// lines join with `\n`. Out-of-range corners clamp to the cells
    /// that exist.
    pub fn selected_text(&self, a: (usize, usize), b: (usize, usize)) -> String {
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let mut out = String::new();
        for row in start.0..=end.0 {
            let Some(line) = self.visible_line(row) else {
                break;
            };
            let last = line.len().saturating_sub(1);
            let (from, to) = if row == start.0 && row == end.0 {
                (start.1, end.1)
            } else if row == start.0 {
                (start.1, last)
            } else if row == end.0 {
                (0, end.1)
            } else {
                (0, last)
            };
            if row > start.0 {
                out.push('\n');
            }
            let text: String = line
                .iter()
                .enumerate()
                .filter(|(col, cell)| *col >= from && *col <= to && cell.ch != '\0')
                .map(|(_, cell)| cell.ch)
                .collect();
            out.push_str(text.trim_end());
        }
        out
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub fn line(&self, row: usize) -> Option<&[Cell]> {
        self.grid.get(row).map(Vec::as_slice)
    }

    /// Visible text with trailing blanks trimmed, for tests and search.
    /// Visible text with trailing blanks trimmed, for tests and search.
    /// Wide-character spacer cells are skipped.
    pub fn line_text(&self, row: usize) -> Option<String> {
        self.line(row).map(|line| {
            line.iter()
                .filter(|cell| cell.ch != '\0')
                .map(|cell| cell.ch)
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// Set the scroll offset directly, clamped to available history.
    pub fn set_scroll_offset(&mut self, offset: usize) {
        self.scroll_offset = offset.min(self.scrollback.len());
    }

    /// A line of the whole buffer: scrollback first, then the live grid.
    /// `None` past the end.
    pub fn buffer_line(&self, line: usize) -> Option<&[Cell]> {
        if line < self.scrollback.len() {
            Some(&self.scrollback[line])
        } else {
            self.grid
                .get(line - self.scrollback.len())
                .map(Vec::as_slice)
        }
    }

    /// Buffer line count: scrollback plus the live grid.
    pub fn buffer_line_count(&self) -> usize {
        self.scrollback.len() + self.rows
    }

    /// Scroll offset that puts buffer `line` on `view_row`, for jumping
    /// search results into view. Clamped to available history: lines
    /// that cannot reach the row land as close as possible.
    pub fn scroll_offset_for_line(&self, line: usize, view_row: usize) -> usize {
        self.scrollback
            .len()
            .saturating_sub(line.saturating_sub(view_row))
    }

    /// Literal, case-insensitive search over the whole buffer. Columns
    /// are cell columns (wide glyphs cover two); overlapping matches
    /// all count. An empty query matches nothing.
    pub fn search(&self, query: &str) -> Vec<SearchMatch> {
        let needle: Vec<char> = query.to_lowercase().chars().collect();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for line in 0..self.buffer_line_count() {
            let Some(cells) = self.buffer_line(line) else {
                continue;
            };
            // Cell column per character, skipping wide spacers.
            let mut chars: Vec<(usize, char)> = Vec::new();
            for (col, cell) in cells.iter().enumerate() {
                if cell.ch != '\0' {
                    chars.push((col, cell.ch));
                }
            }
            let haystack: Vec<char> = chars
                .iter()
                .map(|(_, ch)| ch.to_lowercase().next().unwrap_or(*ch))
                .collect();
            if haystack.len() < needle.len() {
                continue;
            }
            for i in 0..=(haystack.len() - needle.len()) {
                if haystack[i..].starts_with(&needle) {
                    let (start_col, _) = chars[i];
                    // Lowercase can change character counts in theory;
                    // skip rather than misplace when it does.
                    let Some((end_col, _)) = chars.get(i + needle.len() - 1) else {
                        continue;
                    };
                    out.push(SearchMatch {
                        line,
                        col: start_col,
                        len: end_col - start_col + 1,
                    });
                }
            }
        }
        out
    }

    pub fn apply(&mut self, op: &Op) {
        match op {
            Op::Text(ch) => self.put(*ch),
            Op::Newline => self.newline(),
            Op::Index => self.linefeed(false),
            Op::ReverseIndex => self.reverse_index(),
            Op::CarriageReturn => self.cursor.col = 0,
            Op::Backspace => self.cursor.col = self.cursor.col.saturating_sub(1),
            // The bell leaves no screen state; the shell flashes the
            // pane border straight from the op stream.
            Op::Bell => {}
            Op::Tab => self.tab_forward(1),
            Op::Reset => self.full_reset(),
            // Fill the display with `E` so a misbehaving client's
            // alignment test is easy to spot.
            Op::AlignScreen => {
                for row in self.grid.iter_mut() {
                    row.fill(Cell {
                        ch: 'E',
                        ..Cell::default()
                    });
                }
                self.cursor = Cursor { row: 0, col: 0 };
            }
            Op::SetTabStop => {
                if self.cursor.col < self.cols {
                    self.tab_stops[self.cursor.col] = true;
                }
            }
            Op::ClearTabStop(mode) => match mode {
                // 3 clears every stop; 0 clears the one under the cursor.
                3 => self.tab_stops.iter_mut().for_each(|stop| *stop = false),
                _ => {
                    if self.cursor.col < self.cols {
                        self.tab_stops[self.cursor.col] = false;
                    }
                }
            },
            Op::ForwardTabs(count) => self.tab_forward(*count),
            Op::BackwardTabs(count) => self.tab_backward(*count),
            Op::CursorUp(count) => {
                self.cursor.row = self.cursor.row.saturating_sub(*count as usize)
            }
            Op::CursorDown(count) => {
                self.cursor.row = (self.cursor.row + *count as usize).min(self.rows - 1)
            }
            Op::CursorForward(count) => {
                self.cursor.col = (self.cursor.col + *count as usize).min(self.cols - 1)
            }
            Op::CursorBack(count) => {
                self.cursor.col = self.cursor.col.saturating_sub(*count as usize)
            }
            Op::CursorPosition { row, col } => {
                if self.origin_mode {
                    // Relative to the scroll region, and clamped to it.
                    self.cursor.row = (self.scroll_top + *row as usize).min(self.scroll_bottom);
                } else {
                    self.cursor.row = (*row as usize).min(self.rows - 1);
                }
                self.cursor.col = (*col as usize).min(self.cols - 1);
            }
            Op::EraseDisplay(mode) => self.erase_display(*mode),
            Op::EraseLine(mode) => self.erase_line(*mode),
            Op::InsertLines(count) => self.insert_lines(*count),
            Op::DeleteLines(count) => self.delete_lines(*count),
            Op::InsertChars(count) => self.insert_chars(*count),
            Op::DeleteChars(count) => self.delete_chars(*count),
            Op::EraseChars(count) => self.erase_chars(*count),
            Op::Repeat(count) => {
                // Repeat the last printed character; a no-op when
                // nothing was printed yet.
                if let Some(ch) = self.last_char {
                    for _ in 0..(*count).max(1) {
                        self.put(ch);
                    }
                }
            }
            Op::ScrollUp(count) => self.scroll_region_up(*count),
            Op::ScrollDown(count) => self.scroll_region_down(*count),
            Op::SaveCursor => self.saved_cursor = self.cursor,
            Op::RestoreCursor => self.cursor = self.saved_cursor,
            Op::SetScrollRegion { top, bottom } => self.set_scroll_region(*top, *bottom),
            // Insert/replace mode (IRM): a non-private CSI 4 h/l.
            Op::SetInsertMode(insert) => self.insert_mode = *insert,
            Op::SetAttributes(attrs) => self.attrs = *attrs,
            Op::SetTitle(title) => self.title = Some(title.clone()),
            // Push the current title (empty when unset) and restore the
            // newest one; a pop past empty leaves the title alone.
            Op::PushTitle => self
                .title_stack
                .push(self.title.clone().unwrap_or_default()),
            Op::PopTitle => {
                if let Some(title) = self.title_stack.pop() {
                    self.title = Some(title);
                }
            }
            // Clipboard writes leave no screen state; the shell acts on
            // them straight from the op stream.
            Op::SetClipboard(_) => {}
            // A hyperlink opens over the following text until closed.
            // An SGR reset does not touch it: only `OSC 8 ; ;` closes.
            Op::SetHyperlink(uri) => {
                self.current_link = uri.as_deref().and_then(|u| self.intern_link(u));
            }
            // Queries are answered by the shell straight from the op
            // stream; they leave no screen state.
            Op::RequestDeviceAttributes { .. } => {}
            Op::RequestStatusReport | Op::RequestTextAreaSize | Op::RequestModeReport { .. } => {}
            Op::QueryPalette { .. } | Op::QueryDefaultColor { .. } => {}
            Op::SetPalette { index, rgb } => {
                self.palette[*index as usize] = Some(*rgb);
            }
            Op::SetDefaultColor { code, rgb } => match code {
                10 => self.default_fg = Some(*rgb),
                11 => self.default_bg = Some(*rgb),
                _ => {}
            },
            Op::SetCursorVisible(visible) => self.cursor_visible = *visible,
            Op::SetCursorStyle(style) => {
                self.cursor_shape = match style {
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => CursorShape::Block,
                };
                // Odd values blink (0 is the blinking default); even
                // values above 0 ask for steady.
                self.cursor_blink = !matches!(style, 2 | 4 | 6);
            }
            // The shell answers position reports; the screen keeps state.
            Op::RequestCursorPosition => {}
            Op::DecSet(modes) => self.dec_set(modes),
            Op::DecReset(modes) => self.dec_reset(modes),
        }
    }

    fn dec_set(&mut self, modes: &[u16]) {
        for mode in modes {
            match mode {
                // Alternate screen without clearing (1047) or with
                // clearing (1049); 1048 only saves the cursor. 1049
                // also saves it. Anything else is accepted and ignored.
                1047 => self.enter_alt(false),
                1048 => self.saved_cursor = self.cursor,
                1049 => {
                    self.saved_cursor = self.cursor;
                    self.enter_alt(true);
                }
                // Bracketed paste: the shell wraps pasted text so
                // applications can tell it apart from typed input.
                2004 => self.bracketed_paste = true,
                2026 => self.sync_updates = true,
                25 => self.cursor_visible = true,
                7 => self.autowrap = true,
                1 => self.app_cursor_keys = true,
                1000 => self.mouse_mode = MouseMode::Press,
                1002 => self.mouse_mode = MouseMode::Drag,
                1003 => self.mouse_mode = MouseMode::Motion,
                1006 => self.mouse_sgr = true,
                1004 => self.focus_report = true,
                6 => {
                    self.origin_mode = true;
                    // Entering origin mode homes into the scroll region.
                    self.cursor = Cursor {
                        row: self.scroll_top,
                        col: 0,
                    };
                }
                _ => {}
            }
        }
    }

    fn dec_reset(&mut self, modes: &[u16]) {
        for mode in modes {
            match mode {
                // 1047 just switches back (the swap already restored the
                // main cursor); 1049 additionally restores the saved one.
                1047 => self.exit_alt(false),
                1049 => self.exit_alt(true),
                1048 => self.cursor = self.saved_cursor,
                2004 => self.bracketed_paste = false,
                2026 => self.sync_updates = false,
                25 => self.cursor_visible = false,
                7 => self.autowrap = false,
                1 => self.app_cursor_keys = false,
                1000 | 1002 | 1003 => self.mouse_mode = MouseMode::Off,
                1006 => self.mouse_sgr = false,
                1004 => self.focus_report = false,
                6 => {
                    self.origin_mode = false;
                    // Leaving it homes to the absolute top-left.
                    self.cursor = Cursor { row: 0, col: 0 };
                }
                _ => {}
            }
        }
    }

    /// Show the alternate screen, preserving the main one underneath.
    /// 1049 clears the fresh screen; 1047 leaves previous alt content.
    fn enter_alt(&mut self, clear: bool) {
        if self.use_alt {
            return;
        }
        self.use_alt = true;
        std::mem::swap(&mut self.grid, &mut self.alt_grid);
        std::mem::swap(&mut self.cursor, &mut self.alt_cursor);
        if clear {
            for row in self.grid.iter_mut() {
                row.fill(Cell::default());
            }
            self.cursor = Cursor { row: 0, col: 0 };
        }
        self.scroll_offset = 0;
    }

    /// Return to the main screen. With `restore` (1049), the cursor saved
    /// on entry comes back; otherwise the main cursor kept by the swap.
    fn exit_alt(&mut self, restore: bool) {
        if !self.use_alt {
            return;
        }
        self.use_alt = false;
        std::mem::swap(&mut self.grid, &mut self.alt_grid);
        std::mem::swap(&mut self.cursor, &mut self.alt_cursor);
        if restore {
            self.cursor = self.saved_cursor;
        }
        self.scroll_offset = 0;
    }

    pub fn apply_all<'a>(&mut self, ops: impl IntoIterator<Item = &'a Op>) {
        for op in ops {
            self.apply(op);
        }
    }

    /// Resize preserving the visible content top-left; the cursor is clamped.
    /// Lines that no longer fit are dropped (scrollback keeps history).
    /// Both buffers are resized so switching never sees a stale shape.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        for grid in [&mut self.grid, &mut self.alt_grid] {
            let mut resized = vec![vec![Cell::default(); cols]; rows];
            for (dest, source) in resized.iter_mut().zip(grid.iter()) {
                let width = dest.len().min(source.len());
                dest[..width].copy_from_slice(&source[..width]);
            }
            *grid = resized;
        }
        // Tab stops survive a resize; columns added at the right get the
        // default every-8-columns stops.
        let old_cols = self.tab_stops.len();
        self.tab_stops.resize(cols, false);
        for (col, stop) in self.tab_stops.iter_mut().enumerate().skip(old_cols) {
            *stop = col % 8 == 0;
        }
        self.cols = cols;
        self.rows = rows;
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.cursor.row = self.cursor.row.min(rows - 1);
        self.cursor.col = self.cursor.col.min(cols - 1);
        self.alt_cursor.row = self.alt_cursor.row.min(rows - 1);
        self.alt_cursor.col = self.alt_cursor.col.min(cols - 1);
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    fn put(&mut self, ch: char) {
        // Wrap before writing when the cursor ran past the right edge.
        // With DECAWM off, stay on the last column and overwrite.
        if self.cursor.col >= self.cols {
            if self.autowrap {
                self.cursor.col = 0;
                self.newline();
            } else {
                self.cursor.col = self.cols - 1;
            }
        }
        let width = ch_width(ch).min(self.cols).max(1);
        if self.cursor.col + width > self.cols {
            if self.autowrap {
                self.cursor.col = 0;
                self.newline();
            } else {
                self.cursor.col = self.cols.saturating_sub(width);
            }
        }
        if self.insert_mode {
            // IRM: push the rest of the line right; anything pushed past
            // the right edge falls off.
            let row = &mut self.grid[self.cursor.row];
            row.copy_within(self.cursor.col..self.cols - width, self.cursor.col + width);
            row[self.cursor.col..self.cursor.col + width].fill(Cell::default());
        }
        // Overwriting half of a wide character orphans the other half:
        // clear a spacer cell and the wide character that owns it.
        if self.grid[self.cursor.row][self.cursor.col].ch == '\0' && self.cursor.col > 0 {
            self.grid[self.cursor.row][self.cursor.col - 1] = Cell::default();
        }
        let cell = &mut self.grid[self.cursor.row][self.cursor.col];
        *cell = Cell {
            ch,
            bold: self.attrs.bold,
            dim: self.attrs.dim,
            blink: self.attrs.blink,
            conceal: self.attrs.conceal,
            overline: self.attrs.overline,
            underline: self.attrs.underline,
            inverse: self.attrs.inverse,
            strikethrough: self.attrs.strikethrough,
            fg: self.attrs.fg,
            bg: self.attrs.bg,
            ul: self.attrs.ul,
            link: self.current_link,
        };
        if width == 2 && self.cursor.col + 1 < self.cols {
            // The second column is a spacer, skipped when reading text back.
            self.grid[self.cursor.row][self.cursor.col + 1] = Cell {
                ch: '\0',
                ..Cell::default()
            };
        }
        self.cursor.col += width;
        self.last_char = Some(ch);
    }

    fn newline(&mut self) {
        self.linefeed(true);
    }

    /// Move down, scrolling at the region bottom. With `reset_col` the
    /// cursor also returns to column 0 (newline); without it the column
    /// is kept (index).
    fn linefeed(&mut self, reset_col: bool) {
        if self.cursor.row == self.scroll_bottom {
            // At the bottom of the scroll region: scroll it. A
            // sub-region moves only its own lines.
            self.scroll_up();
        } else if self.cursor.row + 1 >= self.rows {
            // Outside the region on the last line: only a full-screen
            // region scrolls; the cursor holds elsewhere.
            if self.scroll_top == 0 && self.scroll_bottom + 1 >= self.rows {
                self.scroll_up();
            }
        } else {
            self.cursor.row += 1;
        }
        if reset_col {
            self.cursor.col = 0;
        }
    }

    /// Reverse index: move up, scrolling the region down when already
    /// at its top. Column is unchanged.
    fn reverse_index(&mut self) {
        if self.cursor.row == self.scroll_top {
            self.scroll_region_down(1);
        } else {
            self.cursor.row = self.cursor.row.saturating_sub(1);
        }
    }

    /// Set the DECSTBM scroll region from 1-based line numbers (`0`
    /// means the default edge). Invalid ranges are ignored; the cursor
    /// homes to the top of the new region.
    fn set_scroll_region(&mut self, top: u16, bottom: u16) {
        if top == 0 && bottom == 0 {
            self.scroll_top = 0;
            self.scroll_bottom = self.rows - 1;
            // Resetting the region covers the whole screen, so the home
            // is row 0 in either origin mode.
            self.cursor = Cursor { row: 0, col: 0 };
            return;
        }
        let top = (top.max(1) as usize) - 1;
        let bottom = if bottom == 0 {
            self.rows - 1
        } else {
            (bottom.max(1) as usize) - 1
        };
        if top < bottom && bottom < self.rows {
            self.scroll_top = top;
            self.scroll_bottom = bottom;
            self.cursor = Cursor { row: top, col: 0 };
        }
    }

    fn scroll_up(&mut self) {
        if self.scroll_top == 0 && self.scroll_bottom + 1 >= self.rows {
            let top = self.grid.remove(0);
            // The alternate screen scrolls in place and keeps no history.
            if !self.use_alt {
                self.scrollback.push(top);
                if self.scrollback.len() > self.scrollback_limit {
                    let excess = self.scrollback.len() - self.scrollback_limit;
                    self.scrollback.drain(..excess);
                }
            }
            self.grid.push(vec![Cell::default(); self.cols]);
        } else {
            // A sub-region scrolls in place and keeps no history: the
            // top region line falls off and a blank line appears at
            // the region bottom.
            self.grid.remove(self.scroll_top);
            self.grid
                .insert(self.scroll_bottom, vec![Cell::default(); self.cols]);
        }
        // New output takes the view back to live.
        self.scroll_offset = 0;
    }

    /// RIS: back to a freshly started terminal — both buffers cleared,
    /// default modes, default tab stops, no scrollback.
    fn full_reset(&mut self) {
        if self.use_alt {
            self.exit_alt(false);
        }
        let cols = self.cols;
        let rows = self.rows;
        for grid in [&mut self.grid, &mut self.alt_grid] {
            *grid = vec![vec![Cell::default(); cols]; rows];
        }
        self.scrollback.clear();
        self.scroll_offset = 0;
        self.cursor = Cursor { row: 0, col: 0 };
        self.alt_cursor = Cursor { row: 0, col: 0 };
        self.saved_cursor = Cursor { row: 0, col: 0 };
        self.attrs = Attributes::default();
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.tab_stops = default_tab_stops(cols);
        self.title = None;
        self.title_stack.clear();
        self.bracketed_paste = false;
        self.cursor_visible = true;
        self.cursor_shape = CursorShape::Block;
        self.cursor_blink = true;
        self.autowrap = true;
        self.app_cursor_keys = false;
        self.insert_mode = false;
        self.last_char = None;
        self.mouse_mode = MouseMode::Off;
        self.mouse_sgr = false;
        self.focus_report = false;
        self.origin_mode = false;
        self.sync_updates = false;
        self.palette = [None; 256];
        self.current_link = None;
        self.link_table.clear();
        self.default_fg = None;
        self.default_bg = None;
    }

    /// Move right `count` tab stops, stopping at the last column.
    fn tab_forward(&mut self, count: u16) {
        for _ in 0..count.max(1) {
            let next = (self.cursor.col + 1..self.cols)
                .find(|&col| self.tab_stops.get(col).copied().unwrap_or(false));
            self.cursor.col = next.unwrap_or(self.cols.saturating_sub(1));
        }
    }

    /// Move left `count` tab stops, stopping at column 0.
    fn tab_backward(&mut self, count: u16) {
        for _ in 0..count.max(1) {
            let previous = (0..self.cursor.col)
                .rev()
                .find(|&col| self.tab_stops.get(col).copied().unwrap_or(false));
            self.cursor.col = previous.unwrap_or(0);
        }
    }

    fn erase_display(&mut self, mode: u8) {
        match mode {
            // ED 3 drops the scrollback and leaves the visible screen
            // (and the cursor) alone.
            3 => self.scrollback.clear(),
            2 => {
                for row in self.grid.iter_mut() {
                    row.fill(Cell::default());
                }
                self.cursor = Cursor { row: 0, col: 0 };
            }
            1 => {
                for row in 0..=self.cursor.row {
                    let end = if row == self.cursor.row {
                        self.cursor.col + 1
                    } else {
                        self.cols
                    };
                    for cell in self.grid[row].iter_mut().take(end) {
                        *cell = Cell::default();
                    }
                }
            }
            _ => {
                for row in self.cursor.row..self.rows {
                    let start = if row == self.cursor.row {
                        self.cursor.col
                    } else {
                        0
                    };
                    for cell in self.grid[row].iter_mut().skip(start) {
                        *cell = Cell::default();
                    }
                }
            }
        }
    }

    /// Insert blank lines at the cursor row (IL). Lines within the
    /// scroll region shift down; lines pushed past the region bottom
    /// are lost. Ignored when the cursor is outside the region.
    fn insert_lines(&mut self, count: u16) {
        if self.cursor.row < self.scroll_top || self.cursor.row > self.scroll_bottom {
            return;
        }
        let count = (count.max(1) as usize).min(self.scroll_bottom - self.cursor.row + 1);
        for _ in 0..count {
            self.grid.remove(self.scroll_bottom);
            self.grid
                .insert(self.cursor.row, vec![Cell::default(); self.cols]);
        }
        self.cursor.col = 0;
    }

    /// Delete lines at the cursor row (DL). Lines below shift up and
    /// blank lines appear at the region bottom. Ignored outside the
    /// region.
    fn delete_lines(&mut self, count: u16) {
        if self.cursor.row < self.scroll_top || self.cursor.row > self.scroll_bottom {
            return;
        }
        let count = (count.max(1) as usize).min(self.scroll_bottom - self.cursor.row + 1);
        for _ in 0..count {
            self.grid.remove(self.cursor.row);
            self.grid
                .insert(self.scroll_bottom, vec![Cell::default(); self.cols]);
        }
        self.cursor.col = 0;
    }

    /// Insert blank characters at the cursor column (ICH), shifting
    /// the rest of the line right. Cells pushed past the edge are lost.
    fn insert_chars(&mut self, count: u16) {
        let count = (count.max(1) as usize).min(self.cols - self.cursor.col);
        let row = &mut self.grid[self.cursor.row];
        row.copy_within(self.cursor.col..self.cols - count, self.cursor.col + count);
        row[self.cursor.col..self.cursor.col + count].fill(Cell::default());
    }

    /// Delete characters at the cursor column (DCH), shifting the rest
    /// of the line left and filling blanks at the end.
    fn delete_chars(&mut self, count: u16) {
        let count = (count.max(1) as usize).min(self.cols - self.cursor.col);
        let row = &mut self.grid[self.cursor.row];
        row.copy_within(self.cursor.col + count..self.cols, self.cursor.col);
        row[self.cols - count..].fill(Cell::default());
    }

    /// Erase (blank) characters at the cursor column (ECH).
    fn erase_chars(&mut self, count: u16) {
        let count = (count.max(1) as usize).min(self.cols - self.cursor.col);
        let row = &mut self.grid[self.cursor.row];
        row[self.cursor.col..self.cursor.col + count].fill(Cell::default());
    }

    /// Scroll the scroll region up by `count` lines (SU). On a
    /// full-screen region this is a normal scroll (keeps history);
    /// a sub-region moves only its own lines.
    fn scroll_region_up(&mut self, count: u16) {
        if self.scroll_top == 0 && self.scroll_bottom + 1 >= self.rows {
            for _ in 0..count.max(1) {
                self.scroll_up();
            }
            return;
        }
        for _ in 0..count.max(1) {
            self.grid.remove(self.scroll_top);
            self.grid
                .insert(self.scroll_bottom, vec![Cell::default(); self.cols]);
        }
        self.scroll_offset = 0;
    }

    /// Scroll the scroll region down by `count` lines (SD): blank lines
    /// appear at the region top, lines pushed past the bottom are lost.
    fn scroll_region_down(&mut self, count: u16) {
        for _ in 0..count.max(1) {
            self.grid.remove(self.scroll_bottom);
            self.grid
                .insert(self.scroll_top, vec![Cell::default(); self.cols]);
        }
        self.scroll_offset = 0;
    }

    fn erase_line(&mut self, mode: u8) {
        let row = &mut self.grid[self.cursor.row];
        match mode {
            1 => {
                for cell in row.iter_mut().take(self.cursor.col + 1) {
                    *cell = Cell::default();
                }
            }
            2 => row.fill(Cell::default()),
            _ => {
                for cell in row.iter_mut().skip(self.cursor.col) {
                    *cell = Cell::default();
                }
            }
        }
    }
}

/// Display width: CJK wide characters occupy two columns. Anything else,
/// including combining marks, counts as one here.
/// Default tab stops: every 8 columns, including column 0.
fn default_tab_stops(cols: usize) -> Vec<bool> {
    (0..cols).map(|col| col % 8 == 0).collect()
}

fn ch_width(ch: char) -> usize {
    if matches!(ch,
        '\u{1100}'..='\u{115F}'
        | '\u{2E80}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{AC00}'..='\u{D7A3}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FE30}'..='\u{FE4F}'
        | '\u{FF00}'..='\u{FF60}'
        | '\u{FFE0}'..='\u{FFE6}'
        // Emoji with pictographic presentation: they render two cells
        // wide, so leaving them at one would shift everything after.
        | '\u{1F000}'..='\u{1F0FF}'
        | '\u{1F100}'..='\u{1F1FF}' // regional indicators (flags)
        | '\u{1F200}'..='\u{1F2FF}'
        | '\u{1F300}'..='\u{1F5FF}'
        | '\u{1F600}'..='\u{1F64F}'
        | '\u{1F680}'..='\u{1F6FF}'
        | '\u{1F780}'..='\u{1F7FF}'
        | '\u{1F900}'..='\u{1F9FF}'
        | '\u{1FA70}'..='\u{1FAFF}'
        | '\u{231A}'..='\u{231B}'
        | '\u{23E9}'..='\u{23EC}'
        | '\u{23F0}'
        | '\u{23F3}'
        | '\u{25FD}'..='\u{25FE}'
        | '\u{2614}'..='\u{2615}'
        | '\u{2648}'..='\u{2653}'
        | '\u{267F}'
        | '\u{2693}'
        | '\u{26A1}'
        | '\u{26AA}'..='\u{26AB}'
        | '\u{26BD}'..='\u{26BE}'
        | '\u{26C4}'..='\u{26C5}'
        | '\u{26CE}'
        | '\u{26D4}'
        | '\u{26EA}'
        | '\u{26F2}'..='\u{26F3}'
        | '\u{26F5}'
        | '\u{26FA}'
        | '\u{26FD}'
        | '\u{2705}'
        | '\u{270A}'..='\u{270B}'
        | '\u{2728}'
        | '\u{274C}'
        | '\u{274E}'
        | '\u{2753}'..='\u{2755}'
        | '\u{2757}'
        | '\u{2795}'..='\u{2797}'
        | '\u{27B0}'
        | '\u{27BF}'
        | '\u{2B1B}'..='\u{2B1C}'
        | '\u{2B50}'
        | '\u{2B55}'
    ) {
        2
    } else {
        1
    }
}

/// Modifier state for terminal key encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
    };

    /// xterm's modifier parameter: 1 + shift(1) + alt(2) + ctrl(4).
    fn param(self) -> u16 {
        1 + u16::from(self.shift) + 2 * u16::from(self.alt) + 4 * u16::from(self.ctrl)
    }

    fn any(self) -> bool {
        self.ctrl || self.alt || self.shift
    }
}

/// Control byte for `Ctrl+<key>` (`Ctrl+A` is 0x01 ... `Ctrl+Z` is 0x1a),
/// including the punctuation and digit aliases xterm accepts.
fn control_byte(ch: char) -> Option<u8> {
    match ch {
        'a'..='z' | 'A'..='Z' => Some(ch.to_ascii_uppercase() as u8 - b'A' + 1),
        ' ' | '@' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '7' | '/' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

/// Encode a physical key as terminal input bytes.
pub fn encode_key(key: Key) -> Vec<u8> {
    encode_key_mods(key, Modifiers::NONE)
}

/// Encode a key with its modifiers, following xterm conventions:
/// Ctrl+letter becomes a control byte, Alt prefixes ESC, and modified
/// navigation/function keys use `CSI 1;m X` / `CSI n;m ~`.
pub fn encode_key_mods(key: Key, mods: Modifiers) -> Vec<u8> {
    encode_key_mode(key, mods, false)
}

/// Like [`encode_key_mods`], but honoring DECCKM: with application cursor
/// keys on, unmodified arrows and Home/End are sent as `ESC O <letter>`.
pub fn encode_key_mode(key: Key, mods: Modifiers, app_cursor_keys: bool) -> Vec<u8> {
    let alt_prefix = |bytes: &[u8]| -> Vec<u8> {
        if mods.alt {
            let mut out = vec![0x1b];
            out.extend_from_slice(bytes);
            out
        } else {
            bytes.to_vec()
        }
    };
    // Application cursor keys: `ESC O <final>` when nothing is modified.
    let app_key = |final_byte: u8, plain: &[u8]| -> Vec<u8> {
        if app_cursor_keys && !mods.any() {
            vec![0x1b, b'O', final_byte]
        } else if mods.any() {
            format!("\x1b[1;{}{}", mods.param(), final_byte as char).into_bytes()
        } else {
            plain.to_vec()
        }
    };
    // Modified tilde keys: `CSI n ; m ~`.
    let tilde_key = |number: u16| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[{};{}~", number, mods.param()).into_bytes()
        } else {
            format!("\x1b[{}~", number).into_bytes()
        }
    };
    match key {
        Key::Char(ch) => {
            if mods.ctrl {
                if let Some(byte) = control_byte(ch) {
                    let mut out = Vec::new();
                    if mods.alt {
                        out.push(0x1b);
                    }
                    out.push(byte);
                    return out;
                }
            }
            alt_prefix(ch.to_string().as_bytes())
        }
        Key::Enter => alt_prefix(b"\r"),
        Key::Backspace => {
            if mods.ctrl {
                alt_prefix(b"\x08")
            } else {
                alt_prefix(b"\x7f")
            }
        }
        // Shift+Tab is Backtab (`CSI Z`).
        Key::Tab if mods.shift && !mods.ctrl && !mods.alt => b"\x1b[Z".to_vec(),
        Key::Tab => alt_prefix(b"\t"),
        Key::Escape => alt_prefix(b"\x1b"),
        Key::Up => app_key(b'A', b"\x1b[A"),
        Key::Down => app_key(b'B', b"\x1b[B"),
        Key::Right => app_key(b'C', b"\x1b[C"),
        Key::Left => app_key(b'D', b"\x1b[D"),
        Key::Home => app_key(b'H', b"\x1b[H"),
        Key::End => app_key(b'F', b"\x1b[F"),
        Key::Insert => tilde_key(2),
        Key::Delete => tilde_key(3),
        Key::PageUp => tilde_key(5),
        Key::PageDown => tilde_key(6),
        // F1-F4 are SS3 (`ESC O P`) when unmodified.
        Key::F1 => function_key(b'P', mods),
        Key::F2 => function_key(b'Q', mods),
        Key::F3 => function_key(b'R', mods),
        Key::F4 => function_key(b'S', mods),
        Key::F5 => tilde_key(15),
        Key::F6 => tilde_key(17),
        Key::F7 => tilde_key(18),
        Key::F8 => tilde_key(19),
        Key::F9 => tilde_key(20),
        Key::F10 => tilde_key(21),
        Key::F11 => tilde_key(23),
        Key::F12 => tilde_key(24),
    }
}

/// F1-F4: SS3 (`ESC O <final>`) when plain, `CSI 1 ; m <final>` when
/// modified.
fn function_key(final_byte: u8, mods: Modifiers) -> Vec<u8> {
    if mods.any() {
        format!("\x1b[1;{}{}", mods.param(), final_byte as char).into_bytes()
    } else {
        vec![0x1b, b'O', final_byte]
    }
}

/// Encode one mouse report. `button` is the xterm button code — 0/1/2 for
/// left/middle/right, 3 for "no button" (used by releases and motion), 64/65
/// for the wheel — already carrying the +32 motion bit when applicable.
/// `col` and `row` are 0-based cells.
///
/// The legacy form packs everything into single bytes and cannot say which
/// button was released; SGR (`1006`) sends decimal fields and keeps it.
pub fn encode_mouse(sgr: bool, button: u8, col: u16, row: u16, pressed: bool) -> Vec<u8> {
    let (col, row) = (col + 1, row + 1);
    if sgr {
        let final_byte = if pressed { b'M' } else { b'm' };
        format!("\x1b[<{};{};{}{}", button, col, row, final_byte as char).into_bytes()
    } else {
        let code = if pressed { button } else { 3 };
        let byte = |value: u16| (32 + value).min(255) as u8;
        vec![0x1b, b'[', b'M', 32 + code, byte(col), byte(row)]
    }
}

/// Physical keys the shell forwards to the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::Parser;

    fn run(text: &str, cols: usize, rows: usize) -> Screen {
        let mut screen = Screen::new(cols, rows);
        let ops = Parser::new().feed(text.as_bytes());
        screen.apply_all(&ops);
        screen
    }

    #[test]
    fn scrollback_view_shows_history_when_scrolled_up() {
        let mut screen = Screen::new(10, 2);
        let ops = Parser::new().feed(b"one\ntwo\nthree");
        screen.apply_all(&ops);
        // Live view shows the last two lines.
        assert_eq!(screen.visible_text(0), Some("two".to_owned()));
        assert_eq!(screen.visible_text(1), Some("three".to_owned()));
        // Scroll up: the view moves into history.
        assert_eq!(screen.scroll(1), 1);
        assert!(!screen.is_live());
        assert_eq!(screen.visible_text(0), Some("one".to_owned()));
        assert_eq!(screen.visible_text(1), Some("two".to_owned()));
        // Clamped at the available history.
        assert_eq!(screen.scroll(100), 1);
        assert_eq!(screen.scroll(-100), 0);
        assert!(screen.is_live());
    }

    #[test]
    fn alt_screen_preserves_main_and_keeps_no_history() {
        let mut screen = Screen::new(10, 3);
        screen.apply_all(&Parser::new().feed(b"main1\nmain2\n"));
        assert_eq!(screen.visible_text(0), Some("main1".to_owned()));
        // 1049: switch, clear, and remember the cursor.
        screen.apply_all(&Parser::new().feed(b"\x1b[?1049h"));
        assert_eq!(screen.visible_text(0), Some(String::new()));
        assert_eq!(screen.visible_text(1), Some(String::new()));
        screen.apply_all(&Parser::new().feed(b"alt1\nalt2\nalt3\nalt4\n"));
        assert_eq!(screen.scrollback_len(), 0, "alt scrolls in place");
        assert_eq!(screen.visible_text(0), Some("alt3".to_owned()));
        // Exit restores the main screen and its cursor position.
        screen.apply(&Op::DecReset(vec![1049]));
        assert_eq!(screen.visible_text(0), Some("main1".to_owned()));
        assert_eq!(screen.visible_text(1), Some("main2".to_owned()));
        assert_eq!(screen.scrollback_len(), 0);
    }

    #[test]
    fn alt_screen_1047_keeps_content_and_cursor() {
        let mut screen = Screen::new(10, 3);
        screen.apply_all(&Parser::new().feed(b"\x1b[?1047h"));
        screen.apply_all(&Parser::new().feed(b"tmp"));
        screen.apply(&Op::DecReset(vec![1047]));
        assert_eq!(screen.visible_text(0), Some(String::new()));
        // Re-entering 1047 shows the previous alt content, not a blank.
        screen.apply_all(&Parser::new().feed(b"\x1b[?1047h"));
        assert_eq!(screen.visible_text(0), Some("tmp".to_owned()));
        screen.apply(&Op::DecReset(vec![1047]));
    }

    #[test]
    fn resize_keeps_both_buffers_shaped() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b[?1049h"));
        screen.resize(6, 4);
        assert_eq!(screen.cols(), 6);
        assert_eq!(screen.rows(), 4);
        screen.apply(&Op::DecReset(vec![1049]));
        assert_eq!(screen.cols(), 6);
        assert_eq!(screen.rows(), 4);
        assert_eq!(screen.visible_text(3), Some(String::new()));
    }

    #[test]
    fn cursor_shape_and_autowrap_track_dec_modes() {
        let mut screen = Screen::new(5, 2);
        assert_eq!(screen.cursor_shape(), CursorShape::Block);
        assert!(screen.autowrap());
        screen.apply_all(&Parser::new().feed(b"\x1b[4 q"));
        assert_eq!(screen.cursor_shape(), CursorShape::Underline);
        screen.apply_all(&Parser::new().feed(b"\x1b[6 q"));
        assert_eq!(screen.cursor_shape(), CursorShape::Bar);
        screen.apply_all(&Parser::new().feed(b"\x1b[1 q"));
        assert_eq!(screen.cursor_shape(), CursorShape::Block); // Autowrap off keeps the cursor on the last column and overwrites.
        screen.apply_all(&Parser::new().feed(b"\x1b[?7labcdefgh"));
        assert!(!screen.autowrap());
        assert_eq!(screen.line_text(0), Some("abcdh".to_owned()));
        assert_eq!(screen.line_text(1), Some(String::new()));
        screen.apply_all(&Parser::new().feed(b"\x1b[?7h"));
        assert!(screen.autowrap());
    }

    #[test]
    fn cursor_blink_follows_the_decscusr_value() {
        let mut screen = Screen::new(5, 2);
        // Blinking block is the default.
        assert!(screen.cursor_blink());
        // Odd values (and 0) blink; 2/4/6 are steady.
        screen.apply_all(&Parser::new().feed(b"\x1b[0 q"));
        assert!(screen.cursor_blink());
        screen.apply_all(&Parser::new().feed(b"\x1b[3 q"));
        assert!(screen.cursor_blink());
        screen.apply_all(&Parser::new().feed(b"\x1b[2 q"));
        assert!(!screen.cursor_blink());
        screen.apply_all(&Parser::new().feed(b"\x1b[4 q"));
        assert!(!screen.cursor_blink());
        screen.apply_all(&Parser::new().feed(b"\x1b[6 q"));
        assert!(!screen.cursor_blink());
        // A full reset returns to blinking.
        screen.apply(&Op::Reset);
        assert!(screen.cursor_blink());
    }

    #[test]
    fn cursor_visibility_tracks_dec_25() {
        let mut screen = Screen::new(10, 2);
        assert!(screen.cursor_visible());
        screen.apply_all(&Parser::new().feed(b"\x1b[?25l"));
        assert!(!screen.cursor_visible());
        screen.apply_all(&Parser::new().feed(b"\x1b[?25h"));
        assert!(screen.cursor_visible());
        // Interleaved modes keep the flag where they say.
        screen.apply_all(&Parser::new().feed(b"\x1b[?25l\x1b[?1049h"));
        assert!(!screen.cursor_visible());
    }

    #[test]
    fn bracketed_paste_mode_tracks_dec_2004() {
        let mut screen = Screen::new(10, 2);
        assert!(!screen.bracketed_paste());
        screen.apply_all(&Parser::new().feed(b"\x1b[?2004h"));
        assert!(screen.bracketed_paste());
        screen.apply_all(&Parser::new().feed(b"\x1b[?2004l"));
        assert!(!screen.bracketed_paste());
        // Unknown modes do not touch the flag.
        screen.apply_all(&Parser::new().feed(b"\x1b[?25h\x1b[?25l"));
        assert!(!screen.bracketed_paste());
    }

    #[test]
    fn osc_title_is_remembered_on_the_screen() {
        assert_eq!(Screen::new(10, 2).title(), None);
        let screen = run("\x1b]2;top - 80x24\x07", 10, 2);
        assert_eq!(screen.title(), Some("top - 80x24"));
        // Grid content is unaffected by the title sequence.
        assert_eq!(screen.visible_text(0), Some(String::new()));
        // The icon label renames the tab too.
        let screen = run("\x1b]1;icon name\x07", 10, 2);
        assert_eq!(screen.title(), Some("icon name"));
    }

    #[test]
    fn dynamic_colors_land_on_the_screen() {
        let mut screen = Screen::new(10, 2);
        assert_eq!(screen.palette_override(1), None);
        assert_eq!(screen.default_fg_override(), None);
        assert_eq!(screen.default_bg_override(), None);
        screen.apply_all(
            &Parser::new().feed(b"\x1b]4;1;#ff0000\x07\x1b]10;rgb:0/80/0\x07\x1b]11;#000080\x07"),
        );
        assert_eq!(screen.palette_override(1), Some([255, 0, 0]));
        assert_eq!(screen.default_fg_override(), Some([0, 0x80, 0]));
        assert_eq!(screen.default_bg_override(), Some([0, 0, 0x80]));
        // Queries leave state alone; a reset drops every override.
        screen.apply_all(&Parser::new().feed(b"\x1b]4;1;?\x07\x1b]10;?\x07"));
        assert_eq!(screen.palette_override(1), Some([255, 0, 0]));
        screen.apply(&Op::Reset);
        assert_eq!(screen.palette_override(1), None);
        assert_eq!(screen.default_fg_override(), None);
        assert_eq!(screen.default_bg_override(), None);
    }

    #[test]
    fn title_stack_pushes_and_pops() {
        let mut screen = Screen::new(10, 2);
        // Popping an empty stack leaves the title alone.
        screen.apply(&Op::PopTitle);
        assert_eq!(screen.title(), None);
        // Push, rename twice, then unwind back to the start.
        screen.apply_all(&Parser::new().feed(b"\x1b]2;one\x07"));
        screen.apply(&Op::PushTitle);
        screen.apply_all(&Parser::new().feed(b"\x1b]2;two\x07"));
        screen.apply(&Op::PushTitle);
        screen.apply_all(&Parser::new().feed(b"\x1b]2;three\x07"));
        assert_eq!(screen.title(), Some("three"));
        screen.apply(&Op::PopTitle);
        assert_eq!(screen.title(), Some("two"));
        screen.apply(&Op::PopTitle);
        assert_eq!(screen.title(), Some("one"));
        // Empty again: pops are no-ops.
        screen.apply(&Op::PopTitle);
        assert_eq!(screen.title(), Some("one"));
        // A full reset drops the stack with everything else.
        screen.apply(&Op::PushTitle);
        screen.apply(&Op::Reset);
        screen.apply(&Op::PopTitle);
        assert_eq!(screen.title(), None);
    }

    #[test]
    fn new_output_returns_the_view_to_live() {
        let mut screen = Screen::new(10, 2);
        let ops = Parser::new().feed(b"one\ntwo\nthree\n");
        screen.apply_all(&ops);
        screen.scroll(1);
        assert!(!screen.is_live());
        screen.apply(&Op::Newline);
        assert!(screen.is_live());
        assert_eq!(screen.scroll_offset(), 0);
    }

    #[test]
    fn text_wraps_and_scrolls_into_scrollback() {
        let mut screen = Screen::new(4, 2);
        let ops = Parser::new().feed(b"abcdef");
        screen.apply_all(&ops);
        assert_eq!(screen.line_text(0), Some("abcd".to_owned()));
        assert_eq!(screen.line_text(1), Some("ef".to_owned()));
        screen.apply(&Op::Newline);
        assert_eq!(screen.scrollback_len(), 1);
        assert_eq!(screen.line_text(0), Some("ef".to_owned()));
    }

    #[test]
    fn cursor_movement_and_home_work() {
        let screen = run("ab\x1b[1;1HXY", 10, 5);
        assert_eq!(screen.line_text(0), Some("XY".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 2 });
    }

    #[test]
    fn erase_display_clears_and_homes() {
        let screen = run("hello\x1b[2J", 10, 5);
        assert_eq!(screen.line_text(0), Some(String::new()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 0 });
    }

    #[test]
    fn sgr_colors_land_on_cells() {
        let screen = run("\x1b[31mR\x1b[0mN", 10, 5);
        let line = screen.line(0).unwrap();
        assert_eq!(line[0].fg, Color::Indexed(1));
        assert_eq!(line[0].ch, 'R');
        assert_eq!(line[1].fg, Color::Default);
    }

    #[test]
    fn sgr_modifiers_land_on_cells() {
        let screen = run("\x1b[4;7;9mU\x1b[0mN", 10, 5);
        let line = screen.line(0).unwrap();
        assert!(line[0].underline && line[0].inverse && line[0].strikethrough);
        assert!(!line[1].underline && !line[1].inverse && !line[1].strikethrough);
    }

    #[test]
    fn edit_ops_insert_delete_blank_and_scroll() {
        // Line ops: rows ABCDE, insert 2 at row 1, delete 1 at row 3.
        let mut screen = Screen::new(3, 5);
        for (row, ch) in ['A', 'B', 'C', 'D', 'E'].iter().enumerate() {
            screen.apply(&Op::CursorPosition {
                row: row as u16,
                col: 0,
            });
            screen.apply(&Op::Text(*ch));
        }
        screen.apply(&Op::CursorPosition { row: 1, col: 0 });
        screen.apply(&Op::InsertLines(2));
        assert_eq!(screen.line_text(0), Some("A".to_owned()));
        assert_eq!(screen.line_text(1), Some(String::new()));
        assert_eq!(screen.line_text(2), Some(String::new()));
        assert_eq!(screen.line_text(3), Some("B".to_owned()));
        assert_eq!(screen.line_text(4), Some("C".to_owned()));
        screen.apply(&Op::CursorPosition { row: 3, col: 0 });
        screen.apply(&Op::DeleteLines(1));
        assert_eq!(screen.line_text(3), Some("C".to_owned()));
        assert_eq!(screen.line_text(4), Some(String::new()));
        // Char ops on row 0 ("A"): ICH, DCH, ECH.
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::InsertChars(2));
        assert_eq!(screen.line_text(0), Some("  A".to_owned()));
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::Text('Z'));
        screen.apply(&Op::CursorPosition { row: 0, col: 1 });
        screen.apply(&Op::DeleteChars(1));
        assert_eq!(screen.line_text(0), Some("ZA".to_owned()));
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::EraseChars(1));
        assert_eq!(screen.line_text(0), Some(" A".to_owned()));
        // SU/SD move the region; SU on a full region keeps history.
        screen.apply(&Op::ScrollDown(1));
        assert_eq!(screen.line_text(0), Some(String::new()));
        assert_eq!(screen.line_text(4), Some("C".to_owned()));
        screen.apply(&Op::ScrollUp(1));
        assert_eq!(screen.scrollback_len(), 1);
    }

    #[test]
    fn repeat_reprints_the_last_character() {
        let mut screen = Screen::new(10, 2);
        // Nothing printed yet: a no-op, never an error.
        screen.apply(&Op::Repeat(3));
        assert_eq!(screen.line_text(0), Some(String::new()));
        // Repeats the last graphic char with the current attributes.
        screen.apply_all(&Parser::new().feed(b"ab\x1b[3b"));
        assert_eq!(screen.line_text(0), Some("abbbb".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 5 });
        // A fresh reset forgets the character.
        screen.apply(&Op::Reset);
        screen.apply(&Op::Repeat(2));
        assert_eq!(screen.line_text(0), Some(String::new()));
    }

    #[test]
    fn origin_mode_makes_cursor_addressing_relative() {
        let mut screen = Screen::new(10, 6);
        screen.apply_all(&Parser::new().feed(b"\x1b[3;5r"));
        assert_eq!(screen.cursor(), Cursor { row: 2, col: 0 });
        // Absolute addressing while origin mode is off.
        screen.apply_all(&Parser::new().feed(b"\x1b[1;1H"));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 0 });
        // Turning origin mode on homes into the region.
        screen.apply_all(&Parser::new().feed(b"\x1b[?6h"));
        assert!(screen.origin_mode());
        assert_eq!(screen.cursor(), Cursor { row: 2, col: 0 });
        // Rows are now relative to the region top and cannot leave it.
        screen.apply_all(&Parser::new().feed(b"\x1b[1;4H"));
        assert_eq!(screen.cursor(), Cursor { row: 2, col: 3 });
        screen.apply_all(&Parser::new().feed(b"\x1b[99;1H"));
        assert_eq!(screen.cursor(), Cursor { row: 4, col: 0 });
        // The region itself is untouched: rows below it are unreachable.
        screen.apply_all(&Parser::new().feed(b"\x1b[1;1H"));
        assert_eq!(screen.cursor(), Cursor { row: 2, col: 0 });
        // Turning it off homes absolutely again.
        screen.apply_all(&Parser::new().feed(b"\x1b[?6l"));
        assert!(!screen.origin_mode());
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 0 });
        // Reset restores addressing to absolute rows.
        screen.apply_all(&Parser::new().feed(b"\x1b[?6h\x1b[6;1H"));
        assert_eq!(screen.cursor(), Cursor { row: 4, col: 0 });
        screen.apply(&Op::Reset);
        screen.apply_all(&Parser::new().feed(b"\x1b[6;1H"));
        assert_eq!(screen.cursor(), Cursor { row: 5, col: 0 });
    }

    #[test]
    fn scroll_region_confines_scrolling() {
        let mut screen = Screen::new(4, 5);
        // Fill rows 0-4 with their digit.
        for row in 0..5 {
            screen.apply(&Op::CursorPosition {
                row: row as u16,
                col: 0,
            });
            screen.apply(&Op::Text(char::from_digit(row as u32, 10).unwrap()));
        }
        // Region = lines 2-4 (1-based); cursor homes to its top.
        screen.apply_all(&Parser::new().feed(b"\x1b[2;4r"));
        assert_eq!(screen.cursor(), Cursor { row: 1, col: 0 });
        // Three newlines from the region top scroll twice; row 0 and
        // row 4 stay put, and no history is kept for sub-regions.
        screen.apply_all(&Parser::new().feed(b"\n\n\n"));
        assert_eq!(screen.line_text(0), Some("0".to_owned()));
        assert_eq!(screen.line_text(4), Some("4".to_owned()));
        assert_eq!(screen.line_text(1), Some("2".to_owned()));
        assert_eq!(screen.line_text(2), Some("3".to_owned()));
        assert_eq!(screen.line_text(3), Some(String::new()));
        assert_eq!(screen.scrollback_len(), 0);
        // Invalid ranges are ignored; bare `CSI r` resets to full.
        screen.apply_all(&Parser::new().feed(b"\x1b[4;2r"));
        screen.apply_all(&Parser::new().feed(b"\x1b[r"));
        screen.apply_all(&Parser::new().feed(b"\n"));
        assert_eq!(screen.scrollback_len(), 0);
    }

    #[test]
    fn index_keeps_column_and_scrolls_at_region_bottom() {
        let mut screen = Screen::new(10, 3);
        // IND moves down but keeps the column, unlike a newline.
        screen.apply_all(&Parser::new().feed(b"\x1b[5Ghello\x1bD"));
        assert_eq!(screen.cursor(), Cursor { row: 1, col: 9 });
        // At the bottom it scrolls like a newline.
        screen.apply_all(&Parser::new().feed(b"\x1b[3;3H\x1bD"));
        assert_eq!(screen.cursor(), Cursor { row: 2, col: 2 });
        assert_eq!(screen.scrollback_len(), 1);
    }

    #[test]
    fn reverse_index_moves_up_or_scrolls_region_down() {
        let mut screen = Screen::new(4, 5);
        for row in 0..5 {
            screen.apply(&Op::CursorPosition {
                row: row as u16,
                col: 0,
            });
            screen.apply(&Op::Text(char::from_digit(row as u32, 10).unwrap()));
        }
        // Region = lines 2-4 (1-based). RI at its top scrolls the
        // region down; the column is unchanged.
        screen.apply_all(&Parser::new().feed(b"\x1b[2;4r\x1b[2;3H\x1bM"));
        assert_eq!(screen.cursor(), Cursor { row: 1, col: 2 });
        assert_eq!(screen.line_text(0), Some("0".to_owned()));
        assert_eq!(screen.line_text(1), Some(String::new()));
        assert_eq!(screen.line_text(2), Some("1".to_owned()));
        assert_eq!(screen.line_text(4), Some("4".to_owned()));
        assert_eq!(screen.scrollback_len(), 0);
        // Away from the top it just moves up.
        screen.apply_all(&Parser::new().feed(b"\x1b[3;3H\x1bM"));
        assert_eq!(screen.cursor(), Cursor { row: 1, col: 2 });
    }

    #[test]
    fn mouse_modes_track_decsets_and_reports_encode() {
        let mut screen = Screen::new(10, 2);
        assert_eq!(screen.mouse_mode(), MouseMode::Off);
        assert!(!screen.mouse_sgr());
        screen.apply_all(&Parser::new().feed(b"\x1b[?1000h\x1b[?1006h"));
        assert_eq!(screen.mouse_mode(), MouseMode::Press);
        assert!(screen.mouse_sgr());
        screen.apply_all(&Parser::new().feed(b"\x1b[?1000l\x1b[?1002h"));
        assert_eq!(screen.mouse_mode(), MouseMode::Drag);
        screen.apply_all(&Parser::new().feed(b"\x1b[?1002l\x1b[?1003h"));
        assert_eq!(screen.mouse_mode(), MouseMode::Motion);
        screen.apply_all(&Parser::new().feed(b"\x1b[?1003l\x1b[?1006l"));
        assert_eq!(screen.mouse_mode(), MouseMode::Off);
        assert!(!screen.mouse_sgr());
        // RIS drops tracking along with everything else.
        screen.apply_all(&Parser::new().feed(b"\x1b[?1002h\x1b[?1006h"));
        screen.apply(&Op::Reset);
        assert_eq!(screen.mouse_mode(), MouseMode::Off);
        assert!(!screen.mouse_sgr());
        // Legacy encoding packs cells into bytes; SGR keeps them decimal.
        assert_eq!(encode_mouse(false, 0, 0, 0, true), b"\x1b[M !!");
        // A release always reports button 3 in the legacy form.
        assert_eq!(encode_mouse(false, 0, 4, 9, false), b"\x1b[M#%*");
        assert_eq!(encode_mouse(true, 0, 4, 9, true), b"\x1b[<0;5;10M");
        assert_eq!(encode_mouse(true, 0, 4, 9, false), b"\x1b[<0;5;10m");
        assert_eq!(encode_mouse(true, 64, 1, 2, true), b"\x1b[<64;2;3M");
    }

    #[test]
    fn focus_reporting_tracks_decset_1004() {
        let mut screen = Screen::new(10, 2);
        assert!(!screen.focus_report());
        screen.apply_all(&Parser::new().feed(b"\x1b[?1004h"));
        assert!(screen.focus_report());
        screen.apply_all(&Parser::new().feed(b"\x1b[?1004l"));
        assert!(!screen.focus_report());
        // RIS drops it with everything else.
        screen.apply_all(&Parser::new().feed(b"\x1b[?1004h"));
        screen.apply(&Op::Reset);
        assert!(!screen.focus_report());
    }

    #[test]
    fn sync_output_mode_is_tracked_and_reported() {
        let mut screen = Screen::new(10, 2);
        assert!(!screen.sync_updates());
        assert_eq!(screen.mode_report_state(true, 2026), 2);
        screen.apply_all(&Parser::new().feed(b"\x1b[?2026h"));
        assert!(screen.sync_updates());
        assert_eq!(screen.mode_report_state(true, 2026), 1);
        screen.apply_all(&Parser::new().feed(b"\x1b[?2026l"));
        assert!(!screen.sync_updates());
        assert_eq!(screen.mode_report_state(true, 2026), 2);
        // A full reset drops the flag too.
        screen.apply_all(&Parser::new().feed(b"\x1b[?2026h"));
        screen.apply(&Op::Reset);
        assert!(!screen.sync_updates());
        assert_eq!(screen.mode_report_state(true, 2026), 2);
    }

    #[test]
    fn search_finds_literal_hits_case_insensitively() {
        let mut screen = Screen::new(20, 4);
        screen.apply_all(&Parser::new().feed(b"Hello hello\r\nwide \xe3\x81\x82 here\r\nbye"));
        // Both cases hit; columns are cell columns.
        let hits = screen.search("hello");
        assert_eq!(
            hits,
            vec![
                SearchMatch {
                    line: 0,
                    col: 0,
                    len: 5
                },
                SearchMatch {
                    line: 0,
                    col: 6,
                    len: 5
                },
            ]
        );
        // Wide glyphs: the hit covers both cells of あ.
        let hits = screen.search("あ h");
        assert_eq!(
            hits,
            vec![SearchMatch {
                line: 1,
                col: 5,
                len: 4
            }]
        );
        // Empty query matches nothing; missing text too.
        assert!(screen.search("").is_empty());
        assert!(screen.search("zzz").is_empty());
        // Overlapping matches all count.
        screen.apply_all(&Parser::new().feed(b"\x1b[3;1Haaa"));
        let hits = screen.search("aa");
        assert!(hits.iter().any(|hit| hit.line == 2 && hit.col == 0));
        assert!(hits.iter().any(|hit| hit.line == 2 && hit.col == 1));
    }

    #[test]
    fn scroll_offset_for_line_lands_mid_screen() {
        let mut screen = Screen::new(10, 4);
        for _ in 0..10 {
            screen.apply_all(&Parser::new().feed(b"line\r\n"));
        }
        assert!(screen.scrollback_len() > 0);
        // Buffer line 2 shown on view row 2 (rows/2) of a 4-row view.
        let offset = screen.scroll_offset_for_line(2, 2);
        let mut placed = screen.clone();
        placed.set_scroll_offset(offset);
        assert_eq!(placed.visible_line(2), placed.buffer_line(2));
        // Past-the-end clamps to available history.
        placed.set_scroll_offset(usize::MAX);
        assert_eq!(placed.scroll_offset(), placed.scrollback_len());
    }

    #[test]
    fn overlined_cells_carry_the_flag() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b[53mAB\x1b[55mCD"));
        let line = screen.visible_line(0).expect("row");
        assert!(line[0].overline && line[1].overline);
        assert!(!line[2].overline);
        screen.apply(&Op::Reset);
        screen.apply_all(&Parser::new().feed(b"X"));
        assert!(!screen.visible_line(0).expect("row")[0].overline);
    }

    #[test]
    fn concealed_cells_keep_their_text() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b[8mhi\x1b[28mok"));
        let line = screen.visible_line(0).expect("row");
        assert!(line[0].conceal && line[1].conceal);
        assert!(!line[2].conceal);
        // The text stays for selection and search; only painting hides it.
        assert_eq!(screen.line_text(0), Some("hiok".to_owned()));
        assert_eq!(
            screen.search("hi"),
            vec![SearchMatch {
                line: 0,
                col: 0,
                len: 2
            }]
        );
    }

    #[test]
    fn bell_leaves_no_screen_state() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"hi\x07"));
        assert_eq!(screen.line_text(0), Some("hi".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 2 });
    }

    #[test]
    fn underline_color_rides_on_cells() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b[58;5;9mAB\x1b[59mCD"));
        let line = screen.visible_line(0).expect("row");
        assert_eq!(line[0].ul, Color::Indexed(9));
        assert_eq!(line[1].ul, Color::Indexed(9));
        assert_eq!(line[2].ul, Color::Default);
        // SGR 0 clears it with everything else.
        screen.apply_all(&Parser::new().feed(b"\x1b[58;5;9m\x1b[0mE"));
        let line = screen.visible_line(0).expect("row");
        assert_eq!(line[4].ul, Color::Default);
    }

    #[test]
    fn blinking_cells_carry_the_flag() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b[5mAB\x1b[25mCD"));
        let line = screen.visible_line(0).expect("row");
        assert!(line[0].blink && line[1].blink);
        assert!(!line[2].blink && !line[3].blink);
        // Like any attribute, a full reset drops it with the grid.
        screen.apply(&Op::Reset);
        screen.apply_all(&Parser::new().feed(b"X"));
        assert!(!screen.visible_line(0).expect("row")[0].blink);
    }

    #[test]
    fn selected_text_covers_rectangles_either_corner_first() {
        let mut screen = Screen::new(10, 3);
        screen.apply_all(&Parser::new().feed(b"hello\r\nwide \xe3\x81\x82\r\nbye"));
        assert_eq!(screen.selected_text((0, 0), (0, 4)), "hello");
        // Trailing blanks trim, and reversed corners match.
        assert_eq!(screen.selected_text((0, 4), (0, 0)), "hello");
        assert_eq!(screen.selected_text((0, 1), (1, 6)), "ello\nwide あ");
        // Single cell and empty tail.
        assert_eq!(screen.selected_text((2, 0), (2, 0)), "b");
        assert_eq!(screen.selected_text((2, 5), (2, 9)), "");
        // Past-the-end corners clamp to what exists.
        assert_eq!(screen.selected_text((0, 0), (9, 99)), "hello\nwide あ\nbye");
    }

    #[test]
    fn hyperlinks_stick_to_cells_until_closed() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b]8;;https://a.example\x07hi\x1b]8;;\x07bye"));
        let line = screen.visible_line(0).expect("row");
        let link_of = |col: usize| line[col].link.and_then(|id| screen.link_uri(id));
        assert_eq!(link_of(0), Some("https://a.example"));
        assert_eq!(link_of(1), Some("https://a.example"));
        assert_eq!(link_of(2), None);
        assert_eq!(link_of(3), None);
        // An SGR reset does not close the link; only `OSC 8 ; ;` does.
        screen
            .apply_all(&Parser::new().feed(b"\x1b]8;;https://b.example\x07\x1b[0mok\x1b]8;;\x07"));
        let line = screen.visible_line(0).expect("row");
        assert_eq!(
            line[5].link.and_then(|id| screen.link_uri(id)),
            Some("https://b.example")
        );
        assert_eq!(
            line[6].link.and_then(|id| screen.link_uri(id)),
            Some("https://b.example")
        );
        // Repeats reuse the same table entry.
        assert_eq!(line[0].link, line[1].link);
        // A full reset drops every link.
        screen.apply(&Op::Reset);
        let line = screen.visible_line(0).expect("row");
        assert!(line.iter().all(|cell| cell.link.is_none()));
        assert_eq!(screen.link_uri(0), None);
    }

    #[test]
    fn mode_report_states_follow_the_tracked_modes() {
        let mut screen = Screen::new(10, 2);
        // Defaults: cursor and wrap set, everything else reset.
        assert_eq!(screen.mode_report_state(true, 25), 1);
        assert_eq!(screen.mode_report_state(true, 7), 1);
        assert_eq!(screen.mode_report_state(true, 2004), 2);
        assert_eq!(screen.mode_report_state(true, 1000), 2);
        assert_eq!(screen.mode_report_state(false, 4), 2);
        // Untracked modes are not recognized.
        assert_eq!(screen.mode_report_state(true, 47), 0);
        assert_eq!(screen.mode_report_state(false, 20), 0);
        // Enabling modes flips them to set.
        screen.apply_all(&Parser::new().feed(b"\x1b[?1000h\x1b[?2004h\x1b[4h"));
        assert_eq!(screen.mode_report_state(true, 1000), 1);
        assert_eq!(screen.mode_report_state(true, 1002), 2);
        assert_eq!(screen.mode_report_state(true, 2004), 1);
        assert_eq!(screen.mode_report_state(false, 4), 1);
        // Alternate screen and origin mode report too.
        screen.apply_all(&Parser::new().feed(b"\x1b[?1049h\x1b[?6h"));
        assert_eq!(screen.mode_report_state(true, 1049), 1);
        assert_eq!(screen.mode_report_state(true, 6), 1);
        screen.apply_all(&Parser::new().feed(b"\x1b[?1049l"));
        assert_eq!(screen.mode_report_state(true, 1049), 2);
    }

    #[test]
    fn full_reset_restores_a_fresh_terminal() {
        let mut screen = Screen::new(10, 2);
        // Fill it with modes, content and history first.
        screen.apply_all(
            &Parser::new().feed(
                b"\x1b[?1h\x1b[?25l\x1b[?7l\x1b[4h\x1b[?2004h\x1b[2;2r\x1b[31mone\ntwo\nthree",
            ),
        );
        assert!(screen.app_cursor_keys());
        assert!(!screen.cursor_visible());
        assert!(!screen.autowrap());
        assert!(screen.insert_mode());
        assert!(screen.bracketed_paste());
        assert_eq!(screen.scrollback_len(), 1);
        assert_eq!(screen.line(0).unwrap()[0].fg, Color::Indexed(1));
        // RIS puts everything back.
        screen.apply(&Op::Reset);
        assert!(!screen.app_cursor_keys());
        assert!(screen.cursor_visible());
        assert!(screen.autowrap());
        assert!(!screen.insert_mode());
        assert!(!screen.bracketed_paste());
        assert_eq!(screen.scrollback_len(), 0);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 0 });
        assert_eq!(screen.line(0).unwrap()[0].fg, Color::Default);
        assert_eq!(screen.line_text(0), Some(String::new()));
        // Tab stops are back to every 8 columns.
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 8 });
        // RIS also leaves the alternate screen if one was active.
        screen.apply_all(&Parser::new().feed(b"\x1b[?1049habc"));
        screen.apply(&Op::Reset);
        assert_eq!(screen.line_text(0), Some(String::new()));
    }

    #[test]
    fn erase_display_3_drops_scrollback_only() {
        let mut screen = Screen::new(6, 2);
        screen.apply_all(&Parser::new().feed(b"one\ntwo\nthree"));
        assert_eq!(screen.scrollback_len(), 1);
        screen.apply(&Op::EraseDisplay(3));
        assert_eq!(screen.scrollback_len(), 0);
        // The visible screen and the cursor stay put.
        assert_eq!(screen.line_text(0), Some("two".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 1, col: 5 });
    }

    #[test]
    fn decaln_fills_the_screen_with_e() {
        let mut screen = Screen::new(4, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b#8"));
        assert_eq!(screen.line_text(0), Some("EEEE".to_owned()));
        assert_eq!(screen.line_text(1), Some("EEEE".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 0 });
    }

    #[test]
    fn tab_stops_are_set_cleared_and_traversed() {
        let mut screen = Screen::new(20, 2);
        // Default stops are every 8 columns.
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 8 });
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 16 });
        // Past the last stop the cursor parks on the last column.
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 19 });
        // CBT walks back and parks on column 0.
        screen.apply(&Op::BackwardTabs(1));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 16 });
        screen.apply(&Op::BackwardTabs(9));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 0 });
        // A stop set at the cursor (HTS) is used by the next tab. Column 5
        // is not a default stop, so the tab lands there.
        screen.apply(&Op::CursorPosition { row: 0, col: 5 });
        screen.apply(&Op::SetTabStop);
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 5 });
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 8 });
        // TBC 0 clears that stop, so the tab skips 5 and lands on 8.
        screen.apply(&Op::CursorPosition { row: 0, col: 5 });
        screen.apply(&Op::ClearTabStop(0));
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 8 });
        // TBC 3 clears everything: tabs park on the last column.
        screen.apply(&Op::ClearTabStop(3));
        screen.apply(&Op::CursorPosition { row: 0, col: 0 });
        screen.apply(&Op::Tab);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 19 });
    }

    #[test]
    fn app_cursor_keys_and_insert_mode_track_modes() {
        let mut screen = Screen::new(8, 2);
        assert!(!screen.app_cursor_keys());
        assert!(!screen.insert_mode());
        screen.apply_all(&Parser::new().feed(b"\x1b[?1h"));
        assert!(screen.app_cursor_keys());
        screen.apply_all(&Parser::new().feed(b"\x1b[?1l"));
        assert!(!screen.app_cursor_keys());
        // DECCKM switches arrows to SS3 once set.
        assert_eq!(encode_key_mode(Key::Up, Modifiers::NONE, true), b"\x1bOA");
        assert_eq!(encode_key_mode(Key::Up, Modifiers::NONE, false), b"\x1b[A");
        // Modified arrows stay CSI 1;m even with DECCKM on.
        let ctrl = Modifiers {
            ctrl: true,
            alt: false,
            shift: false,
        };
        assert_eq!(encode_key_mode(Key::Up, ctrl, true), b"\x1b[1;5A");
        // IRM makes printed text push the line right.
        screen.apply_all(&Parser::new().feed(b"\x1b[4habc\x1b[1;2H\x1b[4hX"));
        assert!(screen.insert_mode());
        assert_eq!(screen.line_text(0), Some("aXbc".to_owned()));
        screen.apply_all(&Parser::new().feed(b"\x1b[4lZ"));
        assert!(!screen.insert_mode());
        assert_eq!(screen.line_text(0), Some("aXZc".to_owned()));
    }

    #[test]
    fn dim_and_cursor_save_restore_work() {
        let mut screen = Screen::new(10, 2);
        screen.apply_all(&Parser::new().feed(b"\x1b[2mD"));
        assert!(screen.line(0).unwrap()[0].dim);
        screen.apply_all(&Parser::new().feed(b"\x1b[22m"));
        screen.apply_all(&Parser::new().feed(b"N"));
        assert!(!screen.line(0).unwrap()[1].dim);
        // Save at (0, 2), move away, restore returns; Y overwrites there.
        screen.apply_all(&Parser::new().feed(b"\x1b7\x1b[1;5HX\x1b8Y"));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 3 });
        assert_eq!(screen.line_text(0), Some("DNY X".to_owned()));
    }

    #[test]
    fn wide_characters_take_two_columns() {
        let screen = run("あa", 10, 5);
        assert_eq!(screen.line_text(0), Some("あa".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 3 });
    }

    #[test]
    fn emoji_and_symbols_take_two_columns() {
        // Pictographic emoji and Emoji_Presentation symbols are two cells
        // wide; the text symbols next to them stay one.
        for ch in [
            '\u{1F600}',
            '\u{1F680}',
            '\u{1F916}',
            '\u{2705}',
            '\u{2B55}',
        ] {
            assert_eq!(ch_width(ch), 2, "{ch:?} should be wide");
        }
        for ch in ['a', '\u{2764}', '\u{2603}', '\u{00E9}'] {
            assert_eq!(ch_width(ch), 1, "{ch:?} should be narrow");
        }
        // A wide emoji occupies two cells, so the cursor lands past the
        // spacer and text after it stays aligned.
        let screen = run("\u{1F600}x", 10, 5);
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 3 });
        let line = screen.line(0).unwrap();
        assert_eq!(line[0].ch, '\u{1F600}');
        assert_eq!(line[1].ch, '\0');
        assert_eq!(line[2].ch, 'x');
    }

    #[test]
    fn resize_keeps_content_and_clamps_cursor() {
        let mut screen = run("hello", 10, 5);
        screen.resize(3, 2);
        assert_eq!(screen.cols(), 3);
        assert_eq!(screen.line_text(0), Some("hel".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 2 });
    }

    #[test]
    fn modified_keys_encode_xterm_sequences() {
        use Modifiers as M;
        let ctrl = M {
            ctrl: true,
            alt: false,
            shift: false,
        };
        let alt = M {
            ctrl: false,
            alt: true,
            shift: false,
        };
        let shift = M {
            ctrl: false,
            alt: false,
            shift: true,
        };
        // Ctrl+letter becomes a control byte; Ctrl+Alt prefixes ESC too.
        assert_eq!(encode_key_mods(Key::Char('c'), ctrl), vec![3]);
        assert_eq!(encode_key_mods(Key::Char('c'), alt), b"\x1bc");
        assert_eq!(
            encode_key_mods(
                Key::Char('c'),
                M {
                    ctrl: true,
                    alt: true,
                    shift: false
                }
            ),
            vec![0x1b, 3]
        );
        // xterm's punctuation aliases for control bytes.
        assert_eq!(encode_key_mods(Key::Char('['), ctrl), vec![0x1b]);
        assert_eq!(encode_key_mods(Key::Char('/'), ctrl), vec![0x1f]);
        // Modified cursor keys use CSI 1;m.
        assert_eq!(encode_key_mods(Key::Left, ctrl), b"\x1b[1;5D");
        assert_eq!(encode_key_mods(Key::Up, alt), b"\x1b[1;3A");
        assert_eq!(encode_key_mods(Key::Home, shift), b"\x1b[1;2H");
        // Modified tilde keys use CSI n;m.
        assert_eq!(encode_key_mods(Key::Delete, ctrl), b"\x1b[3;5~");
        assert_eq!(encode_key_mods(Key::PageDown, alt), b"\x1b[6;3~");
        // Shift+Tab is Backtab.
        assert_eq!(encode_key_mods(Key::Tab, shift), b"\x1b[Z");
        // F1-F4 stay SS3 when plain, CSI 1;m when modified.
        assert_eq!(encode_key_mods(Key::F1, Modifiers::NONE), b"\x1bOP");
        assert_eq!(encode_key_mods(Key::F5, Modifiers::NONE), b"\x1b[15~");
        assert_eq!(encode_key_mods(Key::F5, ctrl), b"\x1b[15;5~");
        assert_eq!(encode_key_mods(Key::F12, alt), b"\x1b[24;3~");
    }

    #[test]
    fn keys_encode_to_terminal_bytes() {
        assert_eq!(encode_key(Key::Enter), b"\r");
        assert_eq!(encode_key(Key::Up), b"\x1b[A");
        assert_eq!(encode_key(Key::Char('あ')), "あ".as_bytes());
        assert_eq!(encode_key(Key::Backspace), b"\x7f");
    }
}
