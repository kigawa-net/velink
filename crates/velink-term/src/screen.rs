//! Terminal screen: grid of cells, cursor, scrollback and SGR attributes.
//!
//! The grid is always `cols x rows`. Lines scrolled off the top go into a
//! bounded scrollback buffer. Coordinates are 0-based; the cursor is
//! clamped into the grid on every operation.

use crate::vt::{Attributes, Op};

/// A 256-color ANSI index (0-7 normal, 8-15 bright). `None` is the default.
pub type Color = Option<u8>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub bold: bool,
    pub fg: Color,
    pub bg: Color,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            bold: false,
            fg: None,
            bg: None,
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
    /// Last window title from OSC 0/2. None until the application sets one.
    title: Option<String>,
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
        }
    }

    /// Last window title from OSC 0/2. None until the application sets one.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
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

    pub fn apply(&mut self, op: &Op) {
        match op {
            Op::Text(ch) => self.put(*ch),
            Op::Newline => self.newline(),
            Op::CarriageReturn => self.cursor.col = 0,
            Op::Backspace => self.cursor.col = self.cursor.col.saturating_sub(1),
            Op::Tab => {
                self.cursor.col = (self.cursor.col + 8).min(self.cols.saturating_sub(1));
                // Tabs advance to a multiple of 8.
                self.cursor.col -= self.cursor.col % 8;
            }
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
                self.cursor.row = (*row as usize).min(self.rows - 1);
                self.cursor.col = (*col as usize).min(self.cols - 1);
            }
            Op::EraseDisplay(mode) => self.erase_display(*mode),
            Op::EraseLine(mode) => self.erase_line(*mode),
            Op::SetAttributes(attrs) => self.attrs = *attrs,
            Op::SetTitle(title) => self.title = Some(title.clone()),
        }
    }

    pub fn apply_all<'a>(&mut self, ops: impl IntoIterator<Item = &'a Op>) {
        for op in ops {
            self.apply(op);
        }
    }

    /// Resize preserving the visible content top-left; the cursor is clamped.
    /// Lines that no longer fit are dropped (scrollback keeps history).
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let mut grid = vec![vec![Cell::default(); cols]; rows];
        for (dest, source) in grid.iter_mut().zip(self.grid.iter()) {
            let width = dest.len().min(source.len());
            dest[..width].copy_from_slice(&source[..width]);
        }
        self.grid = grid;
        self.cols = cols;
        self.rows = rows;
        self.cursor.row = self.cursor.row.min(rows - 1);
        self.cursor.col = self.cursor.col.min(cols - 1);
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    fn put(&mut self, ch: char) {
        // Wrap before writing when the cursor ran past the right edge.
        if self.cursor.col >= self.cols {
            self.cursor.col = 0;
            self.newline();
        }
        let width = ch_width(ch).min(self.cols).max(1);
        if self.cursor.col + width > self.cols {
            self.cursor.col = 0;
            self.newline();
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
            fg: self.attrs.fg,
            bg: self.attrs.bg,
        };
        if width == 2 && self.cursor.col + 1 < self.cols {
            // The second column is a spacer, skipped when reading text back.
            self.grid[self.cursor.row][self.cursor.col + 1] = Cell {
                ch: '\0',
                ..Cell::default()
            };
        }
        self.cursor.col += width;
    }

    fn newline(&mut self) {
        if self.cursor.row + 1 >= self.rows {
            self.scroll_up();
        } else {
            self.cursor.row += 1;
        }
        self.cursor.col = 0;
    }

    fn scroll_up(&mut self) {
        let top = self.grid.remove(0);
        self.scrollback.push(top);
        if self.scrollback.len() > self.scrollback_limit {
            let excess = self.scrollback.len() - self.scrollback_limit;
            self.scrollback.drain(..excess);
        }
        self.grid.push(vec![Cell::default(); self.cols]);
        // New output takes the view back to live.
        self.scroll_offset = 0;
    }

    fn erase_display(&mut self, mode: u8) {
        match mode {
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
    ) {
        2
    } else {
        1
    }
}

/// Encode a physical key as terminal input bytes.
pub fn encode_key(key: Key) -> Vec<u8> {
    match key {
        Key::Char(ch) => ch.to_string().into_bytes(),
        Key::Enter => b"\r".to_vec(),
        Key::Backspace => b"\x7f".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => b"\x1b".to_vec(),
        Key::Up => b"\x1b[A".to_vec(),
        Key::Down => b"\x1b[B".to_vec(),
        Key::Right => b"\x1b[C".to_vec(),
        Key::Left => b"\x1b[D".to_vec(),
        Key::Home => b"\x1b[H".to_vec(),
        Key::End => b"\x1b[F".to_vec(),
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
    fn osc_title_is_remembered_on_the_screen() {
        assert_eq!(Screen::new(10, 2).title(), None);
        let screen = run("\x1b]2;top - 80x24\x07", 10, 2);
        assert_eq!(screen.title(), Some("top - 80x24"));
        // Grid content is unaffected by the title sequence.
        assert_eq!(screen.visible_text(0), Some(String::new()));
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
        assert_eq!(line[0].fg, Some(1));
        assert_eq!(line[0].ch, 'R');
        assert_eq!(line[1].fg, None);
    }

    #[test]
    fn wide_characters_take_two_columns() {
        let screen = run("あa", 10, 5);
        assert_eq!(screen.line_text(0), Some("あa".to_owned()));
        assert_eq!(screen.cursor(), Cursor { row: 0, col: 3 });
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
    fn keys_encode_to_terminal_bytes() {
        assert_eq!(encode_key(Key::Enter), b"\r");
        assert_eq!(encode_key(Key::Up), b"\x1b[A");
        assert_eq!(encode_key(Key::Char('あ')), "あ".as_bytes());
        assert_eq!(encode_key(Key::Backspace), b"\x7f");
    }
}
