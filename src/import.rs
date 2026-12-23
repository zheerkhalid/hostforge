//! Import hosts from an OpenSSH `config` file or from PuTTY's saved sessions.
//!
//! Both are read **only when the user clicks Import**. The parsers take plain
//! strings and maps so that tests never touch `~/.ssh` or the registry.

use crate::model::{AuthMethod, Host};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    pub host: Host,
    /// A private key file the host uses (imported into the keychain if readable).
    pub identity_file: Option<PathBuf>,
    /// Jump hosts in the order they are passed, each an alias or
    /// `user@host:port`; resolved after import.
    pub jump: Vec<String>,
    /// The alias in the source (ssh config `Host` name or PuTTY session name).
    pub alias: String,
}

fn glob_match(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some('*'), _) => go(&p[1..], t) || (!t.is_empty() && go(p, &t[1..])),
            (Some('?'), Some(_)) => go(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => go(&p[1..], &t[1..]),
            _ => false,
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t)
}

fn patterns_match(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for p in patterns {
        if let Some(neg) = p.strip_prefix('!') {
            if glob_match(neg, alias) {
                return false;
            }
        } else if glob_match(p, alias) {
            matched = true;
        }
    }
    matched
}

fn expand_home(p: &str, home: Option<&std::path::Path>) -> PathBuf {
    let p = p.trim_matches('"');
    if let (Some(rest), Some(h)) = (p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")), home) {
        return h.join(rest);
    }
    if let (Some(rest), Some(h)) = (p.strip_prefix("%d/"), home) {
        return h.join(rest);
    }
    PathBuf::from(p)
}

/// Parses an OpenSSH client configuration. `home` expands `~` in IdentityFile.
pub fn parse_ssh_config(text: &str, home: Option<&std::path::Path>) -> Vec<Imported> {
    // Blocks: (patterns, [(keyword lowercase, value)]). Lines before any Host apply to all.
    let mut blocks: Vec<(Vec<String>, Vec<(String, String)>)> = vec![(vec!["*".into()], vec![])];
    let mut skipping = false;
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.find(|c: char| c.is_whitespace() || c == '=') {
            Some(i) => (&line[..i], line[i..].trim_start_matches(|c: char| c.is_whitespace() || c == '=').trim()),
            None => (line, ""),
        };
        let key = key.to_lowercase();
        match key.as_str() {
            "host" => {
                skipping = false;
                blocks.push((value.split_whitespace().map(|s| s.trim_matches('"').to_string()).collect(), vec![]));
            }
            // "Match" conditions cannot be evaluated here: skip their settings.
            "match" => skipping = true,
            _ if !skipping => {
                if let Some(b) = blocks.last_mut() {
                    b.1.push((key, value.trim_matches('"').to_string()));
                }
            }
            _ => {}
        }
    }
    let mut aliases: Vec<String> = Vec::new();
    for (pats, _) in &blocks[1..] {
        for p in pats {
            if !p.contains(['*', '?', '!']) && !aliases.contains(p) {
                aliases.push(p.clone());
            }
        }
    }
    let mut out = Vec::new();
    for alias in aliases {
        // ssh uses the first value it finds for each keyword.
        let mut cfg: HashMap<String, String> = HashMap::new();
        for (pats, settings) in &blocks {
            if patterns_match(pats, &alias) {
                for (k, v) in settings {
                    cfg.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        let mut host = Host { name: alias.clone(), address: cfg.get("hostname").cloned().unwrap_or_else(|| alias.clone()), ..Default::default() };
        host.address = host.address.replace("%h", &alias);
        host.username = cfg.get("user").cloned().unwrap_or_default();
        host.port = cfg.get("port").and_then(|p| p.parse().ok()).unwrap_or(22);
        if let Some(k) = cfg.get("serveraliveinterval").and_then(|v| v.parse().ok()) {
            host.keepalive = k;
        }
        let identity_file = cfg.get("identityfile").map(|p| expand_home(p, home));
        if identity_file.is_some() {
            host.auth = AuthMethod::Key;
        } else if cfg.contains_key("identityagent") || cfg.get("forwardagent").is_some_and(|v| v == "yes") {
            host.auth = AuthMethod::Agent;
        }
        let jump = cfg.get("proxyjump").filter(|v| !v.eq_ignore_ascii_case("none")).map(|v| v.split(',').map(|j| j.trim().trim_start_matches("ssh://").to_string()).filter(|j| !j.is_empty()).collect()).unwrap_or_default();
        host.group = "Imported".into();
        out.push(Imported { host, identity_file, jump, alias });
    }
    out
}

/// A value from PuTTY's registry key.
#[derive(Clone, Debug, PartialEq)]
pub enum RegValue {
    Str(String),
    Dword(u32),
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Turns PuTTY saved sessions (name → values) into hosts. Only SSH sessions are taken.
pub fn parse_putty(sessions: &[(String, HashMap<String, RegValue>)]) -> Vec<Imported> {
    let s = |m: &HashMap<String, RegValue>, k: &str| match m.get(k) {
        Some(RegValue::Str(v)) => v.trim().to_string(),
        _ => String::new(),
    };
    let d = |m: &HashMap<String, RegValue>, k: &str| match m.get(k) {
        Some(RegValue::Dword(v)) => Some(*v),
        _ => None,
    };
    let mut out = Vec::new();
    for (raw_name, m) in sessions {
        let name = url_decode(raw_name);
        let proto = s(m, "Protocol");
        let mut address = s(m, "HostName");
        if address.is_empty() || (!proto.is_empty() && proto != "ssh") {
            continue;
        }
        let mut user = s(m, "UserName");
        if let Some((u, h)) = address.clone().rsplit_once('@') {
            if user.is_empty() {
                user = u.to_string();
            }
            address = h.to_string();
        }
        let mut host = Host { name: if name == "Default Settings" { address.clone() } else { name.clone() }, address, username: user, ..Default::default() };
        host.port = d(m, "PortNumber").filter(|p| *p > 0 && *p < 65536).map(|p| p as u16).unwrap_or(22);
        if let Some(ping) = d(m, "PingIntervalSecs").filter(|p| *p > 0) {
            host.keepalive = ping;
        }
        let key = s(m, "PublicKeyFile");
        let identity_file = if key.is_empty() { None } else { Some(PathBuf::from(key)) };
        if identity_file.is_some() {
            host.auth = AuthMethod::Key;
        }
        host.group = "PuTTY".into();
        out.push(Imported { host, identity_file, jump: Vec::new(), alias: name });
    }
    out
}

/// Reads PuTTY's saved sessions from the registry. Called only from the Import button.
#[cfg(windows)]
pub fn read_putty_registry() -> Result<Vec<(String, HashMap<String, RegValue>)>, String> {
    use winreg::enums::{RegType, HKEY_CURRENT_USER};
    use winreg::RegKey;
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let sessions = root.open_subkey("Software\\SimonTatham\\PuTTY\\Sessions").map_err(|_| "No PuTTY saved sessions were found for this Windows user.".to_string())?;
    let mut out = Vec::new();
    for name in sessions.enum_keys().flatten() {
        let Ok(k) = sessions.open_subkey(&name) else { continue };
        let mut map = HashMap::new();
        for (vname, value) in k.enum_values().flatten() {
            let v = match value.vtype {
                RegType::REG_DWORD => {
                    let b = &value.bytes;
                    if b.len() >= 4 {
                        RegValue::Dword(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    } else {
                        continue;
                    }
                }
                RegType::REG_SZ | RegType::REG_EXPAND_SZ => {
                    let w: Vec<u16> = value.bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    RegValue::Str(String::from_utf16_lossy(&w).trim_end_matches('\0').to_string())
                }
                _ => continue,
            };
            map.insert(vname, v);
        }
        out.push((name, map));
    }
    Ok(out)
}

#[cfg(not(windows))]
pub fn read_putty_registry() -> Result<Vec<(String, HashMap<String, RegValue>)>, String> {
    Err("PuTTY sessions are only on Windows".into())
}

/// Whether a key file named by an imported config may be opened: only paths on
/// this PC. A network path (`\\\\server\\share\\key`, `//server/key`) or a
/// device path would make Windows contact that server (and offer it the
/// user's sign-in hash) just by reading the file.
pub fn is_local_key_path(p: &std::path::Path) -> bool {
    let s = p.to_string_lossy();
    !(s.starts_with("\\\\") || s.starts_with("//") || s.starts_with("\\/") || s.starts_with("/\\"))
}

/// Parses `user@host:port` (a ProxyJump that is not an alias).
pub fn parse_destination(s: &str) -> (String, String, u16) {
    let (user, rest) = match s.rsplit_once('@') {
        Some((u, r)) => (u.to_string(), r),
        None => (String::new(), s),
    };
    let (host, port) = if let Some(r) = rest.strip_prefix('[') {
        match r.split_once("]:") {
            Some((h, p)) => (h.to_string(), p.parse().unwrap_or(22)),
            None => (r.trim_end_matches(']').to_string(), 22),
        }
    } else {
        match rest.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() && !h.contains(':') => (h.to_string(), p.parse().unwrap_or(22)),
            _ => (rest.to_string(), 22),
        }
    };
    (user, host, port)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
# global
ServerAliveInterval 45

Host web prod-web
    HostName 203.0.113.10
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_ed25519

Host db
    HostName=10.1.2.3
    User = postgres
    ProxyJump web

Host *.internal !secret.internal
    User ops

Host app.internal
    ProxyJump admin@bastion.example.test:2200

Match host foo
    User shouldnotapply

Host *
    User fallback
    Port 22
"#;

    #[test]
    fn ssh_config() {
        let home = std::path::Path::new("C:/Users/test");
        let hosts = parse_ssh_config(CONFIG, Some(home));
        let names: Vec<_> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(names, ["web", "prod-web", "db", "app.internal"]);
        let web = &hosts[0];
        assert_eq!(web.host.address, "203.0.113.10");
        assert_eq!(web.host.username, "deploy");
        assert_eq!(web.host.port, 2222);
        assert_eq!(web.host.keepalive, 45);
        assert_eq!(web.host.auth, AuthMethod::Key);
        assert_eq!(web.identity_file.as_deref(), Some(home.join(".ssh/id_ed25519").as_path()));
        let db = &hosts[2];
        assert_eq!(db.host.username, "postgres");
        assert_eq!(db.jump, ["web"]);
        assert_eq!(db.host.port, 22);
        let app = &hosts[3];
        assert_eq!(app.host.username, "ops");
        assert_eq!(app.host.address, "app.internal");
        assert_eq!(app.jump, ["admin@bastion.example.test:2200"]);
    }

    #[test]
    fn every_hop_of_a_proxyjump_list_is_kept_in_order() {
        // With a byte-order mark, as Notepad saves it.
        let l = parse_ssh_config("\u{feff}Host inner\n ProxyJump outer.test, me@middle.test:2200\n", None);
        assert_eq!(l.len(), 1, "the first line is read");
        assert_eq!(l[0].jump, ["outer.test", "me@middle.test:2200"]);
    }

    #[test]
    fn network_key_paths_are_not_opened() {
        use std::path::Path;
        assert!(is_local_key_path(Path::new("C:\\Users\\me\\.ssh\\id_ed25519")));
        assert!(is_local_key_path(Path::new("keys/id_rsa")));
        for p in ["\\\\attacker.example\\share\\key", "//attacker.example/share/key", "\\\\?\\UNC\\host\\k", "\\\\.\\pipe\\x"] {
            assert!(!is_local_key_path(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn destinations() {
        assert_eq!(parse_destination("admin@bastion:2200"), ("admin".into(), "bastion".into(), 2200));
        assert_eq!(parse_destination("bastion"), ("".into(), "bastion".into(), 22));
        assert_eq!(parse_destination("u@[::1]:2022"), ("u".into(), "::1".into(), 2022));
    }

    #[test]
    fn putty_sessions() {
        let mut a = HashMap::new();
        a.insert("HostName".into(), RegValue::Str("root@198.51.100.7".into()));
        a.insert("PortNumber".into(), RegValue::Dword(2200));
        a.insert("Protocol".into(), RegValue::Str("ssh".into()));
        a.insert("PublicKeyFile".into(), RegValue::Str("C:\\keys\\a.ppk".into()));
        let mut telnet = HashMap::new();
        telnet.insert("HostName".into(), RegValue::Str("old.example.test".into()));
        telnet.insert("Protocol".into(), RegValue::Str("telnet".into()));
        let mut empty = HashMap::new();
        empty.insert("HostName".into(), RegValue::Str("".into()));
        let list = parse_putty(&[("My%20Server".into(), a), ("Old".into(), telnet), ("Default%20Settings".into(), empty)]);
        assert_eq!(list.len(), 1);
        let h = &list[0];
        assert_eq!(h.host.name, "My Server");
        assert_eq!(h.host.address, "198.51.100.7");
        assert_eq!(h.host.username, "root");
        assert_eq!(h.host.port, 2200);
        assert_eq!(h.host.auth, AuthMethod::Key);
    }

    #[test]
    fn url_decoding() {
        assert_eq!(url_decode("a%20b%2Fc"), "a b/c");
        assert_eq!(url_decode("100%"), "100%");
        assert_eq!(url_decode("%4"), "%4");
    }
}
