//! HostForge's own list of trusted server keys (`known_hosts` in the data
//! folder, OpenSSH line format). It never reads or writes `~/.ssh/known_hosts`.
//!
//! A server is either trusted, unknown (first connection: the user is shown the
//! fingerprint and decides), or **changed** (a different key than the one
//! stored). A changed key is never accepted automatically.

use russh::keys::{HashAlg, PublicKey};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Trusted,
    Unknown,
    /// The stored keys for this host, as (algorithm, SHA256 fingerprint).
    Changed { stored: Vec<(String, String)> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub base64: String,
    pub comment: String,
}

impl Entry {
    pub fn key(&self) -> Option<PublicKey> {
        russh::keys::parse_public_key_base64(&self.base64).ok()
    }
    pub fn fingerprint(&self) -> String {
        self.key().map(|k| fingerprint(&k)).unwrap_or_else(|| "(unreadable key)".into())
    }
    pub fn pattern(&self) -> String {
        host_pattern(&self.host, self.port)
    }
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

pub fn algorithm(key: &PublicKey) -> String {
    key.algorithm().as_str().to_string()
}

/// A host name or IP address that can be stored unambiguously: no spaces,
/// commas, brackets, wildcards or other characters that mean something in a
/// `known_hosts` line (so a stored entry can never be read back as a different
/// host or port), and no control characters.
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && !host.starts_with(['@', '|', '#', '-'])
        && !host.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | '[' | ']' | '*' | '?' | '!' | '#' | '/' | '\\' | '"' | '\''))
}

fn host_pattern(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_lowercase()
    } else {
        format!("[{}]:{port}", host.to_lowercase())
    }
}

fn parse_pattern(p: &str) -> Option<(String, u16)> {
    if let Some(rest) = p.strip_prefix('[') {
        let (h, port) = rest.split_once("]:")?;
        Some((h.to_string(), port.parse().ok()?))
    } else {
        Some((p.to_string(), 22))
    }
}

#[derive(Clone, Debug, Default)]
pub struct KnownHosts {
    path: PathBuf,
    pub entries: Vec<Entry>,
    /// Lines HostForge does not use (`@revoked`, hashed names, damaged lines);
    /// written back as they were.
    other: Vec<String>,
    /// The file exists but could not be opened. No server can be checked then,
    /// so every connection is refused rather than shown as a "first" one.
    pub load_error: Option<String>,
}

impl KnownHosts {
    pub fn load(path: &Path) -> KnownHosts {
        let mut k = KnownHosts { path: path.to_path_buf(), ..Default::default() };
        match std::fs::read(path) {
            // Lossy: one odd byte in a comment must not hide every trusted key.
            Ok(b) => (k.entries, k.other) = parse_all(&String::from_utf8_lossy(&b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => k.load_error = Some(format!("The list of trusted server keys ({}) could not be opened: {e}. HostForge does not connect without it. Fix the problem and start HostForge again.", path.display())),
        }
        k
    }

    pub fn in_memory() -> KnownHosts {
        KnownHosts::default()
    }

    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> Status {
        let host = host.to_lowercase();
        if !valid_host(&host) {
            // Never matches a stored entry; `add` refuses it too.
            return Status::Unknown;
        }
        let mine: Vec<&Entry> = self.entries.iter().filter(|e| e.host == host && e.port == port).collect();
        if mine.is_empty() {
            return Status::Unknown;
        }
        let b64 = key.to_openssh().ok().and_then(|s| s.split_whitespace().nth(1).map(str::to_string)).unwrap_or_default();
        if mine.iter().any(|e| e.base64 == b64) {
            return Status::Trusted;
        }
        Status::Changed { stored: mine.iter().map(|e| (e.algorithm.clone(), e.fingerprint())).collect() }
    }

    /// Trusts a key. `replace` removes the host's other keys (used only after
    /// the user explicitly confirmed a changed key).
    pub fn add(&mut self, host: &str, port: u16, key: &PublicKey, replace: bool) -> Result<(), String> {
        let host = host.to_lowercase();
        if !valid_host(&host) {
            return Err(format!("{host:?} is not a valid host name to trust."));
        }
        if replace {
            self.entries.retain(|e| !(e.host == host && e.port == port));
        }
        let line = key.to_openssh().map_err(|e| e.to_string())?;
        let mut parts = line.split_whitespace();
        let algorithm = parts.next().unwrap_or_default().to_string();
        let base64 = parts.next().unwrap_or_default().to_string();
        if !self.entries.iter().any(|e| e.host == host && e.port == port && e.base64 == base64) {
            self.entries.push(Entry { host, port, algorithm, base64, comment: format!("added {}", date_today()) });
        }
        self.save()
    }

    pub fn remove(&mut self, index: usize) -> Result<(), String> {
        if index < self.entries.len() {
            self.entries.remove(index);
        }
        self.save()
    }

    pub fn save(&self) -> Result<(), String> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        if let Some(e) = &self.load_error {
            return Err(e.clone());
        }
        let mut text = String::from("# HostForge trusted server keys. One line per key: host algorithm key comment\n");
        for e in &self.entries {
            text.push_str(&format!("{} {} {} {}\n", e.pattern(), e.algorithm, e.base64, e.comment));
        }
        for l in &self.other {
            text.push_str(l);
            text.push('\n');
        }
        crate::paths::write_atomic(&self.path, text.as_bytes()).map_err(|e| format!("Could not save the trusted server keys: {e}"))
    }
}

pub fn parse(text: &str) -> Vec<Entry> {
    parse_all(text).0
}

/// The entries, and the lines that are not entries (without comments).
fn parse_all(text: &str) -> (Vec<Entry>, Vec<String>) {
    let mut out = Vec::new();
    let mut other = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('@') || line.starts_with('|') {
            other.push(line.to_string());
            continue;
        }
        let mut parts = line.splitn(4, char::is_whitespace);
        let (Some(hosts), Some(alg), Some(b64)) = (parts.next(), parts.next(), parts.next()) else {
            other.push(line.to_string());
            continue;
        };
        let comment = parts.next().unwrap_or("").trim().to_string();
        let before = out.len();
        for p in hosts.split(',') {
            if let Some((host, port)) = parse_pattern(p).filter(|(h, _)| valid_host(h)) {
                out.push(Entry { host: host.to_lowercase(), port, algorithm: alg.into(), base64: b64.into(), comment: comment.clone() });
            }
        }
        if out.len() == before {
            other.push(line.to_string());
        }
    }
    (out, other)
}

fn date_today() -> String {
    // Days since 1970 → civil date (Howard Hinnant's algorithm).
    let days = crate::model::now().div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::{Algorithm, PrivateKey};

    fn key() -> PublicKey {
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap().public_key().clone()
    }

    #[test]
    fn unknown_trusted_changed() {
        let mut kh = KnownHosts::in_memory();
        let k1 = key();
        let k2 = key();
        assert_eq!(kh.check("Example.test", 2222, &k1), Status::Unknown);
        kh.add("example.test", 2222, &k1, false).unwrap();
        assert_eq!(kh.check("example.test", 2222, &k1), Status::Trusted);
        // Same host, other port: separate entry.
        assert_eq!(kh.check("example.test", 22, &k1), Status::Unknown);
        match kh.check("example.test", 2222, &k2) {
            Status::Changed { stored } => assert_eq!(stored[0].1, fingerprint(&k1)),
            s => panic!("expected Changed, got {s:?}"),
        }
        kh.add("example.test", 2222, &k2, true).unwrap();
        assert_eq!(kh.check("example.test", 2222, &k2), Status::Trusted);
        assert_eq!(kh.check("example.test", 2222, &k1), Status::Changed { stored: vec![(algorithm(&k2), fingerprint(&k2))] });
    }

    #[test]
    fn aliases_and_ports_cannot_be_confused() {
        let mut kh = KnownHosts::in_memory();
        let k = key();
        // A name that would turn into two hosts, or into another port, when the file is read back.
        for bad in ["evil.test,bank.test", "[bank.test]:2222", "bank.test 2222", "*.test", "a\nb", "", "@cert-authority"] {
            assert!(kh.add(bad, 22, &k, false).is_err(), "{bad:?} accepted");
            assert_eq!(kh.check(bad, 22, &k), Status::Unknown);
        }
        assert!(kh.entries.is_empty());
        // IPv6 literals and ordinary names are fine; the port is part of the identity.
        kh.add("::1", 2222, &k, false).unwrap();
        kh.add("Bank.Test", 22, &k, false).unwrap();
        assert_eq!(kh.check("::1", 2222, &k), Status::Trusted);
        assert_eq!(kh.check("::1", 22, &k), Status::Unknown);
        assert_eq!(kh.check("bank.test", 22, &k), Status::Trusted);
        assert_eq!(kh.check("bank.test", 2222, &k), Status::Unknown);
        let again = parse(&kh.entries.iter().map(|e| format!("{} {} {}\n", e.pattern(), e.algorithm, e.base64)).collect::<String>());
        assert_eq!(again, kh.entries.iter().map(|e| Entry { comment: String::new(), ..e.clone() }).collect::<Vec<_>>());
        // A hand-edited line with a wildcard or marker never matches anything.
        assert!(parse("*.test ssh-ed25519 AAAA\n@revoked h ssh-ed25519 AAAA\n").is_empty());
    }

    #[test]
    fn odd_bytes_and_unused_lines_do_not_lose_trust() {
        let dir = std::env::temp_dir().join(format!("hostforge-kh-odd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("known_hosts");
        let k = key();
        let mut text = format!("@revoked bad.test ssh-ed25519 AAAA\nh.test {} caf", k.to_openssh().unwrap()).into_bytes();
        text.extend([0xe9, b'\n']); // "café" saved as ANSI
        std::fs::write(&p, text).unwrap();
        let mut kh = KnownHosts::load(&p);
        assert_eq!(kh.check("h.test", 22, &k), Status::Trusted);
        assert!(matches!(kh.check("h.test", 22, &key()), Status::Changed { .. }), "a changed key must not look like a first connection");
        kh.add("new.test", 22, &k, false).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("@revoked bad.test"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_list_that_cannot_be_opened_is_reported_and_kept() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("hostforge-kh-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("known_hosts");
        KnownHosts::load(&p).add("h.test", 22, &key(), false).unwrap();
        let before = std::fs::read(&p).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
        let mut kh = KnownHosts::load(&p);
        assert!(kh.load_error.is_some());
        drop(held);
        assert!(kh.add("other.test", 22, &key(), false).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_round_trip() {
        let dir = std::env::temp_dir().join(format!("hostforge-kh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("known_hosts");
        let mut kh = KnownHosts::load(&p);
        let k = key();
        kh.add("127.0.0.1", 40022, &k, false).unwrap();
        kh.add("h.test", 22, &k, false).unwrap();
        let again = KnownHosts::load(&p);
        assert_eq!(again.entries.len(), 2);
        assert_eq!(again.entries[0].pattern(), "[127.0.0.1]:40022");
        assert_eq!(again.check("127.0.0.1", 40022, &k), Status::Trusted);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
