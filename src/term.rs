//! The terminal state behind a tab: a VT100/xterm parser (the `vt100` crate)
//! plus the replies a real terminal sends (cursor position, device attributes),
//! the window title and the bell.

use std::num::NonZeroU16;

#[derive(Default)]
pub struct Callbacks {
    /// Bytes the terminal must send back to the server (answers to queries).
    pub responses: Vec<u8>,
    pub title: Option<String>,
    pub bell: bool,
}

impl vt100::Callbacks for Callbacks {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = Some(clean_title(title));
    }

    fn set_window_icon_name(&mut self, s: &mut vt100::Screen, name: &[u8]) {
        if self.title.is_none() {
            self.set_window_title(s, name);
        }
    }

    fn unhandled_csi(&mut self, screen: &mut vt100::Screen, i1: Option<u8>, _i2: Option<u8>, params: &[&[u16]], c: char) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, c) {
            // Device status report: 5 = "are you OK", 6 = cursor position.
            (None, 'n') if first == 5 => self.responses.extend_from_slice(b"\x1b[0n"),
            (None, 'n') if first == 6 => {
                let (row, col) = screen.cursor_position();
                self.responses.extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            // Primary device attributes: a VT220 with ANSI colour.
            (None, 'c') if first == 0 => self.responses.extend_from_slice(b"\x1b[?62;22c"),
            // Secondary device attributes.
            (Some(b'>'), 'c') if first == 0 => self.responses.extend_from_slice(b"\x1b[>1;10;0c"),
            _ => {}
        }
    }
}

/// A remote window title made safe to show: no control characters and no
/// bidirectional overrides (which could make a title read differently from
/// the text it holds), at most 120 characters.
pub fn clean_title(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).chars().filter(|c| !c.is_control() && !is_bidi_control(*c)).take(120).collect()
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Most scrollback lines a tab may keep (each line costs about 32 bytes per column).
pub const MAX_SCROLLBACK: usize = 50_000;

pub struct Term {
    pub parser: vt100::Parser<Callbacks>,
    /// Bumped on every change, so the UI knows when to redraw.
    pub generation: u64,
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).unwrap_or(NonZeroU16::MIN)
}

impl Term {
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Term {
        Term { parser: vt100::Parser::new_with_callbacks(nz(rows), nz(cols), scrollback.min(MAX_SCROLLBACK), Callbacks::default()), generation: 0 }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn size(&self) -> (u16, u16) {
        let (r, c) = self.parser.screen().size();
        (r.get(), c.get())
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.set_size(nz(rows), nz(cols));
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.parser.callbacks_mut().responses)
    }

    pub fn take_title(&mut self) -> Option<String> {
        self.parser.callbacks_mut().title.take()
    }

    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.parser.callbacks_mut().bell)
    }

    /// The text of a row on screen (scrollback offset applied), trailing spaces trimmed.
    pub fn row_text(&self, row: u16) -> String {
        let s = self.screen();
        let (_, cols) = self.size();
        s.contents_between(row, 0, row, cols).trim_end().to_string()
    }

    /// The whole visible screen as text.
    pub fn contents(&self) -> String {
        self.screen().contents()
    }

    pub fn scroll_to(&mut self, offset: usize) {
        self.parser.screen_mut().set_scrollback(offset);
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn scroll_offset(&self) -> usize {
        self.screen().scrollback()
    }

    /// The line number (counted from the oldest scrollback line) of a row on screen.
    pub fn line_of_row(&self, row: u16) -> usize {
        self.screen().scrollback_len() - self.scroll_offset() + row as usize
    }

    /// Scrolls so that a line is visible, in the middle when it has to move.
    pub fn show_line(&mut self, line: usize) {
        let (rows, len) = (self.size().0 as usize, self.screen().scrollback_len());
        let top = len - self.scroll_offset();
        if line < top || line >= top + rows {
            self.scroll_to((len + rows / 2).saturating_sub(line).min(len));
        }
    }

    /// Finds text in the scrollback and on the screen, oldest first, ignoring
    /// case. A match that wraps onto the next row is not found.
    pub fn find(&mut self, query: &str) -> Vec<Match> {
        let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
        let q: Vec<char> = query.chars().map(fold).collect();
        let mut out = Vec::new();
        if q.is_empty() {
            return out;
        }
        let (rows, cols) = self.size();
        let len = self.screen().scrollback_len();
        let before = self.scroll_offset();
        let mut line = 0usize;
        let mut text: Vec<(char, u16)> = Vec::new();
        while line < len + rows as usize && out.len() < MAX_MATCHES {
            // `line` becomes the top row (or, on the last page, a row further down).
            let offset = len.saturating_sub(line);
            self.parser.screen_mut().set_scrollback(offset);
            for row in (line + offset - len) as u16..rows {
                text.clear();
                for col in 0..cols {
                    let Some(cell) = self.screen().cell(row, col) else { break };
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let s = cell.contents();
                    if s.is_empty() {
                        text.push((' ', col));
                    }
                    text.extend(s.chars().map(|c| (fold(c), col)));
                }
                let mut i = 0;
                while i + q.len() <= text.len() {
                    if text[i..i + q.len()].iter().map(|t| t.0).eq(q.iter().copied()) {
                        out.push(Match { line, from: text[i].1, to: text[i + q.len() - 1].1 });
                        i += q.len();
                    } else {
                        i += 1;
                    }
                }
                line += 1;
            }
        }
        self.parser.screen_mut().set_scrollback(before);
        out
    }
}

/// Most matches `find` returns.
const MAX_MATCHES: usize = 10_000;

/// A place where searched text was found: a line and its first and last column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub line: usize,
    pub from: u16,
    pub to: u16,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_cursor_and_alternate_screen() {
        let mut t = Term::new(24, 80, 100);
        t.feed(b"hello \x1b[1;31mred\x1b[0m world\r\n");
        let s = t.screen();
        assert_eq!(s.cell(0, 6).unwrap().contents(), "r");
        assert_eq!(s.cell(0, 6).unwrap().fgcolor(), vt100::Color::Idx(1));
        assert!(s.cell(0, 6).unwrap().bold());
        assert_eq!(s.cursor_position(), (1, 0));
        // Full-screen apps (vim, htop) use the alternate screen.
        t.feed(b"\x1b[?1049h\x1b[2J\x1b[5;10HFULL");
        assert!(t.screen().alternate_screen());
        assert_eq!(t.row_text(4).trim(), "FULL");
        t.feed(b"\x1b[?1049l");
        assert!(!t.screen().alternate_screen());
        assert!(t.row_text(0).starts_with("hello red world"));
    }

    #[test]
    fn answers_queries() {
        let mut t = Term::new(24, 80, 0);
        t.feed(b"\x1b[3;7H\x1b[6n\x1b[c");
        assert_eq!(t.take_responses(), b"\x1b[3;7R\x1b[?62;22c");
        t.feed(b"\x1b]0;my title\x07\x07");
        assert_eq!(t.take_title().as_deref(), Some("my title"));
        assert!(t.take_bell());
    }

    #[test]
    fn hostile_sequences_are_harmless() {
        let mut t = Term::new(24, 80, 0);
        // OSC 52 clipboard write and read, a bidi-override title, a resize request, ENQ.
        t.feed(b"\x1b]52;c;ZXZpbA==\x07\x1b]52;c;?\x07\x1b[8;200;400t\x05");
        t.feed("\x1b]0;safe\u{202e}txt.exe\u{2066}\x07".as_bytes());
        assert_eq!(t.take_title().as_deref(), Some("safetxt.exe"));
        assert!(t.take_responses().is_empty(), "nothing is sent back for clipboard, resize or ENQ");
        assert_eq!(t.size(), (24, 80), "the server cannot resize the window");
    }

    #[test]
    fn scrollback_is_capped() {
        let mut t = Term::new(2, 10, usize::MAX);
        for i in 0..(MAX_SCROLLBACK + 100) {
            t.feed(format!("{i}\r\n").as_bytes());
        }
        t.scroll_to(usize::MAX);
        assert_eq!(t.scroll_offset(), MAX_SCROLLBACK);
    }

    #[test]
    fn wide_and_rtl_text_and_resize() {
        let mut t = Term::new(5, 20, 10);
        t.feed("日本 سلاو کوردی".as_bytes());
        let s = t.screen();
        assert!(s.cell(0, 0).unwrap().is_wide());
        assert!(s.cell(0, 1).unwrap().is_wide_continuation());
        assert!(t.row_text(0).contains("سلاو"));
        t.resize(10, 40);
        assert_eq!(t.size(), (10, 40));
        assert!(t.row_text(0).contains("کوردی"));
    }

    #[test]
    fn scrollback() {
        let mut t = Term::new(3, 10, 50);
        for i in 0..10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(t.row_text(0), "line8");
        t.scroll_to(3);
        assert_eq!(t.row_text(0), "line5");
        t.scroll_to(0);
        assert_eq!(t.row_text(1), "line9");
    }

    #[test]
    fn find_in_scrollback() {
        let mut t = Term::new(4, 30, 100);
        for i in 0..25 {
            t.feed(format!("line {i}\r\n").as_bytes());
        }
        t.feed("日本 Error here, error\r\nlast".as_bytes());
        t.scroll_to(5);
        assert_eq!(t.find("error"), [Match { line: 25, from: 5, to: 9 }, Match { line: 25, from: 17, to: 21 }]);
        assert_eq!(t.scroll_offset(), 5, "searching does not scroll");
        assert_eq!(t.find("LINE").len(), 25, "every line once");
        assert_eq!(t.find("line 7"), [Match { line: 7, from: 0, to: 5 }]);
        assert_eq!(t.find("last").len(), 1);
        assert!(t.find("").is_empty() && t.find("nothing").is_empty());
        for line in 0..=26 {
            t.show_line(line);
            let row = (0..4).find(|r| t.line_of_row(*r) == line).expect("on screen");
            assert!(t.row_text(row).starts_with(match line {
                25 => "日本".to_string(),
                26 => "last".to_string(),
                l => format!("line {l}"),
            }.as_str()));
        }
        // On the alternate screen only what is visible is searched.
        t.feed(b"\x1b[?1049h\x1b[2J\x1b[Hline in vim");
        assert_eq!(t.find("line").len(), 1);
    }

    #[test]
    fn random_output_and_resizes_never_panic() {
        // The release build stops on a panic, so no server output may cause one.
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let pieces: [&str; 26] = [
            "\x1b[", "\x1b]0;", "\x07", "\x1b[?1049h", "\x1b[?1049l", "\x1b[r", "\x1b[2;1r", "\x1b[65535;65535H", "\x1b[65535X", "\x1b[65535P", "\x1b[65535@", "\x1b[65535L", "\x1b[65535M", "\x1b[65535S", "\x1b[65535T", "\x1b[3J", "\x1b[2J", "\x1bM", "\x1bc", "日", "é\u{301}",
            "\r\n", "\t", "\x08", "text", "\x1b[38;2;1;2;3m",
        ];
        for _ in 0..60 {
            let mut t = Term::new(5, 10, 20);
            for _ in 0..400 {
                match rnd(12) {
                    0 => t.resize(rnd(9) as u16, rnd(14) as u16),
                    1 => t.scroll_to(rnd(40) as usize),
                    2 => {
                        let b: Vec<u8> = (0..rnd(12)).map(|_| rnd(256) as u8).collect();
                        t.feed(&b);
                    }
                    3 => t.feed(format!("\x1b[{};{}{}", rnd(30), rnd(30), (b'@' + rnd(60) as u8) as char).as_bytes()),
                    4 => {
                        t.find("t");
                        t.contents();
                        t.row_text(rnd(6) as u16);
                        let start = rnd(t.size().1 as u64) as u16; // callers always start inside the row
                        let _ = t.screen().contents_between(rnd(9) as u16, start, rnd(9) as u16, rnd(14) as u16);
                    }
                    _ => t.feed(pieces[rnd(pieces.len() as u64) as usize].as_bytes()),
                }
            }
        }
    }

    #[test]
    fn mouse_modes() {
        let mut t = Term::new(5, 20, 0);
        t.feed(b"\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1h");
        assert_eq!(t.screen().mouse_protocol_mode(), vt100::MouseProtocolMode::PressRelease);
        assert_eq!(t.screen().mouse_protocol_encoding(), vt100::MouseProtocolEncoding::Sgr);
        assert!(t.screen().bracketed_paste());
        assert!(t.screen().application_cursor());
    }
}
