//! A small throwaway SSH server on 127.0.0.1, used by the test suite and by
//! `HostForge.exe --selftest`. It never touches real servers, keys or files:
//! it has its own random host key, accepts one test user, runs a tiny fake
//! shell, serves SFTP from a temporary folder, and supports direct-tcpip and
//! tcpip-forward so port forwarding can be tested end to end.

use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use russh_sftp::protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status, StatusCode, Version};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const USER: &str = "tester";
pub const PASSWORD: &str = "test-password-123";
/// The one-time code asked for with [`Config::code_after_key`].
pub const CODE: &str = "424242";
/// Names the hostile listing adds (see [`Config::hostile_names`]).
pub const HOSTILE_NAMES: [&str; 6] = ["..\\escaped.txt", "..", "C:\\escaped.txt", "a. ", "CON", "sub/../../escaped.txt"];
pub const PROMPT: &str = "tester@hostforge-test:~$ ";

#[derive(Clone)]
pub struct Config {
    pub host_key: PrivateKey,
    pub authorized: Vec<PublicKey>,
    /// Folder served over SFTP as `/`.
    pub root: PathBuf,
    /// Ask keyboard-interactive instead of accepting plain password auth.
    pub keyboard_interactive_only: bool,
    /// Folder listings also show file names a hostile server could send
    /// (`..\\x`, `C:\\x`, `a. `, `CON`…), for the SFTP download tests.
    pub hostile_names: bool,
    /// Flow-control window offered to the client (bytes); None = the library's default.
    pub window_size: Option<u32>,
    /// Answer "no" when a client asks for a shell (a files-only account).
    pub refuse_shell: bool,
    /// An accepted key is only the first step: a one-time code is asked next.
    pub code_after_key: bool,
    /// Permissions set and links made on the served folder. Links are not real
    /// ones: making those needs special rights on Windows.
    pub shared: Arc<FsShared>,
}

#[derive(Default)]
pub struct FsShared {
    pub modes: Mutex<HashMap<PathBuf, u32>>,
    /// `/path` → target.
    pub links: Mutex<HashMap<String, String>>,
}

impl Config {
    pub fn new(root: PathBuf) -> Config {
        Config { host_key: PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("key"), authorized: vec![], root, keyboard_interactive_only: false, hostile_names: false, window_size: None, refuse_shell: false, code_after_key: false, shared: Default::default() }
    }
}

pub struct TestServer {
    pub port: u16,
    pub host_key: PublicKey,
    pub root: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts the server on 127.0.0.1 with a random free port.
pub async fn start(cfg: Config) -> std::io::Result<TestServer> {
    std::fs::create_dir_all(&cfg.root)?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let host_key = cfg.host_key.public_key().clone();
    let root = cfg.root.clone();
    let mut sconfig = server::Config {
        keys: vec![cfg.host_key.clone()],
        auth_rejection_time: std::time::Duration::from_millis(50),
        auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
        inactivity_timeout: Some(std::time::Duration::from_secs(120)),
        ..Default::default()
    };
    if let Some(w) = cfg.window_size {
        sconfig.window_size = w;
    }
    let sconfig = Arc::new(sconfig);
    let mut srv = Srv { cfg: Arc::new(cfg) };
    let task = tokio::spawn(async move {
        let running = srv.run_on_socket(sconfig, &listener);
        let _ = running.await;
    });
    Ok(TestServer { port, host_key, root, task })
}

#[derive(Clone)]
struct Srv {
    cfg: Arc<Config>,
}

impl server::Server for Srv {
    type Handler = Conn;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Conn {
        Conn { cfg: self.cfg.clone(), channels: Arc::new(Mutex::new(HashMap::new())), shells: HashMap::new(), key_ok: false, listeners: HashMap::new() }
    }
}

#[derive(Default)]
struct Shell {
    cols: u32,
    rows: u32,
    line: String,
    fullscreen: bool,
    secret: bool,
}

struct Conn {
    cfg: Arc<Config>,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
    shells: HashMap<ChannelId, Shell>,
    /// The key was accepted and a one-time code is still missing.
    key_ok: bool,
    /// Remote forwards this connection asked for, by port.
    listeners: HashMap<u32, tokio::task::JoinHandle<()>>,
}

fn out(session: &mut Session, ch: ChannelId, s: &str) {
    let _ = session.data(ch, s.as_bytes().to_vec());
}

impl server::Handler for Conn {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if !self.cfg.keyboard_interactive_only && user == USER && password == PASSWORD {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_keyboard_interactive<'a>(&'a mut self, user: &str, _submethods: &str, response: Option<server::Response<'a>>) -> Result<Auth, Self::Error> {
        if self.key_ok {
            return Ok(match response {
                None => Auth::Partial { name: "".into(), instructions: "".into(), prompts: vec![("Verification code: ".into(), false)].into() },
                Some(mut r) => {
                    if r.next().is_some_and(|b| b == CODE.as_bytes()) {
                        Auth::Accept
                    } else {
                        Auth::reject()
                    }
                }
            });
        }
        if !self.cfg.keyboard_interactive_only {
            return Ok(Auth::reject());
        }
        match response {
            None => Ok(Auth::Partial { name: "".into(), instructions: "".into(), prompts: vec![("Password: ".into(), false)].into() }),
            Some(mut r) => {
                let ok = r.next().map(|b| b == PASSWORD.as_bytes()).unwrap_or(false);
                Ok(if ok && user == USER { Auth::Accept } else { Auth::reject() })
            }
        }
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        let ok = user == USER && self.cfg.authorized.iter().any(|k| k.key_data() == key.public_key.key_data());
        if ok && self.cfg.code_after_key {
            self.key_ok = true;
            return Ok(Auth::Reject { proceed_with_methods: Some(MethodSet::from(&[MethodKind::KeyboardInteractive][..])), partial_success: true });
        }
        Ok(if ok { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: server::ChannelOpenHandle, _session: &mut Session) -> Result<(), Self::Error> {
        self.channels.lock().unwrap().insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(&mut self, ch: ChannelId, _term: &str, cols: u32, rows: u32, _pw: u32, _ph: u32, _modes: &[(russh::Pty, u32)], session: &mut Session) -> Result<(), Self::Error> {
        self.shells.insert(ch, Shell { cols, rows, ..Default::default() });
        let _ = session.channel_success(ch);
        Ok(())
    }

    async fn window_change_request(&mut self, ch: ChannelId, cols: u32, rows: u32, _pw: u32, _ph: u32, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(s) = self.shells.get_mut(&ch) {
            s.cols = cols;
            s.rows = rows;
        }
        Ok(())
    }

    async fn shell_request(&mut self, ch: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        if self.cfg.refuse_shell {
            let _ = session.channel_failure(ch);
            return Ok(());
        }
        self.shells.entry(ch).or_default();
        // The shell is answered in `data`. The library also queues everything on
        // the channel; unread, that queue fills up and the server stops.
        if let Some(mut channel) = self.channels.lock().unwrap().remove(&ch) {
            tokio::spawn(async move { while channel.wait().await.is_some() {} });
        }
        let _ = session.channel_success(ch);
        out(session, ch, &format!("Welcome to the HostForge test server.\r\n{PROMPT}"));
        Ok(())
    }

    async fn exec_request(&mut self, ch: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let _ = session.channel_success(ch);
        let cmd = String::from_utf8_lossy(data).to_string();
        let reply = match cmd.strip_prefix("echo ") {
            Some(rest) => format!("{rest}\n"),
            None => format!("{cmd}: command not found\n"),
        };
        out(session, ch, &reply);
        let _ = session.exit_status_request(ch, 0);
        let _ = session.eof(ch);
        let _ = session.close(ch);
        Ok(())
    }

    async fn data(&mut self, ch: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let Some(mut sh) = self.shells.remove(&ch) else { return Ok(()) };
        let text = String::from_utf8_lossy(data).to_string();
        let mut close = false;
        for c in text.chars() {
            if sh.fullscreen {
                if c == 'q' {
                    sh.fullscreen = false;
                    out(session, ch, &format!("\x1b[?1049l{PROMPT}"));
                }
                continue;
            }
            match c {
                '\r' | '\n' => {
                    out(session, ch, "\r\n");
                    let line = std::mem::take(&mut sh.line);
                    if sh.secret {
                        sh.secret = false;
                        out(session, ch, &format!("ok\r\n{PROMPT}"));
                        continue;
                    }
                    let cmd = line.trim();
                    let reply = match cmd {
                        "" => String::new(),
                        "exit" => {
                            close = true;
                            "logout\r\n".into()
                        }
                        "whoami" => format!("{USER}\r\n"),
                        "size" => format!("{}x{}\r\n", sh.cols, sh.rows),
                        "colors" => "\x1b[31mred\x1b[0m \x1b[1;32mgreen\x1b[0m \x1b[38;5;208morange\x1b[0m \x1b[38;2;10;200;30mrgb\x1b[0m\r\n".into(),
                        "fullscreen" => {
                            sh.fullscreen = true;
                            out(session, ch, "\x1b[?1049h\x1b[2J\x1b[H\x1b[7m FULLSCREEN APP \x1b[0m\x1b[3;1Hpress q to quit");
                            continue;
                        }
                        c if c.starts_with("sudo ") => {
                            sh.secret = true;
                            out(session, ch, &format!("[sudo] password for {USER}: "));
                            continue;
                        }
                        c if c.starts_with("echo ") => format!("{}\r\n", &c[5..]),
                        c => format!("{c}: command not found\r\n"),
                    };
                    if close {
                        out(session, ch, &reply);
                        break;
                    }
                    out(session, ch, &format!("{reply}{PROMPT}"));
                }
                '\x7f' | '\x08' => {
                    if sh.line.pop().is_some() && !sh.secret {
                        out(session, ch, "\x08 \x08");
                    }
                }
                '\x03' => {
                    sh.line.clear();
                    sh.secret = false;
                    out(session, ch, &format!("^C\r\n{PROMPT}"));
                }
                c if !c.is_control() => {
                    sh.line.push(c);
                    if !sh.secret {
                        out(session, ch, &c.to_string());
                    }
                }
                _ => {}
            }
        }
        if close {
            let _ = session.exit_status_request(ch, 0);
            let _ = session.eof(ch);
            let _ = session.close(ch);
        } else {
            self.shells.insert(ch, sh);
        }
        Ok(())
    }

    async fn subsystem_request(&mut self, ch: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let channel = self.channels.lock().unwrap().remove(&ch);
        match (name, channel) {
            ("sftp", Some(channel)) => {
                let _ = session.channel_success(ch);
                let sftp = SftpFs { root: self.cfg.root.clone(), handles: HashMap::new(), next: 0, hostile: self.cfg.hostile_names, shared: self.cfg.shared.clone() };
                tokio::spawn(russh_sftp::server::run(channel.into_stream(), sftp));
            }
            _ => {
                let _ = session.channel_failure(ch);
            }
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _oa: &str,
        _op: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Ok(mut tcp) = tokio::net::TcpStream::connect((host, port as u16)).await else {
            drop(reply);
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            let mut s = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut s).await;
        });
        Ok(())
    }

    async fn tcpip_forward(&mut self, address: &str, port: &mut u32, session: &mut Session) -> Result<bool, Self::Error> {
        let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", *port as u16)).await else { return Ok(false) };
        let bound = listener.local_addr().map(|a| a.port() as u32).unwrap_or(*port);
        *port = bound;
        let handle = session.handle();
        let address = address.to_string();
        let task = tokio::spawn(async move {
            while let Ok((mut tcp, peer)) = listener.accept().await {
                let handle = handle.clone();
                let address = address.clone();
                tokio::spawn(async move {
                    if let Ok(ch) = handle.channel_open_forwarded_tcpip(address, bound, peer.ip().to_string(), peer.port() as u32).await {
                        let mut s = ch.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut s).await;
                    }
                });
            }
        });
        self.listeners.insert(bound, task);
        Ok(true)
    }

    async fn cancel_tcpip_forward(&mut self, _address: &str, port: u32, _session: &mut Session) -> Result<bool, Self::Error> {
        Ok(self.listeners.remove(&port).map(|t| t.abort()).is_some())
    }
}

/// A TCP relay on 127.0.0.1 in front of a server, whose connections a test can cut.
pub struct Proxy {
    pub port: u16,
    open: Arc<std::sync::atomic::AtomicUsize>,
    cut: tokio::sync::watch::Sender<bool>,
}

impl Proxy {
    /// Connections open right now.
    pub fn open(&self) -> usize {
        self.open.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// Drops every connection, like a network that goes away.
    pub fn cut(&self) {
        let _ = self.cut.send(true);
    }
    /// The network is back.
    pub fn mend(&self) {
        let _ = self.cut.send(false);
    }
}

pub async fn cuttable_proxy(to: u16) -> std::io::Result<Proxy> {
    use std::sync::atomic::Ordering::SeqCst;
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = l.local_addr()?.port();
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (cut, rx) = tokio::sync::watch::channel(false);
    let count = open.clone();
    tokio::spawn(async move {
        while let Ok((mut a, _)) = l.accept().await {
            let (count, mut rx) = (count.clone(), rx.clone());
            tokio::spawn(async move {
                let Ok(mut b) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await else { return };
                count.fetch_add(1, SeqCst);
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
                    _ = rx.wait_for(|c| *c) => {}
                }
                count.fetch_sub(1, SeqCst);
            });
        }
    });
    Ok(Proxy { port, open, cut })
}

// ---------------------------------------------------------------------------
// SFTP backed by a folder
// ---------------------------------------------------------------------------

enum Open {
    File(std::fs::File),
    Dir(Vec<File>),
}

struct SftpFs {
    root: PathBuf,
    handles: HashMap<Vec<u8>, Open>,
    next: u64,
    hostile: bool,
    shared: Arc<FsShared>,
}

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

fn io_code(e: std::io::Error) -> StatusCode {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn attrs_of(meta: &std::fs::Metadata) -> FileAttributes {
    let mut a = FileAttributes::empty();
    a.size = Some(meta.len());
    a.permissions = Some(if meta.is_dir() { 0o040755 } else { 0o100644 });
    a.mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as u32);
    a.atime = a.mtime;
    a
}

impl SftpFs {
    /// Follows the virtual links in a path; the last part only if asked to.
    fn real(&self, p: &SftpString, last: bool) -> String {
        let links = self.shared.links.lock().unwrap();
        let s = String::from_utf8_lossy(p.as_bytes()).to_string();
        let parts: Vec<&str> = s.split('/').filter(|x| !x.is_empty()).collect();
        let mut out = String::new();
        for (i, x) in parts.iter().enumerate() {
            let here = format!("{out}/{x}");
            out = match links.get(&here) {
                Some(t) if (last || i + 1 < parts.len()) && t.starts_with('/') => t.clone(),
                Some(t) if last || i + 1 < parts.len() => format!("{out}/{t}"),
                _ => here,
            };
        }
        out
    }
    /// The link itself, if the path names one.
    fn link(&self, p: &SftpString) -> Option<(String, String)> {
        let at = self.real(p, false);
        self.shared.links.lock().unwrap().get(&at).cloned().map(|t| (at, t))
    }
    fn attrs(&self, p: &Path, m: &std::fs::Metadata) -> FileAttributes {
        let mut a = attrs_of(m);
        if let Some(mode) = self.shared.modes.lock().unwrap().get(p) {
            a.permissions = Some(a.permissions.unwrap_or(0) & !0o7777 | mode);
        }
        a
    }
    fn set(&self, p: &Path, a: &FileAttributes) -> Result<(), StatusCode> {
        if let Some(mode) = a.permissions {
            self.shared.modes.lock().unwrap().insert(p.to_path_buf(), mode & 0o7777);
        }
        if let (Some(t), true) = (a.mtime, p.is_file()) {
            let f = std::fs::OpenOptions::new().write(true).open(p).map_err(io_code)?;
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(t as u64)).map_err(io_code)?;
        }
        Ok(())
    }
    fn path(&self, p: &SftpString) -> Result<PathBuf, StatusCode> {
        let s = self.real(p, true);
        let mut out = self.root.clone();
        for part in s.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => return Err(StatusCode::PermissionDenied),
                p => out.push(p),
            }
        }
        Ok(out)
    }
    fn handle(&mut self, o: Open) -> SftpHandle {
        self.next += 1;
        let h = format!("h{}", self.next).into_bytes();
        self.handles.insert(h.clone(), o);
        SftpHandle::from(&h)
    }
}

fn normalize(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for x in p.split('/') {
        match x {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            x => parts.push(x),
        }
    }
    format!("/{}", parts.join("/"))
}

impl russh_sftp::server::Handler for SftpFs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _ext: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let s = String::from_utf8_lossy(path.as_bytes()).to_string();
        Ok(Name { id, files: vec![File::dummy(normalize(&s))] })
    }

    async fn open(&mut self, id: u32, filename: SftpString, pflags: OpenFlags, _attrs: FileAttributes) -> Result<Handle, Self::Error> {
        let p = self.path(&filename)?;
        let mut o = std::fs::OpenOptions::new();
        o.read(pflags.contains(OpenFlags::READ));
        o.write(pflags.contains(OpenFlags::WRITE) || pflags.contains(OpenFlags::APPEND));
        o.append(pflags.contains(OpenFlags::APPEND));
        o.create(pflags.contains(OpenFlags::CREATE));
        o.truncate(pflags.contains(OpenFlags::TRUNCATE));
        let f = o.open(&p).map_err(io_code)?;
        Ok(Handle { id, handle: self.handle(Open::File(f)) })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        self.handles.remove(handle.as_bytes());
        Ok(ok(id))
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let Some(Open::File(f)) = self.handles.get_mut(handle.as_bytes()) else { return Err(StatusCode::Failure) };
        f.seek(SeekFrom::Start(offset)).map_err(io_code)?;
        let mut buf = vec![0u8; len.min(256 * 1024) as usize];
        let n = f.read(&mut buf).map_err(io_code)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        let Some(Open::File(f)) = self.handles.get_mut(handle.as_bytes()) else { return Err(StatusCode::Failure) };
        f.seek(SeekFrom::Start(offset)).map_err(io_code)?;
        f.write_all(&data).map_err(io_code)?;
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let p = self.path(&path)?;
        let mut files = Vec::new();
        for e in std::fs::read_dir(&p).map_err(io_code)?.flatten() {
            if let Ok(m) = e.metadata() {
                files.push(File::new(e.file_name().to_string_lossy().to_string(), self.attrs(&e.path(), &m)));
            }
        }
        let dir = self.real(&path, true);
        for (k, t) in self.shared.links.lock().unwrap().iter() {
            if let Some(n) = k.strip_prefix(&dir).map(|r| r.trim_start_matches('/')).filter(|n| !n.is_empty() && !n.contains('/')) {
                files.push(File::new(n.to_string(), FileAttributes { size: Some(t.len() as u64), permissions: Some(0o120777), ..Default::default() }));
            }
        }
        if self.hostile {
            for name in HOSTILE_NAMES {
                let attrs = FileAttributes { size: Some(4), permissions: Some(0o100644), ..Default::default() };
                files.push(File::new(name.to_string(), attrs));
            }
        }
        Ok(Handle { id, handle: self.handle(Open::Dir(files)) })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        match self.handles.get_mut(handle.as_bytes()) {
            // In portions, like real servers.
            Some(Open::Dir(files)) if files.is_empty() => Err(StatusCode::Eof),
            Some(Open::Dir(files)) => Ok(Name { id, files: files.drain(..files.len().min(100)).collect() }),
            _ => Err(StatusCode::Failure),
        }
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let p = self.path(&path)?;
        let m = std::fs::metadata(&p).map_err(io_code)?;
        Ok(Attrs { id, attrs: self.attrs(&p, &m) })
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let (_, t) = self.link(&path).ok_or(StatusCode::NoSuchFile)?;
        Ok(Name { id, files: vec![File::dummy(t)] })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        if let Some((_, t)) = self.link(&path) {
            return Ok(Attrs { id, attrs: FileAttributes { size: Some(t.len() as u64), permissions: Some(0o120777), ..Default::default() } });
        }
        self.stat(id, path).await
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        let Some(Open::File(f)) = self.handles.get(handle.as_bytes()) else { return Err(StatusCode::Failure) };
        let m = f.metadata().map_err(io_code)?;
        Ok(Attrs { id, attrs: attrs_of(&m) })
    }

    async fn setstat(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Result<Status, Self::Error> {
        self.set(&self.path(&path)?, &attrs)?;
        Ok(ok(id))
    }

    async fn fsetstat(&mut self, id: u32, _handle: SftpHandle, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        Ok(ok(id))
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        if let Some((k, _)) = self.link(&filename) {
            self.shared.links.lock().unwrap().remove(&k);
            return Ok(ok(id));
        }
        std::fs::remove_file(self.path(&filename)?).map_err(io_code)?;
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        std::fs::create_dir(self.path(&path)?).map_err(io_code)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        if self.link(&path).is_some() {
            return Err(StatusCode::Failure);
        }
        std::fs::remove_dir(self.path(&path)?).map_err(io_code)?;
        Ok(ok(id))
    }

    async fn rename(&mut self, id: u32, oldpath: SftpString, newpath: SftpString) -> Result<Status, Self::Error> {
        let (a, b) = (self.path(&oldpath)?, self.path(&newpath)?);
        if b.exists() {
            return Err(StatusCode::Failure);
        }
        std::fs::rename(a, b).map_err(io_code)?;
        Ok(ok(id))
    }
}

/// A temporary folder for a test or the self-test, removed by the caller.
pub fn temp_dir(tag: &str) -> PathBuf {
    let n: [u8; 4] = crate::crypto::random_bytes();
    let d = std::env::temp_dir().join(format!("hostforge-{tag}-{}-{:02x}{:02x}{:02x}{:02x}", std::process::id(), n[0], n[1], n[2], n[3]));
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn remove_dir(p: &Path) {
    let _ = std::fs::remove_dir_all(p);
}
