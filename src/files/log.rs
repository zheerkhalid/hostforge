//! What was said to and by a server, for the log panel. Passwords are never
//! written here.

use std::collections::VecDeque;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// HostForge's own notes.
    Note,
    Sent,
    Received,
    Error,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub time: i64,
    pub dir: Dir,
    pub text: String,
}

const KEEP: usize = 3000;

#[derive(Default)]
pub struct ConnLog {
    lines: Mutex<(VecDeque<Line>, u64)>,
}

impl ConnLog {
    pub fn add(&self, dir: Dir, text: impl Into<String>) {
        let text: String = text.into().chars().map(|c| if c.is_control() { ' ' } else { c }).take(2000).collect();
        let mut l = self.lines.lock().unwrap();
        l.0.push_back(Line { time: crate::model::now(), dir, text });
        l.1 += 1;
        if l.0.len() > KEEP {
            l.0.pop_front();
        }
    }
    pub fn note(&self, text: impl Into<String>) {
        self.add(Dir::Note, text);
    }
    /// Logs a command without its secret argument.
    pub fn sent(&self, command: &str) {
        self.add(Dir::Sent, mask(command));
    }
    pub fn len(&self) -> usize {
        self.lines.lock().unwrap().0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Lines `from..to`, for a view that draws only what is visible.
    pub fn slice(&self, from: usize, to: usize) -> Vec<Line> {
        let l = self.lines.lock().unwrap();
        l.0.iter().skip(from).take(to.saturating_sub(from)).cloned().collect()
    }
    pub fn clear(&self) {
        self.lines.lock().unwrap().0.clear();
    }
    pub fn text(&self) -> String {
        let l = self.lines.lock().unwrap();
        l.0.iter().map(line_text).collect::<Vec<_>>().join("\r\n")
    }
}

pub fn line_text(l: &Line) -> String {
    let t = l.time + super::time::local_offset(l.time);
    let (_, _, _, h, m, s) = super::time::civil(t);
    let mark = match l.dir {
        Dir::Note => "·",
        Dir::Sent => "→",
        Dir::Received => "←",
        Dir::Error => "!",
    };
    format!("{h:02}:{m:02}:{s:02} {mark} {}", l.text)
}

/// `PASS secret` → `PASS ********`.
pub fn mask(command: &str) -> String {
    let verb = command.split(' ').next().unwrap_or("");
    if verb.eq_ignore_ascii_case("PASS") || verb.eq_ignore_ascii_case("ACCT") {
        format!("{verb} ********")
    } else {
        command.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_masked_and_the_log_is_bounded() {
        let l = ConnLog::default();
        l.sent("PASS hunter2 with spaces");
        l.sent("pass x");
        l.sent("USER me");
        assert!(!l.text().contains("hunter2"));
        assert!(l.text().contains("USER me"));
        for i in 0..KEEP + 5 {
            l.note(format!("{i}\r\nx"));
        }
        assert_eq!(l.len(), KEEP);
        assert!(!l.slice(0, 1)[0].text.contains('\n'));
    }
}
