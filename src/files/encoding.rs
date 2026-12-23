//! File names on the wire. Modern servers send UTF-8. Older ones send bytes of
//! some Windows or ISO code page; the user can choose which.

use encoding_rs::Encoding;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// (saved value, label). The empty value is "automatic".
pub const CHOICES: [(&str, &str); 13] = [
    ("", "Automatic (UTF-8)"),
    ("windows-1252", "Western European"),
    ("windows-1256", "Arabic"),
    ("windows-1254", "Turkish"),
    ("windows-1250", "Central European"),
    ("windows-1251", "Cyrillic"),
    ("windows-1253", "Greek"),
    ("windows-1255", "Hebrew"),
    ("koi8-r", "Cyrillic (KOI8-R)"),
    ("shift_jis", "Japanese (Shift JIS)"),
    ("gb18030", "Chinese, simplified"),
    ("big5", "Chinese, traditional"),
    ("euc-kr", "Korean"),
];

/// Turns wire bytes into names and back. A name that was not UTF-8 is
/// remembered with its exact bytes, so the same file can be opened again.
/// Clones share that memory.
#[derive(Clone)]
pub struct Names {
    fallback: &'static Encoding,
    /// The user picked the encoding; it is used for new names too.
    chosen: bool,
    raw: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// Set when the server says it speaks UTF-8.
    pub utf8: Arc<std::sync::atomic::AtomicBool>,
}

impl Names {
    pub fn new(choice: &str) -> Names {
        let picked = Encoding::for_label(choice.trim().as_bytes()).filter(|e| !choice.trim().is_empty() && *e != encoding_rs::UTF_8);
        Names { fallback: picked.unwrap_or(encoding_rs::WINDOWS_1252), chosen: picked.is_some(), raw: Default::default(), utf8: Default::default() }
    }

    pub fn decode(&self, b: &[u8]) -> String {
        if let Ok(s) = std::str::from_utf8(b) {
            return s.to_string();
        }
        let (s, _, _) = self.fallback.decode(b);
        let s = s.into_owned();
        let mut raw = self.raw.lock().unwrap();
        for (part, bytes) in s.split('/').zip(b.split(|c| *c == b'/')) {
            if !part.is_ascii() && raw.len() < 200_000 {
                raw.insert(part.to_string(), bytes.to_vec());
            }
        }
        s
    }

    /// Bytes for a path. Each part is looked up on its own.
    pub fn encode(&self, path: &str) -> Vec<u8> {
        if path.is_ascii() {
            return path.as_bytes().to_vec();
        }
        let raw = self.raw.lock().unwrap();
        let utf8 = !self.chosen || self.utf8.load(std::sync::atomic::Ordering::Relaxed);
        let mut out = Vec::with_capacity(path.len());
        for (i, part) in path.split('/').enumerate() {
            if i > 0 {
                out.push(b'/');
            }
            match raw.get(part) {
                Some(b) => out.extend_from_slice(b),
                None if utf8 || part.is_ascii() => out.extend_from_slice(part.as_bytes()),
                None => {
                    let (b, _, failed) = self.fallback.encode(part);
                    // A name the code page cannot write goes out as UTF-8 rather than as question marks.
                    out.extend_from_slice(if failed { part.as_bytes() } else { &b });
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_first_then_the_fallback() {
        let n = Names::new("windows-1256");
        assert_eq!(n.decode("ڕۆژ.txt".as_bytes()), "ڕۆژ.txt");
        let bytes = encoding_rs::WINDOWS_1256.encode("سلام.txt").0.into_owned();
        assert_eq!(n.decode(&bytes), "سلام.txt");
        assert_eq!(n.encode("/a/سلام.txt"), [b"/a/".to_vec(), bytes.clone()].concat());
        // A new name uses the chosen code page unless the server speaks UTF-8.
        assert_eq!(n.encode("كتاب"), encoding_rs::WINDOWS_1256.encode("كتاب").0.into_owned());
        n.utf8.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(n.encode("كتاب"), "كتاب".as_bytes());
        assert_eq!(n.encode("/a/سلام.txt"), [b"/a/".to_vec(), bytes].concat(), "an existing file keeps its bytes");
        // Not in the code page: no question marks.
        assert_eq!(Names::new("windows-1252").encode("日本"), "日本".as_bytes());
    }

    #[test]
    fn automatic_keeps_the_exact_bytes() {
        let n = Names::new("");
        let s = n.decode(b"caf\xe9");
        assert_eq!(s, "café");
        assert_eq!(n.encode("/x/café"), b"/x/caf\xe9");
        assert_eq!(n.encode("ü"), "ü".as_bytes());
    }

    #[test]
    fn every_choice_exists() {
        for (v, _) in &CHOICES[1..] {
            assert!(Encoding::for_label(v.as_bytes()).is_some(), "{v}");
        }
    }
}
