//! Hosts, groups, port-forwarding rules and settings. Nothing in here is
//! secret: passwords, private keys, history and snippets live in the vault.

use serde::{Deserialize, Serialize};

pub fn new_id() -> String {
    let b: [u8; 8] = crate::crypto::random_bytes();
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AuthMethod {
    #[default]
    Password,
    Key,
    Agent,
}

impl AuthMethod {
    pub fn label(self) -> &'static str {
        match self {
            AuthMethod::Password => "Password",
            AuthMethod::Key => "Private key",
            AuthMethod::Agent => "SSH agent (Pageant / Windows OpenSSH)",
        }
    }
}

/// How HostForge talks to a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Protocol {
    /// Terminal, SFTP files and port forwarding.
    #[default]
    Ssh,
    /// Files only, encrypted after `AUTH TLS`.
    FtpsExplicit,
    /// Files only, encrypted from the first byte.
    FtpsImplicit,
    /// Files only, nothing encrypted.
    Ftp,
}

impl Protocol {
    pub const ALL: [Protocol; 4] = [Protocol::Ssh, Protocol::FtpsExplicit, Protocol::FtpsImplicit, Protocol::Ftp];
    pub fn label(self) -> &'static str {
        match self {
            Protocol::Ssh => "SSH and SFTP",
            Protocol::FtpsExplicit => "FTPS (FTP over TLS)",
            Protocol::FtpsImplicit => "FTPS, implicit (older)",
            Protocol::Ftp => "FTP, not encrypted",
        }
    }
    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Ssh => 22,
            Protocol::FtpsImplicit => 990,
            _ => 21,
        }
    }
    pub fn scheme(self) -> &'static str {
        match self {
            Protocol::Ssh => "sftp",
            Protocol::FtpsExplicit => "ftpes",
            Protocol::FtpsImplicit => "ftps",
            Protocol::Ftp => "ftp",
        }
    }
    /// No terminal, no port forwarding, no jump hosts.
    pub fn files_only(self) -> bool {
        self != Protocol::Ssh
    }
}

/// What the Files view keeps for a host. No secrets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteFiles {
    /// Where to start; empty: the folder used last.
    pub local_dir: String,
    pub remote_dir: String,
    pub last_local: String,
    pub last_remote: String,
    /// Remote folders kept by the user.
    pub bookmarks: Vec<String>,
    pub local_bookmarks: Vec<String>,
    /// Encoding of names on servers without UTF-8 (see `files::encoding`).
    pub encoding: String,
    /// The server opens the data connections (rarely needed).
    pub active: bool,
    pub anonymous: bool,
    /// Transfers at the same time; 0 = the general setting.
    pub transfers: u32,
}

/// Colour labels for hosts and tabs.
pub const LABELS: [(&str, [u8; 3]); 8] = [
    ("Red", [0xef, 0x44, 0x44]),
    ("Orange", [0xf5, 0x9e, 0x0b]),
    ("Yellow", [0xea, 0xc5, 0x08]),
    ("Green", [0x22, 0xc5, 0x5e]),
    ("Teal", [0x14, 0xb8, 0xa6]),
    ("Blue", [0x3b, 0x82, 0xf6]),
    ("Purple", [0xa8, 0x55, 0xf7]),
    ("Pink", [0xec, 0x48, 0x99]),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Host {
    pub id: String,
    pub name: String,
    pub group: String,
    pub tags: Vec<String>,
    /// Index into [`LABELS`].
    pub color: Option<u8>,
    pub address: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    /// Key in the keychain, for [`AuthMethod::Key`].
    pub key_id: Option<String>,
    /// Another saved host to connect through (ProxyJump).
    pub jump: Option<String>,
    /// Seconds between keep-alive messages; 0 turns them off.
    pub keepalive: u32,
    /// Record the commands typed in this host's tabs.
    pub history: bool,
    /// Typed into the shell after it opens.
    pub startup_command: String,
    pub notes: String,
    pub last_used: i64,
    pub protocol: Protocol,
    pub files: SiteFiles,
}

impl Default for Host {
    fn default() -> Self {
        Host {
            id: new_id(),
            name: String::new(),
            group: String::new(),
            tags: Vec::new(),
            color: None,
            address: String::new(),
            port: 22,
            username: String::new(),
            auth: AuthMethod::Password,
            key_id: None,
            jump: None,
            keepalive: 30,
            history: true,
            startup_command: String::new(),
            notes: String::new(),
            last_used: 0,
            protocol: Protocol::Ssh,
            files: SiteFiles::default(),
        }
    }
}

impl Host {
    pub fn display_name(&self) -> String {
        if self.name.trim().is_empty() {
            self.address.clone()
        } else {
            self.name.clone()
        }
    }
    pub fn target(&self) -> String {
        let user = if self.username.is_empty() { String::new() } else { format!("{}@", self.username) };
        if self.port == self.protocol.default_port() {
            format!("{user}{}", self.address)
        } else {
            format!("{user}{}:{}", self.address, self.port)
        }
    }
    pub fn matches(&self, q: &str) -> bool {
        if q.is_empty() {
            return true;
        }
        let q = q.to_lowercase();
        q.split_whitespace().all(|w| {
            self.name.to_lowercase().contains(w)
                || self.address.to_lowercase().contains(w)
                || self.username.to_lowercase().contains(w)
                || self.group.to_lowercase().contains(w)
                || self.tags.iter().any(|t| t.to_lowercase().contains(w))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ForwardKind {
    /// A port on this PC reaches a host:port seen from the server (`ssh -L`).
    #[default]
    Local,
    /// A port on the server reaches a host:port seen from this PC (`ssh -R`).
    Remote,
    /// A SOCKS5 proxy on this PC; each connection says where it goes (`ssh -D`).
    Dynamic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Forward {
    pub id: String,
    pub name: String,
    pub host_id: String,
    pub kind: ForwardKind,
    pub bind_addr: String,
    pub bind_port: u16,
    pub dest_host: String,
    pub dest_port: u16,
    /// Start this rule together with the host's first terminal tab.
    pub with_terminal: bool,
}

impl Default for Forward {
    fn default() -> Self {
        Forward {
            id: new_id(),
            name: String::new(),
            host_id: String::new(),
            kind: ForwardKind::Local,
            bind_addr: "127.0.0.1".into(),
            bind_port: 8080,
            dest_host: "127.0.0.1".into(),
            dest_port: 80,
            with_terminal: false,
        }
    }
}

impl Forward {
    pub fn describe(&self) -> String {
        match self.kind {
            ForwardKind::Dynamic => format!("SOCKS5 proxy {}:{} → anywhere (via server)", self.bind_addr, self.bind_port),
            ForwardKind::Local => format!("{}:{} → {}:{} (via server)", self.bind_addr, self.bind_port, self.dest_host, self.dest_port),
            ForwardKind::Remote => format!("server {}:{} → {}:{} (this PC)", self.bind_addr, self.bind_port, self.dest_host, self.dest_port),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub hosts: Vec<Host>,
    pub forwards: Vec<Forward>,
    /// Groups in display order (so empty groups survive).
    pub groups: Vec<String>,
}

impl Store {
    pub fn load(path: &std::path::Path) -> Store {
        Store::load_checked(path).value
    }
    /// Loads the hosts. A file that cannot be parsed is renamed to
    /// `hosts.json.damaged` (and the message says so) instead of being
    /// overwritten by an empty list at the next save.
    pub fn load_checked(path: &std::path::Path) -> Loaded<Store> {
        load_or_set_aside(path, "hosts")
    }
    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::paths::write_atomic(path, &json).map_err(|e| format!("Could not save the hosts: {e}"))
    }
    pub fn host(&self, id: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.id == id)
    }
    pub fn host_mut(&mut self, id: &str) -> Option<&mut Host> {
        self.hosts.iter_mut().find(|h| h.id == id)
    }
    /// All group names: the ordered list plus any used by a host.
    pub fn all_groups(&self) -> Vec<String> {
        let mut g = self.groups.clone();
        for h in &self.hosts {
            if !h.group.is_empty() && !g.contains(&h.group) {
                g.push(h.group.clone());
            }
        }
        g
    }
    pub fn all_tags(&self) -> Vec<String> {
        let mut t: Vec<String> = self.hosts.iter().flat_map(|h| h.tags.iter().cloned()).collect();
        t.sort_by_key(|s| s.to_lowercase());
        t.dedup();
        t
    }
    /// Removes a host and everything that refers to it.
    pub fn remove_host(&mut self, id: &str) {
        self.hosts.retain(|h| h.id != id);
        self.forwards.retain(|f| f.host_id != id);
        for h in &mut self.hosts {
            if h.jump.as_deref() == Some(id) {
                h.jump = None;
            }
        }
    }
    /// The jump chain for a host, outermost first. Errors on loops or missing hosts.
    pub fn jump_chain(&self, id: &str) -> Result<Vec<Host>, String> {
        let mut chain = Vec::new();
        let mut cur = self.host(id).ok_or("The host no longer exists.")?.jump.clone();
        while let Some(j) = cur {
            if j == id || chain.iter().any(|h: &Host| h.id == j) {
                return Err("The jump hosts form a loop. Check the Jump host setting.".into());
            }
            if chain.len() >= 4 {
                return Err("More than four jump hosts in a row are not supported.".into());
            }
            let h = self.host(&j).ok_or("The jump host was deleted. Edit the host and choose another one.")?;
            cur = h.jump.clone();
            chain.push(h.clone());
        }
        chain.reverse();
        Ok(chain)
    }
}

/// What was read from a file.
pub struct Loaded<T> {
    pub value: T,
    /// Something went wrong; shown to the user.
    pub message: Option<String>,
    /// The file is still there but could not be read (locked, no permission):
    /// saving now would replace it with less than it holds.
    pub keep_file: bool,
}

/// Reads a JSON file. A missing file gives the default. A damaged one is
/// renamed to `<name>.damaged` so the next save cannot destroy it.
fn load_or_set_aside<T: Default + serde::de::DeserializeOwned>(path: &std::path::Path, what: &str) -> Loaded<T> {
    let fail = |message: String, keep_file: bool| Loaded { value: T::default(), message: Some(message), keep_file };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded { value: T::default(), message: None, keep_file: false },
        Err(e) => return fail(format!("The {what} file {} could not be opened ({e}). HostForge will not write to it, so nothing in it is lost. Close HostForge, fix the problem and start it again.", path.display()), true),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Loaded { value, message: None, keep_file: false },
        Err(_) => match crate::paths::set_aside(path) {
            Ok(aside) => fail(format!("The {what} file could not be read. It was kept as {} and HostForge started without it.", aside.display()), false),
            Err(_) => fail(format!("The {what} file {} could not be read. HostForge will not write to it.", path.display()), true),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// Terminal colour scheme name, see `term::schemes`.
    pub scheme: String,
    /// "auto" follows the app theme.
    pub font: String,
    pub font_size: f32,
    pub copy_on_select: bool,
    /// Right click pastes (like PuTTY) instead of opening a menu.
    pub right_click_paste: bool,
    pub scrollback: usize,
    pub confirm_close: bool,
    pub cursor_blink: bool,
    /// Lock the vault after this many idle minutes (master password only; 0 = never).
    pub auto_lock_minutes: u32,
    /// Hide addresses and user names in the host list (for screen sharing).
    pub privacy: bool,
    pub side_panel: bool,
    pub welcomed: bool,
    /// Transfers at the same time per site, and altogether.
    pub transfers_per_site: u32,
    pub transfers_total: u32,
    /// KB per second; 0 = no limit.
    pub limit_up: u32,
    pub limit_down: u32,
    /// Program for editing remote files; empty: what Windows opens them with.
    pub editor: String,
    pub files_hidden: bool,
    pub transfer_notice: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::Dark,
            scheme: "auto".into(),
            font: "Cascadia Mono".into(),
            font_size: 14.0,
            copy_on_select: false,
            right_click_paste: false,
            scrollback: 10_000,
            confirm_close: true,
            cursor_blink: true,
            auto_lock_minutes: 0,
            privacy: false,
            side_panel: true,
            welcomed: false,
            transfers_per_site: 3,
            transfers_total: 6,
            limit_up: 0,
            limit_down: 0,
            editor: String::new(),
            files_hidden: false,
            transfer_notice: true,
        }
    }
}

impl Settings {
    pub fn load(path: &std::path::Path) -> Settings {
        Settings::load_checked(path).value
    }
    pub fn load_checked(path: &std::path::Path) -> Loaded<Settings> {
        let mut l = load_or_set_aside::<Settings>(path, "settings");
        l.value.sanitize();
        l
    }
    /// Keeps hand-edited values in the ranges the Settings page allows.
    pub fn sanitize(&mut self) {
        self.scrollback = self.scrollback.clamp(500, crate::term::MAX_SCROLLBACK);
        self.transfers_per_site = self.transfers_per_site.clamp(1, 10);
        self.transfers_total = self.transfers_total.clamp(1, 20);
        if !self.font_size.is_finite() {
            self.font_size = 14.0;
        }
        self.font_size = self.font_size.clamp(8.0, 32.0);
        self.auto_lock_minutes = self.auto_lock_minutes.min(600);
    }
    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::paths::write_atomic(path, &json).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_chain_detects_loops() {
        let mut s = Store::default();
        let a = Host { id: "a".into(), jump: Some("b".into()), ..Default::default() };
        let b = Host { id: "b".into(), jump: Some("c".into()), ..Default::default() };
        let c = Host { id: "c".into(), ..Default::default() };
        s.hosts = vec![a, b, c];
        let chain = s.jump_chain("a").unwrap();
        assert_eq!(chain.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["c", "b"]);
        s.host_mut("c").unwrap().jump = Some("a".into());
        assert!(s.jump_chain("a").is_err());
    }

    #[test]
    fn search_matches_tags_and_words() {
        let h = Host { name: "Web 1".into(), address: "10.0.0.5".into(), tags: vec!["prod".into()], ..Default::default() };
        assert!(h.matches("web prod"));
        assert!(!h.matches("web staging"));
    }

    #[test]
    fn damaged_files_are_kept_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("hostforge-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("hosts.json");
        std::fs::write(&p, b"{ \"hosts\": [ broken").unwrap();
        let l = Store::load_checked(&p);
        assert!(l.value.hosts.is_empty() && !l.keep_file);
        assert!(l.message.is_some());
        assert!(!p.exists());
        assert_eq!(std::fs::read(dir.join("hosts.json.damaged")).unwrap(), b"{ \"hosts\": [ broken");
        // Missing file: no message.
        assert!(Store::load_checked(&p).message.is_none());
        // A second damaged file does not replace the first one kept.
        std::fs::write(&p, b"second").unwrap();
        Store::load_checked(&p);
        assert_eq!(std::fs::read(dir.join("hosts.json.damaged")).unwrap(), b"{ \"hosts\": [ broken");
        assert_eq!(std::fs::read(dir.join("hosts.json.damaged-2")).unwrap(), b"second");
        // Out-of-range settings are pulled back.
        let sp = dir.join("settings.json");
        std::fs::write(&sp, br#"{"scrollback": 999999999, "font_size": 900.0}"#).unwrap();
        let s = Settings::load(&sp);
        assert_eq!(s.scrollback, crate::term::MAX_SCROLLBACK);
        assert_eq!(s.font_size, 32.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_cannot_be_opened_is_not_overwritten() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("hostforge-model-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("hosts.json");
        std::fs::write(&p, br#"{"hosts":[{"name":"kept"}]}"#).unwrap();
        // Another program holds the file (an antivirus scan, a sync tool).
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
        let l = Store::load_checked(&p);
        assert!(l.keep_file, "the caller must not save over it");
        assert!(l.message.is_some());
        drop(held);
        assert_eq!(Store::load(&p).hosts[0].name, "kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_host_clears_references() {
        let mut s = Store::default();
        s.hosts.push(Host { id: "j".into(), ..Default::default() });
        s.hosts.push(Host { id: "x".into(), jump: Some("j".into()), ..Default::default() });
        s.forwards.push(Forward { host_id: "j".into(), ..Default::default() });
        s.remove_host("j");
        assert!(s.forwards.is_empty());
        assert_eq!(s.host("x").unwrap().jump, None);
    }
}
