//! Works out which command the user just ran in a terminal tab, for the
//! per-host command history.
//!
//! Keys typed into a tab are collected into a line. When Enter is pressed:
//! - nothing is recorded inside full-screen programs (vim, htop, less…);
//! - nothing is recorded when the input was not echoed (a password prompt such
//!   as `sudo`, `su`, `ssh-keygen`), or when the line on screen asks for a
//!   password or passphrase;
//! - if the line was edited with arrows, Tab completion or history keys, the
//!   command is read back from the screen (the text after the prompt).

use crate::term::Term;
use std::time::{Duration, Instant};

#[derive(Default, Debug)]
pub struct LineTracker {
    buf: String,
    /// The line was changed in ways the buffer cannot follow (arrows, Tab, Ctrl+R…).
    edited: bool,
    /// Where the cursor was when the line's first character was typed.
    anchor: Option<(u16, u16)>,
    waiting: Vec<Unechoed>,
}

/// A line whose Enter was pressed before the server had echoed all of it (a
/// slow connection, a fast typist). It is recorded only if it still appears
/// on screen, exactly where it was typed: hidden input never does.
#[derive(Debug)]
struct Unechoed {
    typed: String,
    row: u16,
    col: u16,
    until: Instant,
}

const ECHO_WAIT: Duration = Duration::from_secs(5);

fn looks_secret(row: &str) -> bool {
    let l = row.to_lowercase();
    // Text after a shell prompt is a command (`git config user.password`), not a prompt.
    let shell = prompt_end(&l);
    for kw in ["password", "passphrase", "passcode", "pin", "verification code", "token", "otp"] {
        let mut from = 0;
        while let Some(pos) = l[from..].find(kw) {
            let i = from + pos;
            let j = i + kw.len();
            from = j;
            let word_start = l[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
            let word_end = l[j..].chars().next().is_none_or(|c| !c.is_alphanumeric());
            if !word_start || !word_end || shell.is_some_and(|s| s <= i) {
                continue;
            }
            // A prompt: "Password:", "Enter passphrase for key 'x': ", "PIN> ".
            let rest = &l[j..];
            if rest.contains(':') || rest.trim_end().ends_with('>') || rest.trim().is_empty() {
                return true;
            }
        }
    }
    false
}

fn prompt_end(row: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    for marker in ["$ ", "# ", "> ", "% ", "❯ ", "➜ "] {
        if let Some(i) = row.find(marker) {
            let end = i + marker.len();
            if best.is_none_or(|b| end < b) {
                best = Some(end);
            }
        }
    }
    best
}

/// The command part of a shell line: the text after the last prompt marker.
pub fn after_prompt(row: &str) -> Option<String> {
    let cmd = row[prompt_end(row)?..].trim();
    (!cmd.is_empty()).then(|| cmd.to_string())
}

impl LineTracker {
    /// Call before input is added: remembers where a new line starts.
    pub fn begin(&mut self, term: &Term) {
        if self.buf.is_empty() && !self.edited {
            self.anchor = Some(term.screen().cursor_position());
        }
    }
    /// Commands whose echo has arrived since Enter was pressed.
    pub fn arrived(&mut self, term: &Term) -> Vec<String> {
        let now = Instant::now();
        let mut done = Vec::new();
        self.waiting.retain(|w| {
            if echoed_at(term, w) {
                done.push(w.typed.clone());
                return false;
            }
            now < w.until
        });
        done
    }
    pub fn is_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }
    pub fn text(&mut self, s: &str) {
        self.buf.push_str(s);
    }
    pub fn backspace(&mut self) {
        self.buf.pop();
    }
    /// Arrows, Tab, Home/End, Ctrl+A/E/R/W… : the buffer no longer matches the line.
    pub fn edited(&mut self) {
        self.edited = true;
    }
    /// Ctrl+C / Ctrl+U: the line was thrown away.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.edited = false;
    }
    pub fn paste(&mut self, s: &str) {
        if s.contains(['\n', '\r']) {
            // Multi-line pastes are not history entries.
            self.clear();
            self.edited = true;
        } else {
            self.buf.push_str(s);
        }
    }

    /// Called on Enter, before the key reaches the server. Returns the command to record.
    pub fn enter(&mut self, term: &Term) -> Option<String> {
        let buf = std::mem::take(&mut self.buf);
        let edited = std::mem::replace(&mut self.edited, false);
        let screen = term.screen();
        if screen.alternate_screen() || term.scroll_offset() > 0 {
            return None;
        }
        let (row, col) = screen.cursor_position();
        // The logical line up to the cursor, including rows it wrapped from.
        let mut start = row;
        while start > 0 && screen.row_wrapped(start - 1) {
            start -= 1;
        }
        let before = screen.contents_between(start, 0, row, col);
        let line = term.row_text(row);
        if looks_secret(&line) || (start != row && looks_secret(&term.row_text(start))) {
            return None;
        }
        let typed = buf.trim();
        if !edited {
            if typed.is_empty() {
                return None;
            }
            // Echoed input sits right before the cursor. Anything else was not
            // echoed (a hidden prompt: password, `read -s`) and is never kept,
            // even if the same text happens to appear elsewhere on the line.
            if !before.trim_end().ends_with(typed) {
                if let Some((row, col)) = self.anchor.filter(|_| typed.chars().count() > 1) {
                    let lead = (buf.chars().count() - buf.trim_start().chars().count()) as u16;
                    self.waiting.push(Unechoed { typed: typed.to_string(), row, col: col.saturating_add(lead), until: Instant::now() + ECHO_WAIT });
                }
                return None;
            }
            return Some(typed.to_string());
        }
        after_prompt(&before)
    }
}

/// Whether the line now stands at the column it was typed at. The row may
/// have moved up since, because Enter and the output scroll the screen.
fn echoed_at(term: &Term, w: &Unechoed) -> bool {
    let (rows, cols) = term.size();
    if term.screen().alternate_screen() || term.scroll_offset() > 0 || w.col >= cols {
        return false;
    }
    let extra = ((w.col as usize + w.typed.chars().count() * 2) / cols as usize) as u16;
    (0..=w.row.min(rows - 1)).any(|r| {
        let text = term.screen().contents_between(r, w.col, r.saturating_add(extra).min(rows - 1), cols);
        text.strip_prefix(w.typed.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with(['\n', ' ']))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term_with(s: &str) -> Term {
        let mut t = Term::new(10, 80, 100);
        t.feed(s.as_bytes());
        t
    }

    #[test]
    fn typed_command() {
        let t = term_with("user@box:~$ ls -la");
        let mut l = LineTracker::default();
        l.text("ls -l");
        l.text("ax");
        l.backspace();
        l.backspace();
        l.text("a");
        assert_eq!(l.enter(&t).as_deref(), Some("ls -la"));
        assert_eq!(l.enter(&t), None, "buffer resets");
    }

    #[test]
    fn hidden_password_not_recorded() {
        let t = term_with("[sudo] password for user: ");
        let mut l = LineTracker::default();
        l.text("hunter2");
        assert_eq!(l.enter(&t), None);
        // Even if the server echoed something, a password prompt line is skipped.
        let t = term_with("Enter passphrase for key '/home/u/.ssh/id': ****");
        l.text("****");
        assert_eq!(l.enter(&t), None);
        let t = term_with("Verification code: 123456");
        l.text("123456");
        assert_eq!(l.enter(&t), None);
    }

    #[test]
    fn enter_before_the_echo_arrives() {
        // A slow connection: only "gi" has come back when Enter is pressed.
        let mut t = Term::new(3, 80, 100);
        t.feed(b"one\r\ntwo\r\nme@h:~$ ");
        let mut l = LineTracker::default();
        l.begin(&t);
        l.text("gi");
        t.feed(b"gi");
        l.begin(&t);
        l.text("t status");
        assert_eq!(l.enter(&t), None);
        assert!(l.arrived(&t).is_empty());
        t.feed(b"t status\r\nclean\r\nme@h:~$ ");
        assert_eq!(l.arrived(&t), ["git status"]);
        assert!(!l.is_waiting() && l.arrived(&t).is_empty(), "once");
        // Hidden input typed the same way never shows up, so it is never kept.
        t.feed(b"\r\nVault key: ");
        l.begin(&t);
        l.text("hunter2");
        assert_eq!(l.enter(&t), None);
        t.feed(b"\r\nwrong key hunter2\r\nme@h:~$ ");
        assert!(l.arrived(&t).is_empty());
        // Nor at a password prompt, even if the server did echo it.
        t.feed(b"\r\nPassword: ");
        l.begin(&t);
        l.text("hunter2");
        assert_eq!(l.enter(&t), None);
        assert!(l.waiting.iter().all(|w| w.row != t.screen().cursor_position().0 || w.col != 10));
        t.feed(b"hunter2\r\n");
        assert!(l.arrived(&t).is_empty());
    }

    #[test]
    fn hidden_input_that_matches_prompt_text_not_recorded() {
        // `read -s` style prompt without a password keyword; the secret happens
        // to be a word of the prompt, but it was not echoed.
        let t = term_with("Enter the vault key for staging: ");
        let mut l = LineTracker::default();
        l.text("staging");
        assert_eq!(l.enter(&t), None);
        // Bracketed / plain paste of a secret at a hidden prompt.
        let t = term_with("Secret for deploy (hidden): ");
        l.paste("deploy");
        assert_eq!(l.enter(&t), None);
    }

    #[test]
    fn wrapped_long_command_recorded() {
        let mut t = Term::new(5, 20, 0);
        t.feed(b"me@h:~$ echo 0123456789abcdefghij");
        let mut l = LineTracker::default();
        l.text("echo 0123456789abcdefghij");
        assert_eq!(l.enter(&t).as_deref(), Some("echo 0123456789abcdefghij"));
    }

    #[test]
    fn commands_mentioning_passwords_are_kept() {
        let t = term_with("me@h:~$ git config --global credential.helper store # password");
        let mut l = LineTracker::default();
        l.text("git config --global credential.helper store # password");
        assert!(l.enter(&t).is_some());
        let t = term_with("me@h:~$ ping db1");
        l.text("ping db1");
        assert_eq!(l.enter(&t).as_deref(), Some("ping db1"));
    }

    #[test]
    fn edited_line_read_from_screen() {
        let t = term_with("root@srv:/var/log# tail -f syslog");
        let mut l = LineTracker::default();
        l.text("tail -f sys");
        l.edited(); // Tab completion
        assert_eq!(l.enter(&t).as_deref(), Some("tail -f syslog"));
    }

    #[test]
    fn full_screen_apps_ignored() {
        let t = term_with("\x1b[?1049h~\r\n~\r\n:wq");
        let mut l = LineTracker::default();
        l.text(":wq");
        assert_eq!(l.enter(&t), None);
    }

    #[test]
    fn prompt_detection() {
        assert_eq!(after_prompt("me@h:~$ git status").as_deref(), Some("git status"));
        assert_eq!(after_prompt("PS C:\\> dir").as_deref(), Some("dir"));
        assert_eq!(after_prompt("no prompt here"), None);
        assert_eq!(after_prompt("me@h:~$ "), None);
    }

    #[test]
    fn multiline_paste_not_recorded() {
        let t = term_with("$ b");
        let mut l = LineTracker::default();
        l.paste("a\nb");
        assert_eq!(l.enter(&t).as_deref(), Some("b"), "falls back to the screen line");
    }
}
