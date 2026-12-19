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
    fn mouse_modes() {
        let mut t = Term::new(5, 20, 0);
        t.feed(b"\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1h");
        assert_eq!(t.screen().mouse_protocol_mode(), vt100::MouseProtocolMode::PressRelease);
        assert_eq!(t.screen().mouse_protocol_encoding(), vt100::MouseProtocolEncoding::Sgr);
        assert!(t.screen().bracketed_paste());
        assert!(t.screen().application_cursor());
    }
}
