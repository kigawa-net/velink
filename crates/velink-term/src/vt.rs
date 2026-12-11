//! Minimal ANSI/VT parser: bytes in, screen operations out.
//!
//! Only the sequences a shell prompt and common CLI tools emit are covered:
//! printable text, C0 controls, SGR colors and cursor movement/erasing.
//! Anything else is ignored (never an error), so unknown extensions degrade
//! to plain text instead of garbage.

/// Attributes selected by SGR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attributes {
    pub bold: bool,
    /// Faint text (SGR 2). The shell renders it at reduced opacity.
    pub dim: bool,
    /// Blinking text (SGR 5 slow, 6 rapid). The shell blinks both at
    /// the same rate; SGR 25 stops it.
    pub blink: bool,
    /// Concealed text (SGR 8; SGR 28 shows it again). The shell keeps
    /// the background but never paints the glyphs.
    pub conceal: bool,
    /// Overline (SGR 53; SGR 55 removes it). Drawn with the underline
    /// color, like the underline itself.
    pub overline: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikethrough: bool,
    /// Underline color (SGR 58/59). `Default` follows the text color.
    pub ul: crate::screen::Color,
    pub fg: crate::screen::Color,
    pub bg: crate::screen::Color,
}

/// One parsed screen operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Printable character (already decoded as UTF-8).
    Text(char),
    /// Line feed: cursor down, scrolling if needed.
    Newline,
    /// Index (`ESC D`): move down like [`Op::Newline`] but keep the
    /// column. Scrolls at the region bottom.
    Index,
    /// Reverse index (`ESC M`): move up, scrolling the region down
    /// when already at its top. Column is unchanged.
    ReverseIndex,
    /// Carriage return: cursor to column 0.
    CarriageReturn,
    /// Bell (`BEL`): the application wants attention. The shell
    /// flashes the pane border; there is deliberately no sound.
    Bell,
    Backspace,
    Tab,
    /// Save the cursor position (DECSC `ESC 7`, `CSI s`).
    SaveCursor,
    /// Restore the cursor position (DECRC `ESC 8`, `CSI u`).
    RestoreCursor,
    /// Insert/replace mode (IRM `CSI 4 h` / `CSI 4 l`).
    SetInsertMode(bool),
    /// Set a tab stop at the cursor column (HTS `ESC H`).
    SetTabStop,
    /// Full reset (RIS `ESC c`): clear everything and restore defaults.
    Reset,
    /// Align screen (DECALN `ESC # 8`): fill the display with `E`.
    AlignScreen,
    /// Clear tab stops (TBC `CSI g`): `0` at the cursor, `3` everywhere.
    ClearTabStop(u8),
    /// Move right to the next tab stops (CHT `CSI I`).
    ForwardTabs(u16),
    /// Move left to the previous tab stops (CBT `CSI Z`).
    BackwardTabs(u16),
    /// Set the scroll region (DECSTBM `CSI top ; bottom r`). Values are
    /// 1-based line numbers; `0` (or an absent parameter) means the
    /// default edge. An invalid range is ignored by the screen.
    SetScrollRegion {
        top: u16,
        bottom: u16,
    },
    CursorUp(u16),
    CursorDown(u16),
    CursorForward(u16),
    CursorBack(u16),
    CursorPosition {
        row: u16,
        col: u16,
    },
    /// Erase in display. `0` = below, `1` = above, `2` = all.
    EraseDisplay(u8),
    /// Erase in line. `0` = right, `1` = left, `2` = whole line.
    EraseLine(u8),
    /// Insert blank lines at the cursor row (IL `CSI n L`).
    InsertLines(u16),
    /// Delete lines at the cursor row (DL `CSI n M`).
    DeleteLines(u16),
    /// Insert blank characters at the cursor column (ICH `CSI n @`).
    InsertChars(u16),
    /// Delete characters at the cursor column (DCH `CSI n P`).
    DeleteChars(u16),
    /// Erase (blank) characters at the cursor column (ECH `CSI n X`).
    EraseChars(u16),
    /// Repeat the preceding graphic character (REP `CSI n b`).
    Repeat(u16),
    /// Scroll the scroll region up (SU `CSI n S`).
    ScrollUp(u16),
    /// Scroll the scroll region down (SD `CSI n T`).
    ScrollDown(u16),
    SetAttributes(Attributes),
    /// Window title from OSC 0/2 (`ESC ] 0 ; text BEL`). The shell shows
    /// it on the terminal tab; empty titles mean "no title".
    SetTitle(String),
    /// Clipboard write from OSC 52 (`ESC ] 52 ; <target> ; <base64> ST`),
    /// the way tmux, vim and ssh copy without touching the selection.
    /// The payload is already base64-decoded and validated as UTF-8.
    SetClipboard(String),
    /// Hyperlink from OSC 8 (`ESC ] 8 ; <params> ; <URI> ST`). `Some`
    /// opens a link over the following text, `None` (empty URI) closes
    /// it. The shell underlines linked runs and opens them on
    /// Ctrl+click; anything else ignores them.
    SetHyperlink(Option<String>),
    /// Set a palette entry (`OSC 4 ; index ; spec ST`).
    SetPalette {
        index: u8,
        rgb: [u8; 3],
    },
    /// Ask for a palette entry (`OSC 4 ; index ; ? ST`). The shell answers
    /// with the effective color.
    QueryPalette {
        index: u8,
    },
    /// Set the default foreground (`OSC 10`) or background (`OSC 11`).
    SetDefaultColor {
        code: u8,
        rgb: [u8; 3],
    },
    /// Ask for the default foreground or background (`OSC 10 ; ? ST`).
    QueryDefaultColor {
        code: u8,
    },
    /// Say whether the terminal cursor is shown (DECTCEM ?25 h/l).
    SetCursorVisible(bool),
    /// Cursor shape from DECSCUSR (`CSI Ps SP q`): 0/1 block, 2 block,
    /// 3 underline, 4 underline, 5 bar, 6 bar. Odd values (and 0) blink
    /// on the same 1 Hz wave as blinking text; 2/4/6 are steady.
    SetCursorStyle(u16),
    /// Report the cursor position (DSR `CSI 6 n`). The shell answers with
    /// `CSI row ; col R` on the PTY; `row`/`col` are 1-based.
    RequestCursorPosition,
    /// Ask for the device attributes (DA). `secondary` is set for
    /// `CSI > c` (DA2); plain `CSI c` and `CSI 0 c` are DA1. The shell
    /// answers on the PTY.
    RequestDeviceAttributes {
        secondary: bool,
    },
    /// Device status report (`CSI 5 n`). The shell answers `CSI 0 n`
    /// ("terminal is OK").
    RequestStatusReport,
    /// Text area size in characters (`CSI 18 t`). The shell answers with
    /// `CSI 8 ; rows ; cols t`.
    RequestTextAreaSize,
    /// Push the window title (`CSI 22 t`).
    PushTitle,
    /// Pop the window title (`CSI 23 t`).
    PopTitle,
    /// Ask for a mode state (DECRQM `CSI ? Pm $ p`, or `CSI Pm $ p` for
    /// ANSI modes). The shell answers with DECRPM
    /// (`CSI ? Pm ; state $ y`).
    RequestModeReport {
        private: bool,
        mode: u16,
    },
    /// DEC private mode set (`CSI ? ... h`). Only 1047/1048/1049
    /// (alternate screen) and 25 (cursor) are acted on; the rest are ignored.
    DecSet(Vec<u16>),
    /// DEC private mode reset (`CSI ? ... l`). See [`Op::DecSet`].
    DecReset(Vec<u16>),
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Csi {
        params: Vec<u16>,
        current: u16,
        seen: bool,
        /// First private-marker byte (`?`, `>`, ...), if any. Only `?`
        /// (DEC private modes) is acted on.
        private: Option<u8>,
        /// Whether a `$` intermediate byte was seen (DECRQM/DECRPM).
        dollar: bool,
    },
    /// Operating system command (`ESC ] ... BEL` or `ESC ] ... ESC \`).
    /// Accumulates raw bytes; invalid UTF-8 becomes U+FFFD on termination.
    Osc {
        buf: Vec<u8>,
    },
    /// Saw `ESC` inside OSC: either the `ST` terminator follows or the
    /// sequence is aborted and the byte is reinterpreted from Ground.
    OscEnd {
        buf: Vec<u8>,
    },
    /// Charset designation (`ESC ( x` / `ESC ) x`): the next byte selects
    /// the set for G0 (`(`) or G1 (`)`).
    Charset {
        group: u8,
    },
    /// Saw `ESC #`: the next byte completes a DEC function (`ESC # 8`).
    Sharp,
    /// Inside DCS/APC/SOS/PM: bytes are consumed until `ST`.
    Ignore,
    /// Saw `ESC` inside an ignored sequence: either the `ST` terminator
    /// follows or the sequence is aborted and the byte is reinterpreted.
    IgnoreEnd,
}

/// Incremental byte parser. Keeps incomplete sequences across `feed` calls.
#[derive(Debug, Default)]
pub struct Parser {
    state: State,
    pending_utf8: Vec<u8>,
    /// G0 designated as DEC Special Graphics (`ESC ( 0`).
    g0_graphics: bool,
    /// G1 designated as DEC Special Graphics (`ESC ) 0`).
    g1_graphics: bool,
    /// Whether G1 is selected (SO), rather than G0 (SI, the default).
    shift_out: bool,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw PTY bytes, returning the decoded operations in order.
    /// Invalid UTF-8 becomes U+FFFD; incomplete sequences wait for the next
    /// feed. Nothing ever errors.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Op> {
        let mut ops = Vec::new();
        for &byte in bytes {
            self.feed_byte(byte, &mut ops);
        }
        ops
    }

    fn feed_byte(&mut self, byte: u8, ops: &mut Vec<Op>) {
        match self.state {
            State::Ground => match byte {
                0x1b => {
                    self.flush_utf8(ops);
                    self.state = State::Escape;
                }
                // BEL rings the visual bell; NUL falls into the
                // ignored C0 range below.
                0x07 => ops.push(Op::Bell),
                0x08 => ops.push(Op::Backspace),
                0x09 => ops.push(Op::Tab),
                0x0a..=0x0c => ops.push(Op::Newline),
                0x0d => ops.push(Op::CarriageReturn),
                // SO selects G1, SI selects G0 (the default).
                0x0e => {
                    self.flush_utf8(ops);
                    self.shift_out = true;
                }
                0x0f => {
                    self.flush_utf8(ops);
                    self.shift_out = false;
                }
                // C1 controls with ESC equivalents: IND, NEL, RI.
                0x84 => ops.push(Op::Index),
                0x85 => ops.push(Op::Newline),
                0x8d => ops.push(Op::ReverseIndex),
                0x00..=0x1f => {}
                0x7f => {}
                _ => self.feed_utf8(byte, ops),
            },
            State::Escape => match byte {
                b'[' => {
                    self.state = State::Csi {
                        params: Vec::new(),
                        current: 0,
                        seen: false,
                        private: None,
                        dollar: false,
                    };
                }
                b']' => {
                    self.state = State::Osc { buf: Vec::new() };
                }
                b'P' | b'X' | b'^' | b'_' => {
                    // DCS, SOS, PM and APC: consumed and ignored, so a
                    // graphics or query payload never leaks as text.
                    // Only the ST terminator matters, not the content.
                    self.flush_utf8(ops);
                    self.state = State::Ignore;
                }
                b'(' | b')' => {
                    // Charset designation: the next byte names the set.
                    self.flush_utf8(ops);
                    self.state = State::Charset {
                        group: u8::from(byte == b')'),
                    };
                }
                b'M' => {
                    // Reverse index: up, or scroll the region down
                    // at its top. Column is unchanged.
                    ops.push(Op::ReverseIndex);
                    self.state = State::Ground;
                }
                b'D' => {
                    // Index: down like a newline but keep the column.
                    ops.push(Op::Index);
                    self.state = State::Ground;
                }
                b'E' => {
                    // NEL: next line, same as a newline.
                    ops.push(Op::Newline);
                    self.state = State::Ground;
                }
                b'H' => {
                    // HTS: set a tab stop at the cursor column.
                    ops.push(Op::SetTabStop);
                    self.state = State::Ground;
                }
                b'7' => {
                    // DECSC: save the cursor position.
                    ops.push(Op::SaveCursor);
                    self.state = State::Ground;
                }
                b'8' => {
                    // DECRC: restore the cursor position.
                    ops.push(Op::RestoreCursor);
                    self.state = State::Ground;
                }
                b'c' => {
                    // RIS: the terminal comes back up as if freshly started.
                    self.flush_utf8(ops);
                    ops.push(Op::Reset);
                    self.g0_graphics = false;
                    self.g1_graphics = false;
                    self.shift_out = false;
                    self.state = State::Ground;
                }
                b'#' => {
                    self.flush_utf8(ops);
                    self.state = State::Sharp;
                }
                _ => {
                    // Unknown escape: drop it.
                    self.state = State::Ground;
                }
            },
            State::Csi { .. } => self.feed_csi(byte, ops),
            State::Osc { .. } => self.feed_osc(byte, ops),
            State::OscEnd { .. } => self.feed_osc_end(byte, ops),
            State::Ignore => self.feed_ignore(byte),
            State::IgnoreEnd => self.feed_ignore_end(byte, ops),
            State::Sharp => {
                // Only `ESC # 8` (DECALN) is acted on.
                if byte == b'8' {
                    ops.push(Op::AlignScreen);
                }
                self.state = State::Ground;
            }
            State::Charset { group } => {
                // Only `0` selects DEC Special Graphics; every other
                // designation (notably `B` for ASCII) means no mapping.
                let graphics = byte == b'0';
                if group == 0 {
                    self.g0_graphics = graphics;
                } else {
                    self.g1_graphics = graphics;
                }
                self.state = State::Ground;
            }
        }
    }

    /// Whether DEC Special Graphics is the active character set.
    fn graphics_active(&self) -> bool {
        if self.shift_out {
            self.g1_graphics
        } else {
            self.g0_graphics
        }
    }

    /// Emit decoded text, mapping it through DEC Special Graphics while
    /// that set is active.
    fn emit_text(&self, text: &str, ops: &mut Vec<Op>) {
        if self.graphics_active() {
            ops.extend(text.chars().map(|ch| Op::Text(dec_graphics(ch))));
        } else {
            ops.extend(text.chars().map(Op::Text));
        }
    }

    fn feed_osc(&mut self, byte: u8, ops: &mut Vec<Op>) {
        match byte {
            0x07 => {
                let State::Osc { buf } = std::mem::take(&mut self.state) else {
                    unreachable!("feed_osc runs in Osc state");
                };
                self.state = State::Ground;
                Self::emit_osc(buf, ops);
            }
            0x1b => {
                let State::Osc { buf } = std::mem::take(&mut self.state) else {
                    unreachable!("feed_osc runs in Osc state");
                };
                self.state = State::OscEnd { buf };
            }
            _ => {
                if let State::Osc { buf } = &mut self.state {
                    buf.push(byte);
                }
            }
        }
    }

    fn feed_osc_end(&mut self, byte: u8, ops: &mut Vec<Op>) {
        let State::OscEnd { buf } = std::mem::take(&mut self.state) else {
            unreachable!("feed_osc_end runs in OscEnd state");
        };
        if byte == b'\\' {
            self.state = State::Ground;
            Self::emit_osc(buf, ops);
        } else {
            // Not `ST`: abandon the sequence and reinterpret the byte.
            self.state = State::Ground;
            self.feed_byte(byte, ops);
        }
    }

    fn feed_ignore(&mut self, byte: u8) {
        if byte == 0x1b {
            self.state = State::IgnoreEnd;
        }
        // Everything else is swallowed, never an op.
    }

    fn feed_ignore_end(&mut self, byte: u8, ops: &mut Vec<Op>) {
        debug_assert!(matches!(self.state, State::IgnoreEnd));
        if byte == b'\\' {
            self.state = State::Ground;
        } else {
            // Not `ST`: abandon the sequence and reinterpret the byte.
            self.state = State::Ground;
            self.feed_byte(byte, ops);
        }
    }

    /// Turn a terminated OSC payload into an op. 0 (icon and title),
    /// 1 (icon) and 2 (title) rename the tab; 4 sets or asks the
    /// palette, 8 opens or closes a hyperlink, 10/11 set or ask the
    /// default colors, 52 writes the clipboard. Anything else is
    /// ignored.
    fn emit_osc(buf: Vec<u8>, ops: &mut Vec<Op>) {
        let Some(semi) = buf.iter().position(|byte| *byte == b';') else {
            return;
        };
        let code = &buf[..semi];
        if code == b"0" || code == b"1" || code == b"2" {
            ops.push(Op::SetTitle(
                String::from_utf8_lossy(&buf[semi + 1..]).into_owned(),
            ));
            return;
        }
        if code == b"52" {
            if let Some(text) = clipboard_write(&buf[semi + 1..]) {
                ops.push(Op::SetClipboard(text));
            }
            return;
        }
        if code == b"4" {
            Self::emit_palette(&buf[semi + 1..], ops);
            return;
        }
        if code == b"8" {
            Self::emit_hyperlink(&buf[semi + 1..], ops);
            return;
        }
        if code == b"10" || code == b"11" {
            let number = if code == b"10" { 10 } else { 11 };
            Self::emit_default_color(number, &buf[semi + 1..], ops);
        }
    }

    /// Turn an `OSC 8` tail (`params ; URI`) into a hyperlink op.
    /// An empty URI closes the link. Anything without both parts is
    /// ignored, never an error. Invalid UTF-8 becomes U+FFFD.
    fn emit_hyperlink(tail: &[u8], ops: &mut Vec<Op>) {
        let Some(semi) = tail.iter().position(|byte| *byte == b';') else {
            return;
        };
        let uri = &tail[semi + 1..];
        if uri.is_empty() {
            ops.push(Op::SetHyperlink(None));
        } else {
            ops.push(Op::SetHyperlink(Some(
                String::from_utf8_lossy(uri).into_owned(),
            )));
        }
    }

    /// Turn an `OSC 4` tail (`index ; spec` pairs) into palette ops.
    /// `?` asks for the entry instead of setting it; malformed pairs
    /// are skipped, never an error.
    fn emit_palette(tail: &[u8], ops: &mut Vec<Op>) {
        let mut fields = tail.split(|byte| *byte == b';');
        while let (Some(index), Some(spec)) = (fields.next(), fields.next()) {
            let Ok(index) = std::str::from_utf8(index).unwrap_or("").parse::<u8>() else {
                continue;
            };
            if spec == b"?" {
                ops.push(Op::QueryPalette { index });
            } else if let Some(rgb) = Self::parse_color_spec(spec) {
                ops.push(Op::SetPalette { index, rgb });
            }
        }
    }
    /// Turn an `OSC 10` / `OSC 11` tail (one color spec, or `?`) into an op.
    fn emit_default_color(code: u8, tail: &[u8], ops: &mut Vec<Op>) {
        // Only a bare spec or query counts; extra fields are ignored.
        if tail.contains(&b';') {
            return;
        }
        if tail == b"?" {
            ops.push(Op::QueryDefaultColor { code });
        } else if let Some(rgb) = Self::parse_color_spec(tail) {
            ops.push(Op::SetDefaultColor { code, rgb });
        }
    }

    /// Parse an X11 color spec: `rgb:r/g/b` (1-4 hex digits each) or
    /// `#rgb`, `#rrggbb`, `#rrrgggbbb`, `#rrrrggggbbbb`. Named colors
    /// are not supported and return `None`.
    fn parse_color_spec(spec: &[u8]) -> Option<[u8; 3]> {
        fn scale(digits: &[u8]) -> Option<u8> {
            if digits.is_empty()
                || digits.len() > 4
                || !digits.iter().all(|b| b.is_ascii_hexdigit())
            {
                return None;
            }
            let value = u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
            // Stretch to 8 bits: 1 digit -> x*17, 2 digits as-is,
            // 3-4 digits take the top byte.
            Some(match digits.len() {
                1 => (value * 17) as u8,
                2 => value as u8,
                _ => (value >> ((digits.len() - 2) * 4)) as u8,
            })
        }
        if let Some(rest) = spec.strip_prefix(b"rgb:") {
            let mut parts = rest.split(|byte| *byte == b'/');
            let (Some(r), Some(g), Some(b)) = (parts.next(), parts.next(), parts.next()) else {
                return None;
            };
            if parts.next().is_some() {
                return None;
            }
            Some([scale(r)?, scale(g)?, scale(b)?])
        } else if let Some(hex) = spec.strip_prefix(b"#") {
            let n = hex.len() / 3;
            if !(1..=4).contains(&n) || hex.len() != n * 3 {
                return None;
            }
            Some([
                scale(&hex[..n])?,
                scale(&hex[n..2 * n])?,
                scale(&hex[2 * n..])?,
            ])
        } else {
            None
        }
    }

    fn feed_utf8(&mut self, byte: u8, ops: &mut Vec<Op>) {
        if is_utf8_start(byte) && !self.pending_utf8.is_empty() {
            // A new character cannot continue the buffered bytes, so those
            // were invalid: emit them before starting over.
            self.flush_utf8(ops);
        }
        self.pending_utf8.push(byte);
        self.drain_utf8(ops);
    }

    fn drain_utf8(&mut self, ops: &mut Vec<Op>) {
        loop {
            match std::str::from_utf8(&self.pending_utf8) {
                Ok(_) => {
                    self.flush_utf8(ops);
                    return;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    if valid > 0 {
                        let text =
                            String::from_utf8_lossy(&self.pending_utf8[..valid]).into_owned();
                        self.pending_utf8.drain(..valid);
                        self.emit_text(&text, ops);
                        continue;
                    }
                    match error.error_len() {
                        // Incomplete sequence: wait for more bytes.
                        None if self.pending_utf8.len() < 4 => return,
                        // Invalid byte: one replacement character.
                        _ => {
                            ops.push(Op::Text('\u{FFFD}'));
                            let drop = error.error_len().unwrap_or(1).max(1);
                            let drop = drop.min(self.pending_utf8.len());
                            self.pending_utf8.drain(..drop);
                            if self.pending_utf8.is_empty() {
                                return;
                            }
                        }
                    }
                }
            }
        }
    }

    fn flush_utf8(&mut self, ops: &mut Vec<Op>) {
        // from_utf8_lossy replaces the invalid prefix; the caller only uses
        // this when no valid split point remains.
        let text = String::from_utf8_lossy(&self.pending_utf8).into_owned();
        self.pending_utf8.clear();
        self.emit_text(&text, ops);
    }

    fn feed_csi(&mut self, byte: u8, ops: &mut Vec<Op>) {
        let (params, current, seen, private, dollar) = match &mut self.state {
            State::Csi {
                params,
                current,
                seen,
                private,
                dollar,
            } => (params, current, seen, private, dollar),
            _ => unreachable!(),
        };
        match byte {
            b'0'..=b'9' => {
                *current = current
                    .saturating_mul(10)
                    .saturating_add((byte - b'0') as u16);
                *seen = true;
            }
            b';' | b':' => {
                // `:` separates SGR sub-parameters (e.g. `4:3`); other
                // sequences never use it, so treating it like `;`
                // keeps unknown forms from leaking as text.
                params.push(*current);
                *current = 0;
                *seen = false;
            }
            b'$' => {
                *dollar = true;
            }
            b'?' | b'>' | b'!' | b'\'' | b'"' | b' ' => {
                // Private prefixes and intermediates: remember the first
                // marker (`?` selects DEC private modes) and keep going.
                if private.is_none() {
                    *private = Some(byte);
                }
            }
            _ => {
                params.push(*current);
                // Unknown or unsupported sequences produce nothing.
                let op = match byte {
                    b'A' => Some(Op::CursorUp(csi_count(params, *seen))),
                    b'B' => Some(Op::CursorDown(csi_count(params, *seen))),
                    b'C' => Some(Op::CursorForward(csi_count(params, *seen))),
                    b'D' => Some(Op::CursorBack(csi_count(params, *seen))),
                    b'E' => Some(Op::CursorDown(csi_count(params, *seen))),
                    b'F' => Some(Op::CursorUp(csi_count(params, *seen))),
                    b'G' => Some(Op::CursorPosition {
                        row: 0,
                        col: params.first().copied().unwrap_or(1).saturating_sub(1),
                    }),
                    b'H' | b'f' => {
                        // Missing parameters default to 1 (top-left), not 0.
                        let row = params.first().copied().unwrap_or(1).max(1) - 1;
                        let col = params.get(1).copied().unwrap_or(1).max(1) - 1;
                        Some(Op::CursorPosition { row, col })
                    }
                    b'J' => Some(Op::EraseDisplay(csi_flag(params, *seen) as u8)),
                    b'K' => Some(Op::EraseLine(csi_flag(params, *seen) as u8)),
                    b'L' => Some(Op::InsertLines(csi_count(params, *seen))),
                    b'M' => Some(Op::DeleteLines(csi_count(params, *seen))),
                    b'@' => Some(Op::InsertChars(csi_count(params, *seen))),
                    b'P' => Some(Op::DeleteChars(csi_count(params, *seen))),
                    b'X' => Some(Op::EraseChars(csi_count(params, *seen))),
                    b'b' => Some(Op::Repeat(csi_count(params, *seen))),
                    b'S' => Some(Op::ScrollUp(csi_count(params, *seen))),
                    b'T' => Some(Op::ScrollDown(csi_count(params, *seen))),
                    b's' => Some(Op::SaveCursor),
                    b'u' => Some(Op::RestoreCursor),
                    // Tab stop controls: CHT forward, CBT backward, TBC clear.
                    b'I' => Some(Op::ForwardTabs(csi_count(params, *seen))),
                    b'Z' => Some(Op::BackwardTabs(csi_count(params, *seen))),
                    b'g' => Some(Op::ClearTabStop(csi_flag(params, *seen) as u8)),
                    // DECSCUSR arrives as `CSI Ps SP q`.
                    b'q' if *private == Some(b' ') => {
                        Some(Op::SetCursorStyle(params.first().copied().unwrap_or(0)))
                    }
                    // DSR 6: the shell replies with the cursor position.
                    b'n' if csi_flag(params, *seen) == 6 => Some(Op::RequestCursorPosition),
                    // DSR 5: the shell answers "OK".
                    b'n' if csi_flag(params, *seen) == 5 => Some(Op::RequestStatusReport),
                    // Window manipulation: only the bare text area size
                    // in characters (`CSI 18 t`) is answered.
                    b't' if params.len() == 1 && params[0] == 18 => Some(Op::RequestTextAreaSize),
                    // Title stack: `CSI 22 t` pushes, `CSI 23 t` pops.
                    // A second parameter of 0 (icon and title) is the
                    // only other form acted on.
                    b't' if params.first() == Some(&22)
                        && params.get(1).is_none_or(|value| *value == 0)
                        && params.len() <= 2 =>
                    {
                        Some(Op::PushTitle)
                    }
                    b't' if params.first() == Some(&23)
                        && params.get(1).is_none_or(|value| *value == 0)
                        && params.len() <= 2 =>
                    {
                        Some(Op::PopTitle)
                    }
                    // DA1 (`CSI c` / `CSI 0 c`) and DA2 (`CSI > c`): the
                    // shell replies with what this terminal is.
                    b'c' if *private == Some(b'>') => {
                        Some(Op::RequestDeviceAttributes { secondary: true })
                    }
                    b'c' if private.is_none()
                        && (params.first().is_none_or(|value| *value == 0)) =>
                    {
                        Some(Op::RequestDeviceAttributes { secondary: false })
                    }
                    // DECRQM: report one mode state; several at once
                    // are left unanswered.
                    b'p' if *dollar => {
                        let mut modes = std::mem::take(params);
                        if !*seen {
                            modes.clear();
                        }
                        match (private, modes.as_slice()) {
                            (Some(b'?'), [mode]) => Some(Op::RequestModeReport {
                                private: true,
                                mode: *mode,
                            }),
                            (None, [mode]) => Some(Op::RequestModeReport {
                                private: false,
                                mode: *mode,
                            }),
                            _ => None,
                        }
                    }
                    b'r' => Some(Op::SetScrollRegion {
                        // A bare `CSI r` arrives as `[0]`; both zero
                        // means "reset to the full screen".
                        top: params.first().copied().unwrap_or(0),
                        bottom: params.get(1).copied().unwrap_or(0),
                    }),
                    b'm' => Some(Op::SetAttributes(sgr_attributes(params))),
                    // IRM is a non-private mode: `CSI 4 h` inserts.
                    b'h' if private.is_none() && params.first() == Some(&4) => {
                        Some(Op::SetInsertMode(true))
                    }
                    b'l' if private.is_none() && params.first() == Some(&4) => {
                        Some(Op::SetInsertMode(false))
                    }
                    b'h' | b'l' if *private == Some(b'?') => {
                        // The outer arm already pushed `current`; a bare
                        // `?h` leaves only that phantom zero.
                        let mut modes = std::mem::take(params);
                        if !*seen {
                            modes.clear();
                        }
                        if modes.is_empty() {
                            None
                        } else if byte == b'h' {
                            Some(Op::DecSet(modes))
                        } else {
                            Some(Op::DecReset(modes))
                        }
                    }
                    _ => None,
                };
                *params = Vec::new();
                self.state = State::Ground;
                if let Some(op) = op {
                    ops.push(op);
                }
            }
        }
    }
}

fn csi_count(params: &[u16], seen: bool) -> u16 {
    if seen {
        params.first().copied().unwrap_or(1).max(1)
    } else {
        1
    }
}

fn csi_flag(params: &[u16], seen: bool) -> u16 {
    if seen {
        params.first().copied().unwrap_or(0)
    } else {
        0
    }
}

fn sgr_attributes(params: &[u16]) -> Attributes {
    use crate::screen::Color;
    let mut attrs = Attributes::default();
    if params.is_empty() {
        return attrs;
    }
    let mut index = 0;
    while index < params.len() {
        match params[index] {
            0 => attrs = Attributes::default(),
            1 => attrs.bold = true,
            // 2 is faint; 22 resets to normal intensity (clears both).
            2 => attrs.dim = true,
            22 => {
                attrs.bold = false;
                attrs.dim = false;
            }
            4 => attrs.underline = true,
            5 | 6 => attrs.blink = true,
            7 => attrs.inverse = true,
            8 => attrs.conceal = true,
            9 => attrs.strikethrough = true,
            24 => attrs.underline = false,
            25 => attrs.blink = false,
            27 => attrs.inverse = false,
            28 => attrs.conceal = false,
            53 => attrs.overline = true,
            55 => attrs.overline = false,
            29 => attrs.strikethrough = false,
            30..=37 => attrs.fg = Color::Indexed((params[index] - 30) as u8),
            90..=97 => attrs.fg = Color::Indexed((params[index] - 90 + 8) as u8),
            38 => {
                index += extended_color(&params[index + 1..], &mut attrs.fg);
            }
            39 => attrs.fg = Color::Default,
            40..=47 => attrs.bg = Color::Indexed((params[index] - 40) as u8),
            100..=107 => attrs.bg = Color::Indexed((params[index] - 100 + 8) as u8),
            48 => {
                index += extended_color(&params[index + 1..], &mut attrs.bg);
            }
            49 => attrs.bg = Color::Default,
            58 => {
                index += extended_color(&params[index + 1..], &mut attrs.ul);
            }
            // 59 resets the underline color. `4:x` styles degrade to
            // a plain underline (4 sets it; other numbers are ignored
            // unless they mean something on their own, like 0).
            59 => attrs.ul = Color::Default,
            _ => {}
        }
        index += 1;
    }
    attrs
}

/// Parse an SGR extended color (`38;5;n`, `38;2;r;g;b` and the `48`
/// background forms). Returns how many extra parameters were consumed
/// (0 when the sequence is truncated, leaving the target unchanged).
fn extended_color(rest: &[u16], target: &mut crate::screen::Color) -> usize {
    use crate::screen::Color;
    match rest {
        [5, n, ..] => {
            *target = Color::Indexed(*n as u8);
            2
        }
        [2, r, g, b, ..] => {
            *target = Color::Rgb(*r as u8, *g as u8, *b as u8);
            4
        }
        _ => 0,
    }
}

/// DEC Special Graphics (VT220 Programmer Reference Manual, Table 2-4):
/// ASCII `0x5f..=0x7e` becomes the line-drawing glyph ncurses, dialog and
/// htop draw boxes with. Anything else passes through unchanged.
fn dec_graphics(ch: char) -> char {
    let code = ch as u32;
    if !(0x5f..=0x7e).contains(&code) {
        return ch;
    }
    const TABLE: [char; 32] = [
        '\u{00a0}', // 5f blank
        '\u{25c6}', // 60 black diamond
        '\u{2592}', // 61 medium shade
        '\u{2409}', // 62 symbol for HT
        '\u{240c}', // 63 symbol for FF
        '\u{240d}', // 64 symbol for CR
        '\u{240a}', // 65 symbol for LF
        '\u{00b0}', // 66 degree
        '\u{00b1}', // 67 plus-minus
        '\u{2424}', // 68 symbol for NL
        '\u{240b}', // 69 symbol for VT
        '\u{2518}', // 6a lower right corner
        '\u{2510}', // 6b upper right corner
        '\u{250c}', // 6c upper left corner
        '\u{2514}', // 6d lower left corner
        '\u{253c}', // 6e crossing lines
        '\u{23ba}', // 6f scan line 1
        '\u{23bb}', // 70 scan line 3
        '\u{2500}', // 71 scan line 5 (unified with box drawing)
        '\u{23bc}', // 72 scan line 7
        '\u{23bd}', // 73 scan line 9
        '\u{251c}', // 74 left tee
        '\u{2524}', // 75 right tee
        '\u{2534}', // 76 bottom tee
        '\u{252c}', // 77 top tee
        '\u{2502}', // 78 vertical line
        '\u{2264}', // 79 less than or equal
        '\u{2265}', // 7a greater than or equal
        '\u{03c0}', // 7b pi
        '\u{2260}', // 7c not equal
        '\u{00a3}', // 7d pound sign
        '\u{00b7}', // 7e middle dot
    ];
    TABLE[(code - 0x5f) as usize]
}

/// Decode the `OSC 52` tail (`<target> ; <base64>`). Returns `None` for
/// a read query (`?`), a malformed payload or text that is not UTF-8, so
/// an application never gets to inject garbage into the clipboard.
fn clipboard_write(tail: &[u8]) -> Option<String> {
    use base64::Engine as _;
    let split = tail.iter().position(|byte| *byte == b';')?;
    let payload = &tail[split + 1..];
    if payload == b"?" {
        // Reads would need the clipboard contents; not answered here.
        return None;
    }
    // Cap the encoded size so a stray sequence cannot ask for a huge
    // allocation (4 MiB of base64 is ~3 MiB of text).
    if payload.len() > 4 * 1024 * 1024 {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()?;
    String::from_utf8(decoded).ok()
}

fn is_utf8_start(byte: u8) -> bool {
    // A new leading byte while a sequence is incomplete means the previous
    // bytes were invalid.
    byte < 0x80 || (0xC0..0xF8).contains(&byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Color;

    fn parse(input: &[u8]) -> Vec<Op> {
        Parser::new().feed(input)
    }

    #[test]
    fn plain_text_is_split_into_characters() {
        assert_eq!(parse(b"hi"), vec![Op::Text('h'), Op::Text('i')]);
    }

    #[test]
    fn c0_controls_become_operations() {
        assert_eq!(
            parse(b"a\rb\nc\td"),
            vec![
                Op::Text('a'),
                Op::CarriageReturn,
                Op::Text('b'),
                Op::Newline,
                Op::Text('c'),
                Op::Tab,
                Op::Text('d'),
            ]
        );
    }

    #[test]
    fn multibyte_characters_survive_split_feeds() {
        let mut parser = Parser::new();
        let text = "こんにちは";
        let bytes = text.as_bytes();
        let mut ops = Vec::new();
        for chunk in bytes.chunks(2) {
            ops.extend(parser.feed(chunk));
        }
        let rebuilt: String = ops
            .into_iter()
            .filter_map(|op| match op {
                Op::Text(ch) => Some(ch),
                _ => None,
            })
            .collect();
        assert_eq!(rebuilt, text);
    }

    #[test]
    fn cursor_movement_defaults_to_one() {
        assert_eq!(parse(b"\x1b[A"), vec![Op::CursorUp(1)]);
        assert_eq!(parse(b"\x1b[3C"), vec![Op::CursorForward(3)]);
        assert_eq!(
            parse(b"\x1b[2;5H"),
            vec![Op::CursorPosition { row: 1, col: 4 }]
        );
        assert_eq!(
            parse(b"\x1b[H"),
            vec![Op::CursorPosition { row: 0, col: 0 }]
        );
    }

    #[test]
    fn erase_modes_are_preserved() {
        assert_eq!(parse(b"\x1b[2J"), vec![Op::EraseDisplay(2)]);
        assert_eq!(parse(b"\x1b[K"), vec![Op::EraseLine(0)]);
        assert_eq!(parse(b"\x1b[1K"), vec![Op::EraseLine(1)]);
    }

    #[test]
    fn osc_dynamic_colors_parse() {
        // OSC 4 sets entries; several pairs work in one sequence.
        assert_eq!(
            parse(b"\x1b]4;1;rgb:ff/0/0\x07"),
            vec![Op::SetPalette {
                index: 1,
                rgb: [255, 0, 0]
            }]
        );
        assert_eq!(
            parse(b"\x1b]4;2;#00ff00;3;rgb:0/0/ff\x1b\\"),
            vec![
                Op::SetPalette {
                    index: 2,
                    rgb: [0, 255, 0]
                },
                Op::SetPalette {
                    index: 3,
                    rgb: [0, 0, 255]
                },
            ]
        );
        // `?` asks instead of setting; bad pairs are skipped.
        assert_eq!(
            parse(b"\x1b]4;5;?\x07"),
            vec![Op::QueryPalette { index: 5 }]
        );
        assert_eq!(
            parse(b"\x1b]4;300;red;7;#fff\x07"),
            vec![Op::SetPalette {
                index: 7,
                rgb: [255, 255, 255]
            }]
        );
        assert!(parse(b"\x1b]4;1\x07").is_empty());
        // OSC 10/11 set or query the default colors.
        assert_eq!(
            parse(b"\x1b]10;#123456\x07"),
            vec![Op::SetDefaultColor {
                code: 10,
                rgb: [0x12, 0x34, 0x56]
            }]
        );
        assert_eq!(
            parse(b"\x1b]11;?\x07"),
            vec![Op::QueryDefaultColor { code: 11 }]
        );
        assert!(parse(b"\x1b]10;red\x07").is_empty());
        assert!(parse(b"\x1b]10;#fff;extra\x07").is_empty());
        // Short and long hex forms scale to 8 bits.
        assert_eq!(
            parse(b"\x1b]4;0;#abc\x07"),
            vec![Op::SetPalette {
                index: 0,
                rgb: [0xaa, 0xbb, 0xcc]
            }]
        );
        assert_eq!(
            parse(b"\x1b]4;0;#aaaabbbbcccc\x07"),
            vec![Op::SetPalette {
                index: 0,
                rgb: [0xaa, 0xbb, 0xcc]
            }]
        );
    }

    #[test]
    fn dcs_apc_sos_pm_are_consumed_and_ignored() {
        // Payloads never leak as text, whatever the introducer is.
        for intro in *b"PX^_" {
            let mut seq = vec![0x1b, intro];
            seq.extend_from_slice(b"1$r0;1$q\"p");
            seq.extend_from_slice(b"\x1b\\");
            seq.extend_from_slice(b"ok");
            let ops = parse(&seq);
            assert_eq!(
                ops,
                vec![Op::Text('o'), Op::Text('k')],
                "introducer {intro:#x}"
            );
        }
        // Split feeds keep swallowing until ST arrives.
        let mut parser = Parser::new();
        let mut ops = parser.feed(b"\x1bPpayload");
        assert!(ops.is_empty());
        ops.extend(parser.feed(b" more\x1b\\hi"));
        assert_eq!(ops, vec![Op::Text('h'), Op::Text('i')]);
        // A non-ST byte after ESC aborts and is reinterpreted from
        // Ground (the ESC is dropped, same as OSC).
        let mut parser = Parser::new();
        let ops = parser.feed(b"\x1bPabc\x1bX");
        assert_eq!(ops, vec![Op::Text('X')]);
    }

    #[test]
    fn sgr_underline_color_sets_and_clears() {
        let ops = parse(b"\x1b[58;2;255;0;0mX\x1b[59mY");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes {
                ul: Color::Rgb(255, 0, 0),
                ..
            })
        ));
        assert_eq!(ops[2], Op::SetAttributes(Attributes::default()));
        // Colon sub-parameters work the same as semicolons.
        let ops = parse(b"\x1b[58:5:200mX");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes {
                ul: Color::Indexed(200),
                ..
            })
        ));
    }

    #[test]
    fn sgr_colon_params_do_not_leak_as_text() {
        // `4:3` is a curly underline elsewhere; here it degrades to a
        // plain underline with no leftover text.
        assert_eq!(
            parse(b"\x1b[4:3mX"),
            vec![
                Op::SetAttributes(Attributes {
                    underline: true,
                    ..Attributes::default()
                }),
                Op::Text('X'),
            ]
        );
        // An unknown colon form is consumed, never printed.
        assert_eq!(
            parse(b"\x1b[999:888mX"),
            vec![Op::SetAttributes(Attributes::default()), Op::Text('X')]
        );
    }

    #[test]
    fn sgr_blink_sets_and_clears() {
        // Both slow (5) and rapid (6) blink the same way.
        let ops = parse(b"\x1b[5mX\x1b[6mY\x1b[25mZ");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes { blink: true, .. })
        ));
        assert!(matches!(
            ops[2],
            Op::SetAttributes(Attributes { blink: true, .. })
        ));
        assert!(matches!(
            ops[4],
            Op::SetAttributes(Attributes { blink: false, .. })
        ));
        // SGR 0 clears it with everything else.
        let ops = parse(b"\x1b[5;1mX\x1b[0mY");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes {
                blink: true,
                bold: true,
                ..
            })
        ));
        assert_eq!(ops[2], Op::SetAttributes(Attributes::default()));
    }

    #[test]
    fn sgr_overline_sets_and_clears() {
        let ops = parse(b"\x1b[53mX\x1b[55mY");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes { overline: true, .. })
        ));
        assert!(matches!(
            ops[2],
            Op::SetAttributes(Attributes {
                overline: false,
                ..
            })
        ));
        let ops = parse(b"\x1b[53;1mX\x1b[0mY");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes {
                overline: true,
                bold: true,
                ..
            })
        ));
        assert_eq!(ops[2], Op::SetAttributes(Attributes::default()));
    }

    #[test]
    fn sgr_conceal_sets_and_clears() {
        let ops = parse(b"\x1b[8mX\x1b[28mY");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes { conceal: true, .. })
        ));
        assert!(matches!(
            ops[2],
            Op::SetAttributes(Attributes { conceal: false, .. })
        ));
        let ops = parse(b"\x1b[8;1mX\x1b[0mY");
        assert!(matches!(
            ops[0],
            Op::SetAttributes(Attributes {
                conceal: true,
                bold: true,
                ..
            })
        ));
        assert_eq!(ops[2], Op::SetAttributes(Attributes::default()));
    }

    #[test]
    fn bel_rings_and_nul_stays_silent() {
        assert_eq!(
            parse(b"a\x07b"),
            vec![Op::Text('a'), Op::Bell, Op::Text('b')]
        );
        assert_eq!(parse(b"a\x00b"), vec![Op::Text('a'), Op::Text('b')]);
        // BEL inside OSC is still the terminator, not a bell.
        assert_eq!(
            parse(b"\x1b]2;title\x07"),
            vec![Op::SetTitle("title".into())]
        );
    }

    #[test]
    fn osc_hyperlinks_open_and_close() {
        // `params ; URI` opens; an empty URI closes.
        assert_eq!(
            parse(b"\x1b]8;;https://example.com\x07"),
            vec![Op::SetHyperlink(Some("https://example.com".into()))]
        );
        assert_eq!(
            parse(b"\x1b]8;id=1;https://example.com/a b\x1b\\"),
            vec![Op::SetHyperlink(Some("https://example.com/a b".into()))]
        );
        assert_eq!(parse(b"\x1b]8;;\x07"), vec![Op::SetHyperlink(None)]);
        // No URI part at all is ignored, as are other OSC numbers.
        assert!(parse(b"\x1b]8;id=1\x07").is_empty());
        // Split feeds hold until ST arrives.
        let mut parser = Parser::new();
        let mut ops = parser.feed(b"\x1b]8;;https://exa");
        assert!(ops.is_empty());
        ops.extend(parser.feed(b"mple.com\x07after"));
        assert_eq!(
            ops,
            vec![
                Op::SetHyperlink(Some("https://example.com".into())),
                Op::Text('a'),
                Op::Text('f'),
                Op::Text('t'),
                Op::Text('e'),
                Op::Text('r'),
            ]
        );
    }

    #[test]
    fn osc_titles_become_set_title_ops() {
        // BEL terminator, both 0 and 2.
        assert_eq!(
            parse(b"\x1b]0;icon and title\x07"),
            vec![Op::SetTitle("icon and title".into())]
        );
        assert_eq!(
            parse("\x1b]2;こんにちは\x07".as_bytes()),
            vec![Op::SetTitle("こんにちは".into())]
        );
        // ST terminator.
        assert_eq!(
            parse(b"\x1b]2;st title\x1b\\"),
            vec![Op::SetTitle("st title".into())]
        );
        // Other OSC numbers are ignored, as are payloads without ';'.
        // (OSC 8 hyperlinks are parsed; see `osc_hyperlinks_open_and_close`.)
        assert!(parse(b"\x1b]7;file://host/path\x07").is_empty());
        assert!(parse(b"\x1b]2-no-semicolon\x07").is_empty());
        // Split feeds keep the payload.
        let mut parser = Parser::new();
        let mut ops = parser.feed(b"\x1b]2;split");
        ops.extend(parser.feed(b" title\x07rest"));
        assert_eq!(
            ops,
            vec![
                Op::SetTitle("split title".into()),
                Op::Text('r'),
                Op::Text('e'),
                Op::Text('s'),
                Op::Text('t'),
            ]
        );
        // A non-ST byte after ESC aborts the sequence and is reinterpreted.
        assert_eq!(parse(b"\x1b]2;ab\x1bX"), vec![Op::Text('X')]);
    }

    #[test]
    fn dec_private_modes_become_set_reset_ops() {
        assert_eq!(parse(b"\x1b[?1049h"), vec![Op::DecSet(vec![1049])]);
        assert_eq!(parse(b"\x1b[?1049l"), vec![Op::DecReset(vec![1049])]);
        assert_eq!(
            parse(b"\x1b[?1047;1048h"),
            vec![Op::DecSet(vec![1047, 1048])]
        );
        // Other DEC modes parse but are ignored by the screen.
        assert_eq!(parse(b"\x1b[?25h"), vec![Op::DecSet(vec![25])]);
        assert_eq!(parse(b"\x1b[?2004l"), vec![Op::DecReset(vec![2004])]);
        // No number means no modes; other prefixes are not DEC.
        assert!(parse(b"\x1b[?h").is_empty());
        assert!(parse(b"\x1b[>4h").is_empty());
    }

    #[test]
    fn sgr_colors_and_reset_work() {
        let ops = parse(b"\x1b[1;31mX\x1b[0mY");
        assert_eq!(
            ops,
            vec![
                Op::SetAttributes(Attributes {
                    bold: true,
                    fg: Color::Indexed(1),
                    bg: Color::Default,
                    ..Attributes::default()
                }),
                Op::Text('X'),
                Op::SetAttributes(Attributes::default()),
                Op::Text('Y'),
            ]
        );
    }

    #[test]
    fn cursor_style_parses_from_decscusr() {
        // `CSI Ps SP q`: 3/4 underline, 5/6 bar, everything else block.
        assert_eq!(parse(b"\x1b[3 q"), vec![Op::SetCursorStyle(3)]);
        assert_eq!(parse(b"\x1b[5 q"), vec![Op::SetCursorStyle(5)]);
        assert_eq!(parse(b"\x1b[2 q"), vec![Op::SetCursorStyle(2)]);
        assert_eq!(parse(b"\x1b[ q"), vec![Op::SetCursorStyle(0)]);
        // Without the SP intermediate it is not DECSCUSR.
        assert!(parse(b"\x1b[3q").is_empty());
    }

    #[test]
    fn reset_and_alignment_sequences_parse() {
        // RIS and DECALN; `ESC #` with anything else is dropped.
        assert_eq!(parse(b"\x1bc"), vec![Op::Reset]);
        assert_eq!(parse(b"\x1b#8"), vec![Op::AlignScreen]);
        assert!(parse(b"\x1b#3").is_empty());
        // ED 3 erases the scrollback only.
        assert_eq!(parse(b"\x1b[3J"), vec![Op::EraseDisplay(3)]);
    }

    #[test]
    fn tab_stop_controls_parse() {
        assert_eq!(parse(b"\x1bH"), vec![Op::SetTabStop]);
        assert_eq!(parse(b"\x1b[g"), vec![Op::ClearTabStop(0)]);
        assert_eq!(parse(b"\x1b[3g"), vec![Op::ClearTabStop(3)]);
        assert_eq!(parse(b"\x1b[I"), vec![Op::ForwardTabs(1)]);
        assert_eq!(parse(b"\x1b[3I"), vec![Op::ForwardTabs(3)]);
        assert_eq!(parse(b"\x1b[Z"), vec![Op::BackwardTabs(1)]);
        assert_eq!(parse(b"\x1b[2Z"), vec![Op::BackwardTabs(2)]);
    }

    #[test]
    fn insert_mode_parses_from_non_private_csi() {
        assert_eq!(parse(b"\x1b[4h"), vec![Op::SetInsertMode(true)]);
        assert_eq!(parse(b"\x1b[4l"), vec![Op::SetInsertMode(false)]);
        // DEC private 4 (origin mode) is a different mode entirely, and
        // other non-private modes are not acted on.
        assert_eq!(parse(b"\x1b[?4h"), vec![Op::DecSet(vec![4])]);
        assert!(parse(b"\x1b[24h").is_empty());
    }

    #[test]
    fn osc52_writes_the_clipboard() {
        // `52 ; c ; <base64>` decodes to the clipboard text.
        assert_eq!(
            parse(b"\x1b]52;c;aGVsbG8=\x07"),
            vec![Op::SetClipboard("hello".into())]
        );
        // Any target works, and ST terminates too.
        assert_eq!(
            parse(b"\x1b]52;7;MTIz\x1b\\"),
            vec![Op::SetClipboard("123".into())]
        );
        // A read query, a bad base64 payload and non-UTF-8 text are all
        // dropped rather than reaching the clipboard.
        assert!(parse(b"\x1b]52;c;?\x07").is_empty());
        assert!(parse(b"\x1b]52;c;not base64!!\x07").is_empty());
        assert!(parse(b"\x1b]52;c;/w==\x07").is_empty());
        // A missing target or payload is ignored, and so is a payload
        // too large to be a plausible clipboard write.
        assert!(parse(b"\x1b]52;c\x07").is_empty());
        assert!(parse(b"\x1b]52;\x07").is_empty());
        let huge = "A".repeat(5 * 1024 * 1024);
        assert!(parse(format!("\x1b]52;c;{huge}\x07").as_bytes()).is_empty());
        // Titles still work alongside clipboard writes.
        assert_eq!(
            parse(b"\x1b]0;t\x07\x1b]52;c;aGk=\x07"),
            vec![Op::SetTitle("t".into()), Op::SetClipboard("hi".into())]
        );
    }

    #[test]
    fn dec_special_graphics_maps_line_drawing() {
        // G0 designated as graphics: box-drawing letters become glyphs,
        // and `ESC ( B` switches back to ASCII.
        let mut parser = Parser::new();
        assert_eq!(
            parser.feed(b"\x1b(0jklmqx\x1b(B"),
            vec![
                Op::Text('\u{2518}'),
                Op::Text('\u{2510}'),
                Op::Text('\u{250c}'),
                Op::Text('\u{2514}'),
                Op::Text('\u{2500}'),
                Op::Text('\u{2502}'),
            ]
        );
        assert_eq!(parser.feed(b"jklmqx"), parse(b"jklmqx"));
        // Uppercase, digits and non-ASCII text are untouched; the
        // lowercase letters in 0x60..=0x7e follow the DEC table
        // (`b`/`c` are the HT/FF symbols, not letters).
        assert_eq!(
            parser.feed(b"\x1b(0A1\xe3\x81\x82"),
            vec![Op::Text('A'), Op::Text('1'), Op::Text('\u{3042}')]
        );
        assert_eq!(
            parser.feed(b"\x1b(0bc"),
            vec![Op::Text('\u{2409}'), Op::Text('\u{240c}')]
        );
    }

    #[test]
    fn dec_special_graphics_via_g1_and_shift_out() {
        // `ESC ) 0` designates G1; SO selects it, SI returns to G0.
        let mut parser = Parser::new();
        assert_eq!(
            parser.feed(b"\x1b)0\x0ejkl\x0fjkl"),
            vec![
                Op::Text('\u{2518}'),
                Op::Text('\u{2510}'),
                Op::Text('\u{250c}'),
                Op::Text('j'),
                Op::Text('k'),
                Op::Text('l'),
            ]
        );
        // An unknown designation (user-defined set) maps nothing.
        let mut parser = Parser::new();
        assert_eq!(parser.feed(b"\x1b(Ujkl"), parse(b"jkl"));
    }

    #[test]
    fn device_attribute_queries_parse() {
        // DA1: plain and explicit zero; DA2 uses the `>` private marker.
        assert_eq!(
            parse(b"\x1b[c"),
            vec![Op::RequestDeviceAttributes { secondary: false }]
        );
        assert_eq!(
            parse(b"\x1b[0c"),
            vec![Op::RequestDeviceAttributes { secondary: false }]
        );
        assert_eq!(
            parse(b"\x1b[>c"),
            vec![Op::RequestDeviceAttributes { secondary: true }]
        );
        assert_eq!(
            parse(b"\x1b[>0c"),
            vec![Op::RequestDeviceAttributes { secondary: true }]
        );
        // Other parameters are not a device attributes request.
        assert!(parse(b"\x1b[3c").is_empty());
        assert!(parse(b"\x1b[?c").is_empty());
    }

    #[test]
    fn cursor_report_request_parses() {
        // DSR 6 asks where the cursor is, 5 asks for a status reply.
        assert_eq!(parse(b"\x1b[6n"), vec![Op::RequestCursorPosition]);
        assert_eq!(parse(b"\x1b[?6n"), vec![Op::RequestCursorPosition]);
        assert_eq!(parse(b"\x1b[5n"), vec![Op::RequestStatusReport]);
        // Other DSR codes are not acted on.
        assert!(parse(b"\x1b[0n").is_empty());
        assert!(parse(b"\x1b[2n").is_empty());
    }

    #[test]
    fn window_text_area_size_query_parses() {
        assert_eq!(parse(b"\x1b[18t"), vec![Op::RequestTextAreaSize]);
        // Other window manipulation codes are left alone.
        assert!(parse(b"\x1b[14t").is_empty());
        assert!(parse(b"\x1b[16t").is_empty());
        assert!(parse(b"\x1b[8;24;80t").is_empty());
        assert!(parse(b"\x1b[18;1t").is_empty());
    }

    #[test]
    fn title_stack_push_and_pop_parse() {
        assert_eq!(parse(b"\x1b[22t"), vec![Op::PushTitle]);
        assert_eq!(parse(b"\x1b[23t"), vec![Op::PopTitle]);
        assert_eq!(parse(b"\x1b[22;0t"), vec![Op::PushTitle]);
        assert_eq!(parse(b"\x1b[23;0t"), vec![Op::PopTitle]);
        // Icon-only stacks and other forms stay unanswered.
        assert!(parse(b"\x1b[22;1t").is_empty());
        assert!(parse(b"\x1b[23;2t").is_empty());
        assert!(parse(b"\x1b[22;0;1t").is_empty());
    }

    #[test]
    fn mode_report_queries_parse() {
        // DECRQM for DEC private and ANSI modes.
        assert_eq!(
            parse(b"\x1b[?25$p"),
            vec![Op::RequestModeReport {
                private: true,
                mode: 25
            }]
        );
        assert_eq!(
            parse(b"\x1b[4$p"),
            vec![Op::RequestModeReport {
                private: false,
                mode: 4
            }]
        );
        // Several modes at once, a missing mode, and a `$` without a
        // private marker on a private final byte stay unanswered.
        assert!(parse(b"\x1b[?25;7$p").is_empty());
        assert!(parse(b"\x1b[?$p").is_empty());
        assert!(parse(b"\x1b[$p").is_empty());
        assert!(parse(b"\x1b[?25p").is_empty());
    }

    #[test]
    fn cursor_save_and_restore_parse() {
        // DECSC/DECRC and their CSI equivalents produce the same ops.
        assert_eq!(parse(b"\x1b7"), vec![Op::SaveCursor]);
        assert_eq!(parse(b"\x1b8"), vec![Op::RestoreCursor]);
        assert_eq!(parse(b"\x1b[s"), vec![Op::SaveCursor]);
        assert_eq!(parse(b"\x1b[u"), vec![Op::RestoreCursor]);
        // Same bytes, spelled out explicitly.
        assert_eq!(parse(&[0x1b, b'[', b'u']), vec![Op::RestoreCursor]);
    }

    #[test]
    fn index_and_reverse_index_parse() {
        // IND, RI and NEL, plus their single-byte C1 forms.
        assert_eq!(parse(b"\x1bD"), vec![Op::Index]);
        assert_eq!(parse(b"\x1bM"), vec![Op::ReverseIndex]);
        assert_eq!(parse(b"\x1bE"), vec![Op::Newline]);
        assert_eq!(parse(&[0x84]), vec![Op::Index]);
        assert_eq!(parse(&[0x85]), vec![Op::Newline]);
        assert_eq!(parse(&[0x8d]), vec![Op::ReverseIndex]);
    }

    #[test]
    fn edit_ops_parse_with_count_or_default_one() {
        assert_eq!(parse(b"\x1b[2L"), vec![Op::InsertLines(2)]);
        assert_eq!(parse(b"\x1b[L"), vec![Op::InsertLines(1)]);
        assert_eq!(parse(b"\x1b[3M"), vec![Op::DeleteLines(3)]);
        assert_eq!(parse(b"\x1b[@"), vec![Op::InsertChars(1)]);
        assert_eq!(parse(b"\x1b[2P"), vec![Op::DeleteChars(2)]);
        assert_eq!(parse(b"\x1b[4X"), vec![Op::EraseChars(4)]);
        assert_eq!(parse(b"\x1b[S"), vec![Op::ScrollUp(1)]);
        assert_eq!(parse(b"\x1b[2T"), vec![Op::ScrollDown(2)]);
        assert_eq!(parse(b"\x1b[5b"), vec![Op::Repeat(5)]);
        assert_eq!(parse(b"\x1b[b"), vec![Op::Repeat(1)]);
    }

    #[test]
    fn scroll_region_params_parse() {
        // `CSI top ; bottom r`; a bare `CSI r` resets to full screen.
        assert_eq!(
            parse(b"\x1b[2;4r"),
            vec![Op::SetScrollRegion { top: 2, bottom: 4 }]
        );
        assert_eq!(
            parse(b"\x1b[r"),
            vec![Op::SetScrollRegion { top: 0, bottom: 0 }]
        );
        assert_eq!(
            parse(b"\x1b[3r"),
            vec![Op::SetScrollRegion { top: 3, bottom: 0 }]
        );
    }

    #[test]
    fn sgr_dim_parses_and_clears_with_normal_intensity() {
        let ops = parse(b"\x1b[2mX");
        assert_eq!(
            ops,
            vec![
                Op::SetAttributes(Attributes {
                    dim: true,
                    ..Attributes::default()
                }),
                Op::Text('X'),
            ]
        );
        // 22 clears faint as well as bold (normal intensity).
        let ops = parse(b"\x1b[1;2;22mX");
        assert_eq!(
            ops,
            vec![Op::SetAttributes(Attributes::default()), Op::Text('X'),]
        );
    }

    #[test]
    fn sgr_modifiers_parse_and_clear() {
        // 4 underline, 7 inverse, 9 strikethrough in one sequence.
        let ops = parse(b"\x1b[4;7;9mX");
        assert_eq!(
            ops,
            vec![
                Op::SetAttributes(Attributes {
                    underline: true,
                    inverse: true,
                    strikethrough: true,
                    ..Attributes::default()
                }),
                Op::Text('X'),
            ]
        );
        // Individual off codes clear only their own flag.
        let ops = parse(b"\x1b[4;7;9;24;27;29mX");
        assert_eq!(
            ops,
            vec![Op::SetAttributes(Attributes::default()), Op::Text('X'),]
        );
        // Reset clears everything including modifiers.
        assert_eq!(
            parse(b"\x1b[4;7;9m\x1b[0m"),
            vec![
                Op::SetAttributes(Attributes {
                    underline: true,
                    inverse: true,
                    strikethrough: true,
                    ..Attributes::default()
                }),
                Op::SetAttributes(Attributes::default()),
            ]
        );
    }

    #[test]
    fn sgr_extended_colors_parse() {
        use crate::screen::Color;
        let ops = parse(b"\x1b[38;5;200mX\x1b[48;2;10;20;30mY\x1b[0mZ");
        assert_eq!(
            ops,
            vec![
                Op::SetAttributes(Attributes {
                    bold: false,
                    fg: Color::Indexed(200),
                    bg: Color::Default,
                    ..Attributes::default()
                }),
                Op::Text('X'),
                // Each sequence carries complete state: fg resets here.
                Op::SetAttributes(Attributes {
                    bold: false,
                    fg: Color::Default,
                    bg: Color::Rgb(10, 20, 30),
                    ..Attributes::default()
                }),
                Op::Text('Y'),
                Op::SetAttributes(Attributes::default()),
                Op::Text('Z'),
            ]
        );
        assert_eq!(
            parse(b"\x1b[38;5m"),
            vec![Op::SetAttributes(Attributes {
                blink: true,
                ..Attributes::default()
            })]
        );
        // A truncated truecolor still degrades to the SGR codes its
        // numbers carry (`2` is faint); malformed input never errors.
        assert_eq!(
            parse(b"\x1b[38;2;10;20m"),
            vec![Op::SetAttributes(Attributes {
                dim: true,
                ..Attributes::default()
            })]
        );
        // Foreground 39 and background 49 reset to the default.
        let ops = parse(b"\x1b[38;5;200;48;5;22mX\x1b[39;49mY");
        assert_eq!(
            ops,
            vec![
                // One sequence accumulates fg and bg together.
                Op::SetAttributes(Attributes {
                    bold: false,
                    fg: Color::Indexed(200),
                    bg: Color::Indexed(22),
                    ..Attributes::default()
                }),
                Op::Text('X'),
                Op::SetAttributes(Attributes::default()),
                Op::Text('Y'),
            ]
        );
    }

    #[test]
    fn unknown_sequences_are_dropped_without_losing_text() {
        assert_eq!(
            parse(b"a\x1b[?25lBC"),
            vec![
                Op::Text('a'),
                Op::DecReset(vec![25]),
                Op::Text('B'),
                Op::Text('C'),
            ]
        );
        // Non-DEC prefixes still vanish; DA2 is now a known request.
        assert_eq!(
            parse(b"\x1b[>0c\x1b[?1;2cX"),
            vec![
                Op::RequestDeviceAttributes { secondary: true },
                Op::Text('X'),
            ]
        );
    }

    #[test]
    fn incomplete_sequences_wait_for_more_bytes() {
        let mut parser = Parser::new();
        assert!(parser.feed(b"\x1b[").is_empty());
        assert_eq!(parser.feed(b"2J"), vec![Op::EraseDisplay(2)]);
    }
}
