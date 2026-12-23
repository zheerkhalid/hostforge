//! Reads site lists that other file-transfer programs exported or keep: an XML
//! site list or an INI settings file. Only after the user picked the file.

use super::path::{join, resolve};
use crate::model::Protocol;
use zeroize::Zeroizing;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Site {
    pub name: String,
    pub group: String,
    pub address: String,
    pub port: u16,
    pub protocol: Protocol,
    pub username: String,
    pub anonymous: bool,
    /// Only when the file holds it openly.
    pub password: Option<Zeroizing<String>>,
    pub remote_dir: String,
    pub local_dir: String,
}

impl Site {
    pub fn is_host(&self, h: &crate::model::Host) -> bool {
        h.address.eq_ignore_ascii_case(&self.address) && h.port == self.port && h.protocol == self.protocol && (h.username == self.username || self.anonymous && h.files.anonymous)
    }
}

#[derive(Debug, Default)]
pub struct Sites {
    pub sites: Vec<Site>,
    /// Entries that HostForge cannot use, with the reason.
    pub skipped: Vec<(String, String)>,
}

/// More than any real site list; keeps a wrong file from filling the memory.
pub const MAX_FILE: u64 = 32 * 1024 * 1024;

pub fn read(path: &std::path::Path) -> Result<Sites, String> {
    let size = std::fs::metadata(path).map_err(|e| format!("Could not open the file: {e}"))?.len();
    if size > MAX_FILE {
        return Err("This file is too large to be a site list.".into());
    }
    let b = Zeroizing::new(std::fs::read(path).map_err(|e| format!("Could not read the file: {e}"))?);
    parse(&b)
}

pub fn parse(b: &[u8]) -> Result<Sites, String> {
    let text = Zeroizing::new(match b {
        [0xFF, 0xFE, r @ ..] => encoding_rs::UTF_16LE.decode_without_bom_handling(r).0.into_owned(),
        [0xEF, 0xBB, 0xBF, r @ ..] => String::from_utf8_lossy(r).into_owned(),
        _ => match std::str::from_utf8(b) {
            Ok(s) => s.to_string(),
            Err(_) => encoding_rs::WINDOWS_1252.decode_without_bom_handling(b).0.into_owned(),
        },
    });
    let out = if text.trim_start().starts_with('<') { xml(&text)? } else { ini(&text) };
    if out.sites.is_empty() && out.skipped.is_empty() {
        return Err("No saved sites were found in this file. HostForge reads exported XML site lists and INI settings files.".into());
    }
    Ok(out)
}

fn usable(s: &Site) -> Result<(), String> {
    if s.address.trim().is_empty() {
        return Err("It has no address.".into());
    }
    if !crate::known_hosts::valid_host(&s.address) {
        return Err("The address is not valid.".into());
    }
    Ok(())
}

impl Sites {
    fn push(&mut self, mut s: Site) {
        s.address = s.address.trim().trim_start_matches('[').trim_end_matches(']').to_string();
        for t in [&mut s.name, &mut s.group, &mut s.username, &mut s.remote_dir, &mut s.local_dir] {
            t.retain(|c| !c.is_control());
        }
        if s.port == 0 {
            s.port = s.protocol.default_port();
        }
        if s.name.is_empty() {
            s.name = s.address.clone();
        }
        match usable(&s) {
            Ok(()) => self.sites.push(s),
            Err(e) => self.skipped.push((s.name, e)),
        }
    }
}

// ---- XML ----------------------------------------------------------------------

fn xml(text: &str) -> Result<Sites, String> {
    // No DTD: entity tricks are refused by the parser.
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("This XML file is damaged: {e}"))?;
    let mut out = Sites::default();
    let Some(root) = doc.descendants().find(|n| n.has_tag_name("Servers")) else { return Ok(out) };
    let mut stack: Vec<(roxmltree::Node, String)> = vec![(root, String::new())];
    while let Some((n, group)) = stack.pop() {
        for c in n.children().filter(|c| c.is_element()) {
            match c.tag_name().name() {
                "Folder" => {
                    let own = c.children().filter(|t| t.is_text()).map(|t| t.text().unwrap_or("")).collect::<String>();
                    let own = own.trim();
                    stack.push((c, if group.is_empty() { own.to_string() } else { format!("{group} / {own}") }));
                }
                "Server" => server(&c, &group, &mut out),
                _ => {}
            }
        }
    }
    Ok(out)
}

fn server(n: &roxmltree::Node, group: &str, out: &mut Sites) {
    let get = |k: &str| n.children().find(|c| c.has_tag_name(k)).and_then(|c| c.text()).unwrap_or("").trim().to_string();
    let own_text = n.children().filter(|t| t.is_text()).map(|t| t.text().unwrap_or("").trim()).collect::<String>();
    let name = Some(get("Name")).filter(|s| !s.is_empty()).unwrap_or(own_text);
    let protocol = match get("Protocol").as_str() {
        // "Encrypted if the server can": HostForge never falls back silently.
        "" | "0" | "4" => Protocol::FtpsExplicit,
        "1" => Protocol::Ssh,
        "3" => Protocol::FtpsImplicit,
        "6" => Protocol::Ftp,
        _ => {
            out.skipped.push((if name.is_empty() { get("Host") } else { name }, "HostForge does not have this kind of connection.".into()));
            return;
        }
    };
    let pass = n.children().find(|c| c.has_tag_name("Pass")).and_then(|c| {
        let t = c.text()?.trim();
        match c.attribute("encoding") {
            Some("base64") => base64(t).and_then(|b| String::from_utf8(b).ok()),
            None => Some(t.to_string()),
            // Encrypted by a master password of the other program.
            Some(_) => None,
        }
    });
    let anonymous = get("Logontype") == "0";
    out.push(Site {
        name,
        group: group.to_string(),
        address: get("Host"),
        port: get("Port").parse().unwrap_or(0),
        protocol,
        username: if anonymous { String::new() } else { get("User") },
        anonymous: anonymous && protocol.files_only(),
        password: pass.filter(|p| !p.is_empty() && !anonymous).map(Zeroizing::new),
        remote_dir: safe_path(&get("RemoteDir")),
        local_dir: get("LocalDir"),
    });
}

/// `1 0 4 home 3 web` is `/home/web`: a type, a prefix, then lengths and names.
fn safe_path(s: &str) -> String {
    if s.starts_with('/') {
        return resolve("/", s);
    }
    let mut it = s.splitn(3, ' ');
    let (Some(kind), Some("0"), Some(mut rest)) = (it.next(), it.next(), it.next()) else { return String::new() };
    if kind != "1" {
        return String::new();
    }
    let mut out = "/".to_string();
    while let Some((n, r)) = rest.split_once(' ') {
        let Ok(n) = n.parse::<usize>() else { return String::new() };
        // The length counts characters.
        let part: String = r.chars().take(n).collect();
        if part.chars().count() != n || part.contains('/') || part == ".." {
            return String::new();
        }
        out = join(&out, &part);
        rest = r[part.len()..].trim_start_matches(' ');
    }
    out
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let b: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').collect();
    let mut out = Vec::with_capacity(b.len() * 3 / 4);
    for c in b.chunks(4) {
        if c.len() == 1 {
            return None;
        }
        let mut n = 0;
        for i in 0..4 {
            n = n << 6 | c.get(i).map_or(Some(0), |x| val(*x))?;
        }
        out.extend_from_slice(&n.to_be_bytes()[1..c.len()]);
    }
    Some(out)
}

// ---- INI ------------------------------------------------------------------------

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(v) = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).trim_start_matches('\u{feff}').to_string()
}

fn ini(text: &str) -> Sites {
    let mut out = Sites::default();
    let mut cur: Option<(String, std::collections::HashMap<String, String>)> = None;
    let mut done = |c: Option<(String, std::collections::HashMap<String, String>)>| {
        let Some((path, v)) = c else { return };
        let get = |k: &str| v.get(k).map(|s| unescape(s)).unwrap_or_default();
        let (group, name) = match path.rsplit_once('/') {
            Some((g, n)) => (g.replace('/', " / "), n.to_string()),
            None => (String::new(), path.clone()),
        };
        if get("IsWorkspace") == "1" || (get("HostName").is_empty() && name == "Default Settings") {
            return;
        }
        let protocol = match (get("FSProtocol").as_str(), get("Ftps").as_str()) {
            ("" | "0" | "1" | "2", _) => Protocol::Ssh,
            ("5", "1") => Protocol::FtpsImplicit,
            ("5", "2" | "3") => Protocol::FtpsExplicit,
            ("5", _) => Protocol::Ftp,
            _ => {
                out.skipped.push((name, "HostForge does not have this kind of connection.".into()));
                return;
            }
        };
        let username = get("UserName");
        let anonymous = protocol.files_only() && username.eq_ignore_ascii_case("anonymous");
        out.push(Site {
            name,
            group,
            address: get("HostName"),
            port: get("PortNumber").parse().unwrap_or(0),
            protocol,
            username: if anonymous { String::new() } else { username },
            anonymous,
            password: None,
            remote_dir: Some(get("RemoteDirectory")).filter(|d| d.starts_with('/')).map(|d| resolve("/", &d)).unwrap_or_default(),
            local_dir: get("LocalDirectory"),
        });
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(sec) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            done(cur.take());
            cur = sec.strip_prefix("Sessions\\").map(|s| (unescape(s), Default::default()));
        } else if let (Some((_, v)), Some((k, x))) = (&mut cur, line.split_once('=')) {
            v.insert(k.trim().to_string(), x.trim().to_string());
        }
    }
    done(cur.take());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_list() {
        let x = r#"<?xml version="1.0" encoding="UTF-8"?>
<Any3 version="3.60"><Servers>
 <Folder expanded="1">Work
  <Server><Host>ftp.example.com</Host><Port>21</Port><Protocol>0</Protocol><Type>0</Type><User>web</User><Pass encoding="base64">cMOkc3M6d29yZA==</Pass><Logontype>1</Logontype><Name>Shop</Name><LocalDir>D:\shop</LocalDir><RemoteDir>1 0 3 var 6 www ku</RemoteDir></Server>
  <Folder>Old<Server><Host>192.0.2.5</Host><Port>2222</Port><Protocol>1</Protocol><User>root</User><Logontype>2</Logontype><Name>سێرڤەر</Name></Server></Folder>
 </Folder>
 <Server><Host>mirror.example.org</Host><Port>990</Port><Protocol>3</Protocol><Logontype>0</Logontype><User>anonymous</User><Pass encoding="crypt" pubkey="x">abc</Pass></Server>
 <Server><Host>bucket.example.org</Host><Protocol>7</Protocol><Name>Cloud</Name></Server>
 <Server><Host>bad host/..</Host><Protocol>6</Protocol><Name>Bad</Name></Server>
</Servers></Any3>"#;
        let s = parse(x.as_bytes()).unwrap();
        let by = |n: &str| s.sites.iter().find(|s| s.name == n).unwrap().clone();
        let shop = by("Shop");
        assert_eq!((shop.group.as_str(), shop.protocol, shop.port, shop.username.as_str()), ("Work", Protocol::FtpsExplicit, 21, "web"));
        assert_eq!(shop.password.unwrap().as_str(), "päss:word");
        assert_eq!((shop.remote_dir.as_str(), shop.local_dir.as_str()), ("/var/www ku", r"D:\shop"));
        let old = by("سێرڤەر");
        assert_eq!((old.group.as_str(), old.protocol, old.port, old.password), ("Work / Old", Protocol::Ssh, 2222, None));
        let m = by("mirror.example.org");
        assert!(m.anonymous && m.password.is_none() && m.username.is_empty() && m.protocol == Protocol::FtpsImplicit);
        assert_eq!(s.skipped.len(), 2);
        // Entity bombs are refused.
        assert!(parse(br#"<!DOCTYPE a [<!ENTITY b "x">]><a><Servers>&b;</Servers></a>"#).is_err());
    }

    #[test]
    fn ini_list() {
        let x = "[Configuration]\r\nx=1\r\n[Sessions\\Default%20Settings]\r\nPortNumber=22\r\n[Sessions\\Work/My%20site]\r\nHostName=files.example.com\r\nUserName=ali\r\nFSProtocol=5\r\nFtps=3\r\nPortNumber=21\r\nPassword=A35C755E6D\r\nRemoteDirectory=/www/%D8%B3\r\n[Sessions\\srv]\r\nHostName=192.0.2.9\r\nPortNumber=2200\r\n[Sessions\\dav]\r\nHostName=d.example.com\r\nFSProtocol=6\r\n";
        let s = parse(x.as_bytes()).unwrap();
        assert_eq!(s.sites.len(), 2);
        let a = &s.sites[0];
        assert_eq!((a.name.as_str(), a.group.as_str(), a.protocol, a.remote_dir.as_str()), ("My site", "Work", Protocol::FtpsExplicit, "/www/س"));
        assert!(a.password.is_none(), "stored passwords are not decoded");
        assert_eq!((s.sites[1].protocol, s.sites[1].port), (Protocol::Ssh, 2200));
        assert_eq!(s.skipped.len(), 1);
        assert!(parse(b"hello").is_err());
    }

    #[test]
    fn coded_paths() {
        assert_eq!(safe_path("1 0 4 home 7 my docs"), "/home/my docs");
        assert_eq!(safe_path("1 0 2 .. 3 etc"), "");
        assert_eq!(safe_path("8 0 1 x"), "");
        assert_eq!(safe_path("1 0 99 x"), "");
        assert_eq!(base64("aGk=").unwrap(), b"hi");
        assert!(base64("a*").is_none());
    }
}
