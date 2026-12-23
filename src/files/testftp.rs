//! A small throwaway FTP/FTPS server on 127.0.0.1 for the tests and the
//! self-test. It serves a temporary folder, and can behave like the many kinds
//! of servers out there: old listings, no `MLSD`, no resume, a private address
//! in `PASV`, insisting on TLS session reuse, cutting the connection…

use super::time;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const USER: &str = "tester";
pub const PASSWORD: &str = "test pass ü/1";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Unix,
    Dos,
}

#[derive(Clone)]
pub struct Options {
    pub root: PathBuf,
    pub tls: Option<Arc<rustls::ServerConfig>>,
    pub implicit: bool,
    /// Refuse data connections whose TLS session is not a resumed one.
    pub require_reuse: bool,
    /// Refuse to sign in without TLS.
    pub require_tls: bool,
    pub mlsd: bool,
    pub style: Style,
    pub utf8: bool,
    /// Code page of the names on the wire, when not UTF-8.
    pub encoding: Option<&'static encoding_rs::Encoding>,
    pub rest: bool,
    pub appe: bool,
    pub mfmt: bool,
    pub size: bool,
    pub epsv: bool,
    /// Answer PASV with this address instead of our own.
    pub pasv_ip: [u8; 4],
    /// Seconds the `LIST` clock is ahead of UTC.
    pub zone: i64,
    pub max_users: usize,
    /// RNTO onto an existing file fails.
    pub strict_rename: bool,
    /// Listings show links to folders as folders.
    pub hide_links: bool,
    /// New files cannot be created (existing ones can be written).
    pub no_new_files: bool,
    /// Extra raw lines in every listing (hostile names).
    pub extra: Vec<String>,
    /// Bytes per second for data, 0 = as fast as possible.
    pub slow: usize,
}

impl Options {
    pub fn new(root: PathBuf) -> Options {
        Options {
            root,
            tls: None,
            implicit: false,
            require_reuse: false,
            require_tls: false,
            mlsd: true,
            style: Style::Unix,
            utf8: true,
            encoding: None,
            rest: true,
            appe: true,
            mfmt: true,
            size: true,
            epsv: true,
            pasv_ip: [127, 0, 0, 1],
            zone: 0,
            max_users: 0,
            strict_rename: false,
            hide_links: false,
            no_new_files: false,
            extra: vec![],
            slow: 0,
        }
    }
}

/// What a test can look at or change while the server runs.
#[derive(Default)]
pub struct Shared {
    pub commands: Mutex<Vec<String>>,
    pub modes: Mutex<HashMap<String, u32>>,
    /// Virtual links: path → target.
    pub links: Mutex<HashMap<String, String>>,
    /// Paths that answer "Permission denied".
    pub denied: Mutex<HashSet<String>>,
    /// Cuts every connection after this many more data bytes (if ≥ 0).
    pub cut_after: AtomicI64,
    pub users: AtomicUsize,
    pub most_users: AtomicUsize,
    pub transfers: AtomicUsize,
    pub most_transfers: AtomicUsize,
    pub reused: AtomicUsize,
    pub down: AtomicBool,
    kill: tokio::sync::Notify,
}

impl Shared {
    /// Drops all connections now.
    pub fn kill_all(&self) {
        self.kill.notify_waiters();
    }
    pub fn said(&self, prefix: &str) -> usize {
        self.commands.lock().unwrap().iter().filter(|c| c.starts_with(prefix)).count()
    }
}

pub struct TestFtp {
    pub port: u16,
    pub shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestFtp {
    fn drop(&mut self) {
        self.task.abort();
        self.shared.kill_all();
    }
}

pub async fn start(o: Options) -> std::io::Result<TestFtp> {
    std::fs::create_dir_all(&o.root)?;
    let l = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = l.local_addr()?.port();
    let shared = Arc::new(Shared { cut_after: AtomicI64::new(-1), ..Default::default() });
    let (o, sh) = (Arc::new(o), shared.clone());
    let task = tokio::spawn(async move {
        while let Ok((s, peer)) = l.accept().await {
            if sh.down.load(SeqCst) {
                continue;
            }
            let (o, sh) = (o.clone(), sh.clone());
            tokio::spawn(async move {
                let n = sh.users.fetch_add(1, SeqCst) + 1;
                sh.most_users.fetch_max(n, SeqCst);
                let killed = sh.kill.notified();
                let mut c = Conn { o: o.clone(), sh: sh.clone(), peer: peer.ip(), cwd: "/".into(), user: String::new(), ok: false, rest: 0, from: None, way: None, prot: false, secure: false, full: o.max_users > 0 && n > o.max_users };
                tokio::select! {
                    _ = c.run(s) => {}
                    _ = killed => {}
                }
                sh.users.fetch_sub(1, SeqCst);
            });
        }
    });
    Ok(TestFtp { port, shared, task })
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

enum Way {
    Listen(TcpListener),
    Connect(SocketAddr),
}

struct Conn {
    o: Arc<Options>,
    sh: Arc<Shared>,
    peer: IpAddr,
    cwd: String,
    user: String,
    ok: bool,
    rest: u64,
    from: Option<String>,
    way: Option<Way>,
    prot: bool,
    secure: bool,
    full: bool,
}

struct Busy(Arc<Shared>);
impl Busy {
    fn new(s: &Arc<Shared>) -> Busy {
        let n = s.transfers.fetch_add(1, SeqCst) + 1;
        s.most_transfers.fetch_max(n, SeqCst);
        Busy(s.clone())
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.transfers.fetch_sub(1, SeqCst);
    }
}

fn io_reply(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "550 No such file or directory.".into(),
        std::io::ErrorKind::AlreadyExists => "550 File exists.".into(),
        std::io::ErrorKind::DirectoryNotEmpty => "550 Directory not empty.".into(),
        _ => "550 Failed.".into(),
    }
}

impl Conn {
    fn decode(&self, b: &[u8]) -> String {
        match self.o.encoding {
            Some(e) => e.decode(b).0.into_owned(),
            None => String::from_utf8_lossy(b).into_owned(),
        }
    }
    fn encode(&self, s: &str) -> Vec<u8> {
        match self.o.encoding {
            Some(e) => e.encode(s).0.into_owned(),
            None => s.as_bytes().to_vec(),
        }
    }
    fn full(&self, arg: &str) -> String {
        super::path::resolve(&self.cwd, if arg.is_empty() { "." } else { arg })
    }
    /// Follows the virtual links of a path (all but the last part, or all).
    fn real(&self, p: &str, last: bool) -> String {
        let links = self.sh.links.lock().unwrap();
        let mut out = String::from("/");
        let parts: Vec<&str> = p.split('/').filter(|x| !x.is_empty()).collect();
        for (i, part) in parts.iter().enumerate() {
            out = super::path::join(&out, part);
            if last || i + 1 < parts.len() {
                if let Some(t) = links.get(&out) {
                    out = super::path::resolve(&super::path::parent(&out), t);
                }
            }
        }
        out
    }
    fn disk(&self, p: &str) -> PathBuf {
        let p = self.real(p, true);
        p.split('/').filter(|x| !x.is_empty()).fold(self.o.root.clone(), |d, x| d.join(x))
    }

    async fn run(&mut self, s: TcpStream) {
        let mut s: Box<dyn Io> = if self.o.implicit {
            let Some(c) = &self.o.tls else { return };
            match tokio_rustls::TlsAcceptor::from(c.clone()).accept(s).await {
                Ok(t) => {
                    self.secure = true;
                    Box::new(t)
                }
                Err(_) => return,
            }
        } else {
            let hello: &[u8] = if self.full { b"421 Too many connections from your address.\r\n" } else { b"220-HostForge test server\r\n220 Ready.\r\n" };
            let mut s = s;
            if s.write_all(hello).await.is_err() || self.full {
                let _ = s.shutdown().await;
                return;
            }
            // AUTH TLS happens on the bare socket, before anything is boxed.
            match self.before_tls(s).await {
                Some(b) => b,
                None => return,
            }
        };
        if self.o.implicit && s.write_all(b"220 Ready.\r\n").await.is_err() {
            return;
        }
        let mut buf = Vec::new();
        while let Some(line) = line(&mut s, &mut buf).await {
            if !self.command(&mut s, &line).await {
                return;
            }
        }
    }

    async fn before_tls(&mut self, mut s: TcpStream) -> Option<Box<dyn Io>> {
        if self.o.tls.is_none() && !self.o.require_tls {
            return Some(Box::new(s));
        }
        let mut buf = Vec::new();
        loop {
            let l = line(&mut s, &mut buf).await?;
            let text = String::from_utf8_lossy(&l).to_string();
            self.sh.commands.lock().unwrap().push(text.clone());
            if text.to_ascii_uppercase().starts_with("AUTH") {
                match &self.o.tls {
                    Some(c) => {
                        s.write_all(b"234 Go ahead.\r\n").await.ok()?;
                        let t = tokio_rustls::TlsAcceptor::from(c.clone()).accept(s).await.ok()?;
                        self.secure = true;
                        return Some(Box::new(t));
                    }
                    None => s.write_all(b"502 Not here.\r\n").await.ok()?,
                }
            } else if self.o.require_tls {
                s.write_all(b"530 Non-anonymous sessions must use encryption (TLS).\r\n").await.ok()?;
            } else {
                self.answer(&mut s, "331 Password please.").await;
                self.user = text.split_once(' ').map(|x| x.1.to_string()).unwrap_or_default();
                return Some(Box::new(s));
            }
        }
    }

    async fn answer(&self, s: &mut (impl AsyncWrite + Unpin + ?Sized), t: &str) -> bool {
        s.write_all(&[self.encode(t), b"\r\n".to_vec()].concat()).await.is_ok()
    }

    async fn command(&mut self, s: &mut Box<dyn Io>, raw: &[u8]) -> bool {
        let line = self.decode(raw);
        let (verb, arg) = line.split_once(' ').unwrap_or((&line, ""));
        let (verb, arg) = (verb.to_ascii_uppercase(), arg.to_string());
        self.sh.commands.lock().unwrap().push(if verb == "PASS" { "PASS".into() } else { line.clone() });
        if !self.ok && !["USER", "PASS", "FEAT", "QUIT", "PBSZ", "PROT", "OPTS", "NOOP"].contains(&verb.as_str()) {
            return self.answer(s, "530 Please sign in.").await;
        }
        let rest = std::mem::take(&mut self.rest);
        let p = self.full(&arg);
        if ["CWD", "RETR", "STOR", "APPE", "DELE", "RMD", "MKD", "RNFR", "RNTO", "MLST"].contains(&verb.as_str()) && self.sh.denied.lock().unwrap().contains(&p) {
            return self.answer(s, "550 Permission denied.").await;
        }
        let reply: String = match verb.as_str() {
            "USER" => {
                self.user = arg;
                "331 Password please.".into()
            }
            "PASS" => {
                self.ok = (self.user == USER && arg == PASSWORD) || self.user == "anonymous";
                if self.ok { "230 Hello.".into() } else { "530 Login incorrect.".into() }
            }
            "QUIT" => {
                self.answer(s, "221 Bye.").await;
                return false;
            }
            "NOOP" => "200 OK".into(),
            "PBSZ" => "200 OK".into(),
            "PROT" => {
                self.prot = arg == "P";
                "200 OK".into()
            }
            "FEAT" => {
                let mut f = vec!["211-Features:".to_string()];
                if self.o.mlsd {
                    f.push(" MLST type*;size*;modify*;UNIX.mode;UNIX.owner;UNIX.ownername*;".into());
                }
                for (on, n) in [(self.o.utf8, " UTF8"), (self.o.rest, " REST STREAM"), (self.o.mfmt, " MFMT"), (self.o.size, " SIZE"), (self.o.size, " MDTM"), (self.o.epsv, " EPSV")] {
                    if on {
                        f.push(n.into());
                    }
                }
                f.push("211 End".into());
                f.join("\r\n")
            }
            "OPTS" => "200 OK".into(),
            "TYPE" => "200 OK".into(),
            "PWD" => format!("257 \"{}\" is the current directory", self.cwd.replace('"', "\"\"")),
            "CWD" => {
                if self.disk(&p).is_dir() {
                    self.cwd = p;
                    "250 OK".into()
                } else {
                    "550 Failed to change directory. No such directory.".into()
                }
            }
            "EPSV" if self.o.epsv => match TcpListener::bind(("127.0.0.1", 0)).await {
                Ok(l) => {
                    let port = l.local_addr().map(|a| a.port()).unwrap_or(0);
                    self.way = Some(Way::Listen(l));
                    format!("229 Entering Extended Passive Mode (|||{port}|)")
                }
                Err(_) => "425 No.".into(),
            },
            "PASV" => match TcpListener::bind(("127.0.0.1", 0)).await {
                Ok(l) => {
                    let port = l.local_addr().map(|a| a.port()).unwrap_or(0);
                    self.way = Some(Way::Listen(l));
                    let i = self.o.pasv_ip;
                    format!("227 Entering Passive Mode ({},{},{},{},{},{}).", i[0], i[1], i[2], i[3], port >> 8, port & 255)
                }
                Err(_) => "425 No.".into(),
            },
            "PORT" => {
                let n: Vec<u16> = arg.split(',').filter_map(|x| x.parse().ok()).collect();
                if n.len() == 6 {
                    self.way = Some(Way::Connect(SocketAddr::new(self.peer, n[4] * 256 + n[5])));
                    "200 OK".into()
                } else {
                    "501 Bad address.".into()
                }
            }
            "REST" if self.o.rest => {
                self.rest = arg.parse().unwrap_or(0);
                "350 Restarting.".into()
            }
            "SIZE" if self.o.size => match std::fs::metadata(self.disk(&p)) {
                Ok(m) if m.is_file() => format!("213 {}", m.len()),
                Ok(_) => "550 Not a regular file.".into(),
                Err(e) => io_reply(&e),
            },
            "MDTM" if self.o.size => match std::fs::metadata(self.disk(&p)).and_then(|m| m.modified()) {
                Ok(t) => format!("213 {}", time::compact(time::unix(t))),
                Err(e) => io_reply(&e),
            },
            "MFMT" if self.o.mfmt => {
                let (t, name) = arg.split_once(' ').unwrap_or(("", ""));
                let p = self.full(name);
                match (time::parse_compact(t), std::fs::OpenOptions::new().write(true).open(self.disk(&p))) {
                    (Some(ts), Ok(f)) => {
                        let _ = f.set_modified(time::system(ts));
                        format!("213 Modify={t}; {name}")
                    }
                    (_, Err(e)) => io_reply(&e),
                    _ => "501 Bad time.".into(),
                }
            }
            "MKD" => match std::fs::create_dir(self.disk(&p)) {
                Ok(()) => format!("257 \"{p}\" created"),
                Err(e) => io_reply(&e),
            },
            "RMD" => {
                let l = self.real(&p, false);
                if self.sh.links.lock().unwrap().contains_key(&l) {
                    "550 Not a directory.".into()
                } else {
                    match std::fs::remove_dir(self.disk(&p)) {
                        Ok(()) => "250 OK".into(),
                        Err(e) => io_reply(&e),
                    }
                }
            }
            "DELE" => {
                let l = self.real(&p, false);
                if self.sh.links.lock().unwrap().remove(&l).is_some() {
                    "250 OK".into()
                } else {
                    match std::fs::remove_file(self.disk(&p)) {
                        Ok(()) => "250 OK".into(),
                        Err(e) => io_reply(&e),
                    }
                }
            }
            "RNFR" => {
                if self.disk(&p).exists() {
                    self.from = Some(p);
                    "350 Ready.".into()
                } else {
                    "550 No such file or directory.".into()
                }
            }
            "RNTO" => match self.from.take() {
                Some(from) if self.o.strict_rename && self.disk(&p).exists() && from != p => "553 File exists.".into(),
                Some(from) => match std::fs::rename(self.disk(&from), self.disk(&p)) {
                    Ok(()) => {
                        let mut m = self.sh.modes.lock().unwrap();
                        if let Some(x) = m.remove(&from) {
                            m.insert(p, x);
                        } else {
                            m.remove(&p);
                        }
                        "250 OK".into()
                    }
                    Err(e) => io_reply(&e),
                },
                None => "503 RNFR first.".into(),
            },
            "SITE" => {
                let mut w = arg.splitn(3, ' ');
                match (w.next(), w.next().and_then(|m| u32::from_str_radix(m, 8).ok()), w.next()) {
                    (Some(c), Some(m), Some(n)) if c.eq_ignore_ascii_case("CHMOD") => {
                        let p = self.full(n);
                        if self.disk(&p).exists() {
                            self.sh.modes.lock().unwrap().insert(p, m);
                            "200 OK".into()
                        } else {
                            "550 No such file or directory.".into()
                        }
                    }
                    _ => "500 Unknown.".into(),
                }
            }
            "MLST" if self.o.mlsd => {
                let l = self.real(&p, false);
                match self.facts(&l) {
                    Some(f) => format!("250-Listing\r\n {f} {p}\r\n250 End"),
                    None => "550 No such file or directory.".into(),
                }
            }
            "LIST" | "MLSD" if verb == "LIST" || self.o.mlsd => {
                // Like some old servers: "-a" is taken for a name by the DOS style.
                if self.o.style == Style::Dos && arg == "-a" {
                    return self.answer(s, "550 -a: No such file or directory.").await;
                }
                let text = self.listing(&self.full(arg.trim_start_matches("-a").trim()), verb == "MLSD");
                return self.transfer(s, Job::Send(text)).await;
            }
            "RETR" => match std::fs::File::open(self.disk(&p)).and_then(|f| f.metadata().map(|m| (f, m))) {
                Ok((mut f, m)) if m.is_file() => {
                    let _ = std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(rest));
                    return self.transfer(s, Job::File(f)).await;
                }
                Ok(_) => "550 Not a regular file.".into(),
                Err(e) => io_reply(&e),
            },
            "STOR" | "APPE" if verb == "STOR" || self.o.appe => {
                let d = self.disk(&p);
                if self.o.no_new_files && !d.exists() {
                    return self.answer(s, "550 Permission denied.").await;
                }
                let mut o = std::fs::OpenOptions::new();
                o.write(true).create(true);
                if verb == "APPE" {
                    o.append(true);
                } else if rest == 0 {
                    o.truncate(true);
                }
                match o.open(&d) {
                    Ok(mut f) => {
                        if rest > 0 {
                            let _ = std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(rest));
                        }
                        return self.transfer(s, Job::Receive(f)).await;
                    }
                    Err(e) => io_reply(&e),
                }
            }
            _ => "500 Unknown command.".into(),
        };
        self.answer(s, &reply).await
    }

    fn facts(&self, p: &str) -> Option<String> {
        if let Some(t) = self.sh.links.lock().unwrap().get(p) {
            if self.o.hide_links {
                return Some("type=dir;modify=20240101000000;UNIX.mode=0755;".into());
            }
            return Some(format!("type=OS.unix=slink:{t};size=1;modify=20240101000000;UNIX.mode=0777;"));
        }
        let m = std::fs::metadata(self.disk(p)).ok()?;
        let t = time::compact(m.modified().map(time::unix).unwrap_or(0));
        let mode = self.sh.modes.lock().unwrap().get(p).copied().unwrap_or(if m.is_dir() { 0o755 } else { 0o644 });
        Some(if m.is_dir() { format!("type=dir;modify={t};UNIX.mode=0{mode:o};UNIX.ownername=web;") } else { format!("type=file;size={};modify={t};UNIX.mode=0{mode:o};UNIX.ownername=web;", m.len()) })
    }

    fn listing(&self, dir: &str, mlsd: bool) -> Vec<u8> {
        const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let mut out = String::new();
        let now = crate::model::now();
        let mut names: Vec<String> = std::fs::read_dir(self.disk(dir)).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        let real = self.real(dir, true);
        names.extend(self.sh.links.lock().unwrap().keys().filter(|k| super::path::parent(k) == real).map(|k| super::path::name_of(k).to_string()));
        for n in names {
            let p = super::path::join(&real, &n);
            if mlsd {
                if let Some(f) = self.facts(&p) {
                    out.push_str(&format!("{f} {n}\r\n"));
                }
                continue;
            }
            if let Some(t) = self.sh.links.lock().unwrap().get(&p) {
                out.push_str(&format!("lrwxrwxrwx 1 web web 1 Jan 01 2024 {n} -> {t}\r\n"));
                continue;
            }
            let Ok(m) = std::fs::metadata(self.disk(&p)) else { continue };
            let ts = m.modified().map(time::unix).unwrap_or(0) + self.o.zone;
            let (y, mo, d, h, mi, _) = time::civil(ts);
            match self.o.style {
                Style::Dos => {
                    let (h12, half) = (if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" });
                    let what = if m.is_dir() { "      <DIR>         ".to_string() } else { format!("{:>20}", m.len()) };
                    out.push_str(&format!("{mo:02}-{d:02}-{:02}  {h12:02}:{mi:02}{half} {what} {n}\r\n", y % 100));
                }
                Style::Unix => {
                    let mode = self.sh.modes.lock().unwrap().get(&p).copied().unwrap_or(if m.is_dir() { 0o755 } else { 0o644 });
                    let when = if now - ts < 180 * 86_400 && ts <= now + 86_400 { format!("{h:02}:{mi:02}") } else { format!(" {y}") };
                    out.push_str(&format!("{}{} 1 web web {} {} {d:>2} {when} {n}\r\n", if m.is_dir() { 'd' } else { '-' }, super::types::perms_text(mode), m.len(), MON[mo as usize - 1]));
                }
            }
        }
        for l in &self.o.extra {
            out.push_str(l);
            out.push_str("\r\n");
        }
        self.encode(&out)
    }

    /// Moves data. Returns false when the connection was cut.
    async fn transfer(&mut self, s: &mut Box<dyn Io>, job: Job) -> bool {
        let Some(way) = self.way.take() else { return self.answer(s, "425 Use PASV first.").await };
        if self.secure && !self.prot {
            return self.answer(s, "522 Data connections must be encrypted.").await;
        }
        let tcp = match way {
            Way::Listen(l) => {
                if !self.answer(s, "150 Here it comes.").await {
                    return false;
                }
                match tokio::time::timeout(Duration::from_secs(5), l.accept()).await {
                    Ok(Ok((t, _))) => t,
                    _ => return self.answer(s, "425 No connection.").await,
                }
            }
            Way::Connect(a) => {
                let Ok(t) = TcpStream::connect(a).await else { return self.answer(s, "425 Cannot connect.").await };
                if !self.answer(s, "150 Here it comes.").await {
                    return false;
                }
                t
            }
        };
        let mut d: Box<dyn Io> = if self.prot {
            let Some(c) = &self.o.tls else { return false };
            match tokio_rustls::TlsAcceptor::from(c.clone()).accept(tcp).await {
                Ok(t) => {
                    let resumed = t.get_ref().1.handshake_kind() == Some(rustls::HandshakeKind::Resumed);
                    if resumed {
                        self.sh.reused.fetch_add(1, SeqCst);
                    } else if self.o.require_reuse {
                        drop(t);
                        return self.answer(s, "522 SSL connection failed; session reuse required").await;
                    }
                    Box::new(t)
                }
                Err(_) => return self.answer(s, "425 TLS failed.").await,
            }
        } else {
            Box::new(tcp)
        };
        let is_file = !matches!(job, Job::Send(_));
        let _busy = is_file.then(|| Busy::new(&self.sh));
        // Counts file bytes against the point where the test cuts the line.
        let allowed = |n: usize| -> Option<usize> {
            if !is_file || self.sh.cut_after.load(SeqCst) < 0 {
                return None;
            }
            let left = self.sh.cut_after.fetch_sub(n as i64, SeqCst);
            (left < n as i64).then(|| {
                self.sh.cut_after.store(-1, SeqCst);
                left.max(0) as usize
            })
        };
        let mut buf = vec![0u8; if self.o.slow > 0 { (self.o.slow / 50).clamp(512, 65536) } else { 65536 }];
        let mut good = true;
        match job {
            Job::Send(b) => good = d.write_all(&b).await.is_ok(),
            Job::File(mut f) => loop {
                let n = std::io::Read::read(&mut f, &mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                if let Some(k) = allowed(n) {
                    let _ = d.write_all(&buf[..k]).await;
                    let _ = d.flush().await;
                    return false;
                }
                if d.write_all(&buf[..n]).await.is_err() {
                    good = false;
                    break;
                }
                if self.o.slow > 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            },
            Job::Receive(mut f) => loop {
                match d.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Some(k) = allowed(n) {
                            let _ = std::io::Write::write_all(&mut f, &buf[..k]);
                            return false;
                        }
                        let _ = std::io::Write::write_all(&mut f, &buf[..n]);
                        if self.o.slow > 0 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                    Err(_) => {
                        good = false;
                        break;
                    }
                }
            },
        }
        let _ = d.shutdown().await;
        drop(d);
        self.answer(s, if good { "226 Done." } else { "426 Connection closed; transfer aborted." }).await
    }
}

enum Job {
    Send(Vec<u8>),
    File(std::fs::File),
    Receive(std::fs::File),
}

async fn line(s: &mut (impl AsyncRead + Unpin + ?Sized), buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    loop {
        if let Some(i) = buf.iter().position(|b| *b == b'\n') {
            let mut l: Vec<u8> = buf.drain(..=i).collect();
            l.truncate(l.len() - 1);
            if l.last() == Some(&b'\r') {
                l.pop();
            }
            return Some(l);
        }
        let mut b = [0u8; 1024];
        match s.read(&mut b).await {
            Ok(n) if n > 0 => buf.extend_from_slice(&b[..n]),
            _ => return None,
        }
    }
}
