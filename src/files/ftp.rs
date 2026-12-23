//! An FTP client: plain, with explicit TLS (`AUTH TLS`) and with implicit TLS.
//!
//! Written for HostForge because it has to combine things that the existing
//! crates do not offer together: names in old code pages, TLS session reuse on
//! the data connection, certificates pinned by the user, and transfers that can
//! be dropped at any moment.

use super::certs::{CertProblem, Verifier};
use super::encoding::Names;
use super::error::{FsError, Kind, Result};
use super::listing;
use super::log::{ConnLog, Dir};
use super::path;
use super::types::{Caps, Entry, FileKind, Fut, RemoteFs, Sink, Source};
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    /// Not encrypted. Only when the user chose it.
    Plain,
    Explicit,
    Implicit,
}

#[derive(Clone)]
pub struct FtpConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub user: String,
    pub password: Zeroizing<String>,
    /// The server connects back to this PC for data.
    pub active: bool,
    pub names: Names,
    /// Trusted certificate (SHA-256), if the user pinned one.
    pub pinned: Option<String>,
    pub system: Arc<dyn rustls::client::danger::ServerCertVerifier>,
    /// Set after a server refused a data connection because its TLS 1.3 session
    /// was not reused; TLS 1.2 sessions can be reused any number of times.
    pub tls12: Arc<AtomicBool>,
    pub log: Arc<ConnLog>,
    /// Seconds to wait for a reply or for data.
    pub timeout: u64,
}

/// Why a connection could not be opened.
pub enum OpenError {
    Certificate(Box<CertProblem>),
    Fs(FsError),
}

impl From<FsError> for OpenError {
    fn from(e: FsError) -> Self {
        OpenError::Fs(e)
    }
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
    /// While the socket is inside the TLS handshake.
    Gone,
}

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Tls(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Gone => Poll::Ready(Err(std::io::ErrorKind::NotConnected.into())),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_write(cx, b),
            Stream::Tls(s) => Pin::new(s).poll_write(cx, b),
            Stream::Gone => Poll::Ready(Err(std::io::ErrorKind::NotConnected.into())),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_flush(cx),
            Stream::Tls(s) => Pin::new(s).poll_flush(cx),
            Stream::Gone => Poll::Ready(Err(std::io::ErrorKind::NotConnected.into())),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Tls(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Gone => Poll::Ready(Err(std::io::ErrorKind::NotConnected.into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub code: u16,
    /// Lines without the code.
    pub lines: Vec<Vec<u8>>,
}

impl Reply {
    fn text(&self) -> String {
        self.lines.iter().map(|l| String::from_utf8_lossy(l).trim().to_string()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
    }
    fn ok(&self) -> bool {
        (200..300).contains(&self.code)
    }
    /// The server does not know the command (as opposed to refusing this one).
    fn unknown(&self) -> bool {
        matches!(self.code, 500 | 501 | 502 | 504 | 202)
    }
}

/// Turns a refusal into an error with a plain explanation.
fn refused(r: &Reply) -> FsError {
    let text = r.text();
    let low = text.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| low.contains(x));
    let (kind, say) = match r.code {
        421 => (Kind::Busy, "The server closed the connection. It may allow only a few connections at a time; lower the number of simultaneous transfers of this site."),
        425 | 426 => (Kind::Network, "The data connection failed. If this keeps happening, switch between passive and active mode in the site's settings."),
        430 | 530 | 532 => (Kind::Auth, "The server did not accept the sign-in. Check the user name and password."),
        450 | 451 => (Kind::Busy, "The server is busy with this file. Try again in a moment."),
        452 | 552 => (Kind::NoSpace, "The server has no space left, or your quota is used up."),
        522 => (Kind::Network, "The server refused the encryption of the data connection."),
        550 | 553 if has(&["exist"]) && !has(&["not exist", "n't exist"]) => (Kind::Exists, "It already exists on the server."),
        550 if has(&["no such", "not found", "not exist", "n't exist", "cannot find", "can't find"]) => (Kind::NotFound, "It is not on the server (any more). Refresh the folder."),
        550 | 553 if has(&["denied", "permission", "not allowed", "access", "operation not permitted", "read-only"]) => (Kind::Denied, "The server does not allow this for your account."),
        550 | 553 => (Kind::Other, "The server refused."),
        500..=504 => (Kind::Unsupported, "This server does not support that."),
        400..=499 => (Kind::Busy, "The server cannot do this right now."),
        _ => (Kind::Other, "The server gave an unexpected answer."),
    };
    FsError::new(kind, if text.is_empty() { say.to_string() } else { format!("{say} (Server: {} {text})", r.code) })
}

pub struct Ftp {
    cfg: FtpConfig,
    ctl: Stream,
    buf: Vec<u8>,
    tls: Option<(Arc<ClientConfig>, ServerName<'static>)>,
    peer: IpAddr,
    local: IpAddr,
    feat: Vec<String>,
    home: String,
    /// A command is running; if its future was dropped, the connection is lost.
    busy: bool,
    broken: bool,
    epsv: bool,
    mlsd: bool,
    list_a: bool,
    no_size: bool,
    chmod: bool,
    mdtm_sets: bool,
    /// Seconds to subtract from the times in `LIST`, once known.
    offset: Option<i64>,
}

const MAX_LINE: usize = 64 * 1024;

impl Ftp {
    pub async fn connect(cfg: FtpConfig) -> std::result::Result<Ftp, OpenError> {
        cfg.log.note(format!("Connecting to {}:{}…", cfg.host, cfg.port));
        let tcp = match tokio::time::timeout(Duration::from_secs(cfg.timeout.min(20)), TcpStream::connect((cfg.host.as_str(), cfg.port))).await {
            Err(_) => return Err(FsError::new(Kind::Network, format!("{}:{} did not answer. Check the address and port, and that no firewall is in the way.", cfg.host, cfg.port)).into()),
            Ok(Err(e)) => return Err(FsError::net(&e).context(format!("{}:{}", cfg.host, cfg.port)).into()),
            Ok(Ok(t)) => t,
        };
        keep_alive(&tcp);
        let _ = tcp.set_nodelay(true);
        let (Ok(peer), Ok(local)) = (tcp.peer_addr(), tcp.local_addr()) else { return Err(FsError::lost().into()) };
        let mut f = Ftp {
            ctl: Stream::Plain(tcp),
            buf: Vec::new(),
            tls: None,
            peer: peer.ip(),
            local: local.ip(),
            feat: Vec::new(),
            home: "/".into(),
            busy: true,
            broken: false,
            epsv: true,
            mlsd: false,
            list_a: true,
            no_size: false,
            chmod: true,
            mdtm_sets: true,
            offset: None,
            cfg,
        };
        if f.cfg.security == Security::Implicit {
            f.start_tls().await?;
        }
        let mut hello = f.reply().await?;
        while hello.code == 120 {
            hello = f.reply().await?;
        }
        if !hello.ok() {
            return Err(refused(&hello).into());
        }
        if f.cfg.security == Security::Explicit {
            let mut r = f.command("AUTH TLS").await?;
            if r.code != 234 {
                r = f.command("AUTH SSL").await?;
            }
            if r.code != 234 && r.code != 334 {
                return Err(FsError::new(
                    Kind::Unsupported,
                    "This server does not offer encryption (FTPS). Nothing was sent: no user name and no password. If you accept that everyone on the way can read them, choose \"FTP, not encrypted\" in the site's settings.",
                )
                .into());
            }
            // Bytes that arrived before the encryption started were not protected.
            if !f.buf.is_empty() {
                return Err(FsError::new(Kind::Certificate, "The server sent extra data before the encryption started. The connection was stopped, because someone may be tampering with it.").into());
            }
            f.start_tls().await?;
        }
        f.sign_in().await?;
        f.busy = false;
        Ok(f)
    }

    async fn start_tls(&mut self) -> std::result::Result<(), OpenError> {
        let provider = super::certs::provider();
        let verifier = Arc::new(Verifier { pinned: self.cfg.pinned.clone(), system: self.cfg.system.clone(), provider: provider.clone(), problem: Default::default() });
        let versions: &[&rustls::SupportedProtocolVersion] = if self.cfg.tls12.load(Ordering::Relaxed) { &[&rustls::version::TLS12] } else { &[&rustls::version::TLS13, &rustls::version::TLS12] };
        let tls_err = |e: String| FsError::new(Kind::Other, format!("Encryption could not be set up: {e}"));
        let mut c = ClientConfig::builder_with_provider(provider).with_protocol_versions(versions).map_err(|e| tls_err(e.to_string()))?.dangerous().with_custom_certificate_verifier(verifier.clone()).with_no_client_auth();
        // One session memory for this connection and its data connections:
        // many servers accept data only from the session that signed in.
        c.resumption = rustls::client::Resumption::in_memory_sessions(16);
        let c = Arc::new(c);
        let name = ServerName::try_from(self.cfg.host.clone()).map_err(|_| FsError::new(Kind::Other, format!("{} is not a valid server name.", self.cfg.host)))?;
        let Stream::Plain(tcp) = std::mem::replace(&mut self.ctl, Stream::Gone) else { return Err(FsError::lost().into()) };
        let con = tokio_rustls::TlsConnector::from(c.clone());
        let r = tokio::time::timeout(Duration::from_secs(self.cfg.timeout), con.connect(name.clone(), tcp)).await;
        match r {
            Ok(Ok(s)) => {
                let (_, conn) = s.get_ref();
                self.cfg.log.note(match conn.protocol_version() {
                    Some(rustls::ProtocolVersion::TLSv1_3) => "Encrypted with TLS 1.3.",
                    _ => "Encrypted with TLS 1.2.",
                });
                self.ctl = Stream::Tls(Box::new(s));
                self.tls = Some((c, name));
                Ok(())
            }
            Ok(Err(e)) => {
                self.broken = true;
                if let Some(p) = verifier.problem.lock().unwrap().take() {
                    self.cfg.log.add(Dir::Error, format!("Certificate not accepted: {}", p.reason));
                    return Err(OpenError::Certificate(Box::new(p)));
                }
                let hint = if self.cfg.security == Security::Implicit { " If the server uses port 21, choose \"FTPS (FTP over TLS)\" instead of \"FTPS, implicit\"." } else { "" };
                Err(FsError::new(if e.kind() == std::io::ErrorKind::InvalidData { Kind::Other } else { Kind::Network }, format!("The encrypted connection could not be started ({e}).{hint}")).into())
            }
            Err(_) => {
                self.broken = true;
                Err(FsError::new(Kind::Network, "The server did not finish starting the encryption in time.").into())
            }
        }
    }

    async fn sign_in(&mut self) -> Result<()> {
        let anonymous = self.cfg.user.is_empty();
        let user = if anonymous { "anonymous".to_string() } else { self.cfg.user.clone() };
        let mut r = self.command(&format!("USER {user}")).await?;
        if r.code == 331 {
            let pw = if anonymous && self.cfg.password.is_empty() { Zeroizing::new("anonymous@".to_string()) } else { self.cfg.password.clone() };
            r = self.command(&Zeroizing::new(format!("PASS {}", pw.as_str()))).await?;
        }
        match r.code {
            230 | 202 | 232 => {}
            332 => return Err(FsError::new(Kind::Unsupported, "The server asks for an \"account\" in addition to the password. HostForge does not support that.")),
            _ => {
                let mut e = refused(&r);
                // Many servers answer 530 for "too many connections" as well.
                let low = r.text().to_lowercase();
                if e.kind == Kind::Auth && ["too many", "maximum", "limit"].iter().any(|w| low.contains(w)) {
                    e = FsError::new(Kind::Busy, format!("The server allows only a few connections at a time. (Server: {} {})", r.code, r.text()));
                } else if self.tls.is_none() && ["tls", "ssl", "encrypt", "secure"].iter().any(|w| low.contains(w)) {
                    e = FsError::new(Kind::Unsupported, "This server only accepts encrypted connections. Choose \"FTPS (FTP over TLS)\" in the site's settings.");
                }
                return Err(e);
            }
        }
        if self.tls.is_some() {
            let _ = self.command("PBSZ 0").await?;
            let r = self.command("PROT P").await?;
            if !r.ok() {
                return Err(FsError::new(Kind::Unsupported, "The server encrypts the sign-in but not the files. HostForge does not send files unprotected on an encrypted site."));
            }
        }
        let r = self.command("FEAT").await?;
        if r.code == 211 {
            self.feat = r.lines.iter().map(|l| String::from_utf8_lossy(l).trim().to_ascii_uppercase()).filter(|l| !l.is_empty()).collect();
        }
        if self.has("UTF8") {
            // Some servers want to be asked; those that do not know it already speak it.
            let _ = self.command("OPTS UTF8 ON").await?;
            self.cfg.names.utf8.store(true, Ordering::Relaxed);
        }
        self.mlsd = self.feat.iter().any(|f| f.starts_with("MLST") || f.starts_with("MLSD"));
        if let Some(f) = self.feat.iter().find(|f| f.starts_with("MLST")).cloned() {
            // Ask for the useful facts that the server leaves out by default.
            let facts: Vec<&str> = f[4..].trim().split(';').map(|x| x.trim_end_matches('*')).filter(|x| ["TYPE", "SIZE", "MODIFY", "UNIX.MODE", "UNIX.OWNER", "UNIX.OWNERNAME", "UNIX.GROUP", "UNIX.GROUPNAME"].contains(x)).collect();
            if facts.contains(&"TYPE") && f.contains(';') {
                let _ = self.command(&format!("OPTS MLST {};", facts.join(";"))).await?;
            }
        }
        let r = self.command("TYPE I").await?;
        if !r.ok() {
            return Err(refused(&r));
        }
        let r = self.command("PWD").await?;
        if r.code == 257 {
            if let Some(p) = r.lines.first().and_then(|l| quoted(l)) {
                let p = self.cfg.names.decode(&p);
                if p.starts_with('/') {
                    self.home = path::normalize(&p);
                }
            }
        }
        Ok(())
    }

    fn has(&self, what: &str) -> bool {
        self.feat.iter().any(|f| f == what || f.starts_with(&format!("{what} ")))
    }

    // ---- Control connection ----------------------------------------------

    async fn send(&mut self, line: &[u8]) -> Result<()> {
        if line.iter().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            return Err(FsError::new(Kind::Other, "This name contains a line break, which FTP cannot send."));
        }
        let mut out = Zeroizing::new(Vec::with_capacity(line.len() + 2));
        for b in line {
            out.push(*b);
            if *b == 0xff {
                out.push(0xff); // Telnet escape
            }
        }
        out.extend_from_slice(b"\r\n");
        let t = Duration::from_secs(self.cfg.timeout);
        let r = tokio::time::timeout(t, async {
            self.ctl.write_all(&out).await?;
            self.ctl.flush().await
        })
        .await;
        match r {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(self.gone(FsError::net(&e))),
            Err(_) => Err(self.gone(FsError::new(Kind::Network, "The server stopped answering."))),
        }
    }

    fn gone(&mut self, e: FsError) -> FsError {
        self.broken = true;
        self.cfg.log.add(Dir::Error, e.message.clone());
        e
    }

    async fn read_line(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                let mut l: Vec<u8> = self.buf.drain(..=i).collect();
                while l.last().is_some_and(|b| matches!(b, b'\r' | b'\n')) {
                    l.pop();
                }
                return Ok(l);
            }
            if self.buf.len() > MAX_LINE {
                return Err(self.gone(FsError::new(Kind::Other, "The server's answer is not FTP. Check the port.")));
            }
            let mut b = [0u8; 4096];
            match tokio::time::timeout(Duration::from_secs(self.cfg.timeout), self.ctl.read(&mut b)).await {
                Err(_) => return Err(self.gone(FsError::new(Kind::Network, "The server did not answer in time."))),
                Ok(Ok(0)) => return Err(self.gone(FsError::lost())),
                Ok(Ok(n)) => self.buf.extend_from_slice(&b[..n]),
                Ok(Err(e)) => return Err(self.gone(FsError::net(&e))),
            }
        }
    }

    async fn reply(&mut self) -> Result<Reply> {
        let first = self.read_line().await?;
        let code = first.get(..3).and_then(|c| std::str::from_utf8(c).ok()).and_then(|c| c.parse::<u16>().ok()).filter(|c| (100..700).contains(c));
        let Some(code) = code else {
            return Err(self.gone(FsError::new(Kind::Other, "The server's answer is not FTP. Check the protocol and the port (SSH and SFTP use 22, FTP uses 21).")));
        };
        self.cfg.log.add(Dir::Received, String::from_utf8_lossy(&first));
        let mut lines = vec![first.get(4..).unwrap_or_default().to_vec()];
        if first.get(3) == Some(&b'-') {
            let end = format!("{code} ").into_bytes();
            loop {
                let l = self.read_line().await?;
                self.cfg.log.add(Dir::Received, String::from_utf8_lossy(&l));
                if l.starts_with(&end) || l == end[..3] {
                    lines.push(l.get(4..).unwrap_or_default().to_vec());
                    break;
                }
                if lines.len() > 5000 {
                    return Err(self.gone(FsError::new(Kind::Other, "The server's answer does not end.")));
                }
                lines.push(l);
            }
        }
        if code == 421 {
            self.broken = true;
        }
        Ok(Reply { code, lines })
    }

    async fn command(&mut self, line: &str) -> Result<Reply> {
        self.cfg.log.sent(line);
        let bytes = Zeroizing::new(self.cfg.names.encode(line));
        self.send(&bytes).await?;
        self.reply().await
    }

    /// `VERB path`, with the path in the server's encoding.
    async fn on_path(&mut self, verb: &str, p: &str) -> Result<Reply> {
        self.cfg.log.sent(&format!("{verb} {p}"));
        let mut b = format!("{verb} ").into_bytes();
        b.extend(self.cfg.names.encode(p));
        self.send(&b).await?;
        self.reply().await
    }

    async fn expect(&mut self, verb: &str, p: &str) -> Result<Reply> {
        let r = self.on_path(verb, p).await?;
        if r.ok() {
            Ok(r)
        } else {
            Err(refused(&r))
        }
    }

    // ---- Data connection ---------------------------------------------------

    async fn passive(&mut self) -> Result<TcpStream> {
        let mut port = None;
        if self.epsv {
            let r = self.command("EPSV").await?;
            if r.code == 229 {
                port = epsv_port(&r.text());
            }
            if port.is_none() {
                self.epsv = false;
            }
        }
        if port.is_none() {
            let r = self.command("PASV").await?;
            if r.code != 227 {
                return Err(refused(&r));
            }
            port = pasv_port(&r.text());
        }
        let port = port.ok_or_else(|| FsError::new(Kind::Other, "The server gave no usable address for the data connection."))?;
        // Always the server we are signed in to. The address in the reply is
        // often a private one behind a router, and could point anywhere.
        let to = SocketAddr::new(self.peer, port);
        match tokio::time::timeout(Duration::from_secs(self.cfg.timeout.min(20)), TcpStream::connect(to)).await {
            Ok(Ok(t)) => {
                keep_alive(&t);
                Ok(t)
            }
            _ => Err(FsError::new(Kind::Network, "The data connection could not be opened. A firewall may block it. Try active mode in the site's settings, or ask the server's administrator to open the passive ports.")),
        }
    }

    async fn listen(&mut self) -> Result<tokio::net::TcpListener> {
        let l = tokio::net::TcpListener::bind((self.local, 0)).await.map_err(|e| FsError::local("Listening for the data connection", &e))?;
        let port = l.local_addr().map_err(|e| FsError::local("Listening for the data connection", &e))?.port();
        let r = match self.local {
            IpAddr::V4(ip) => {
                let o = ip.octets();
                self.command(&format!("PORT {},{},{},{},{},{}", o[0], o[1], o[2], o[3], port >> 8, port & 255)).await?
            }
            IpAddr::V6(ip) => self.command(&format!("EPRT |2|{ip}|{port}|")).await?,
        };
        if r.ok() {
            Ok(l)
        } else {
            Err(refused(&r).context("Active mode"))
        }
    }

    /// Starts `cmd` with a data connection. Returns the stream after the
    /// server's "150".
    async fn data(&mut self, verb: &str, p: Option<&str>, rest: u64) -> Result<Stream> {
        enum Way {
            Out(TcpStream),
            In(tokio::net::TcpListener),
        }
        let way = if self.cfg.active { Way::In(self.listen().await?) } else { Way::Out(self.passive().await?) };
        if rest > 0 {
            let r = self.command(&format!("REST {rest}")).await?;
            if r.code != 350 {
                return Err(FsError::new(Kind::Unsupported, "This server cannot continue a transfer in the middle of a file."));
            }
        }
        let r = match p {
            Some(p) => self.on_path(verb, p).await?,
            None => self.command(verb).await?,
        };
        if !(100..200).contains(&r.code) {
            if rest > 0 {
                // The restart point must not stay behind for the next command.
                self.broken = true;
            }
            return Err(self.reuse_problem(&r).unwrap_or_else(|| refused(&r)));
        }
        let tcp = match way {
            Way::Out(t) => t,
            Way::In(l) => loop {
                match tokio::time::timeout(Duration::from_secs(self.cfg.timeout.min(20)), l.accept()).await {
                    // Somebody else's connection is not the server's.
                    Ok(Ok((_, from))) if from.ip().to_canonical() != self.peer.to_canonical() => continue,
                    Ok(Ok((t, _))) => {
                        keep_alive(&t);
                        break t;
                    }
                    _ => {
                        self.broken = true;
                        return Err(FsError::new(Kind::Network, "The server could not connect back to this PC. Active mode needs an open way in through your router and firewall; passive mode does not."));
                    }
                }
            },
        };
        let Some((c, name)) = self.tls.clone() else { return Ok(Stream::Plain(tcp)) };
        let r = tokio::time::timeout(Duration::from_secs(self.cfg.timeout), tokio_rustls::TlsConnector::from(c).connect(name, tcp)).await;
        match r {
            Ok(Ok(s)) => {
                if s.get_ref().1.handshake_kind() == Some(rustls::HandshakeKind::Full) {
                    self.cfg.log.note("The server did not reuse the TLS session for the data connection.");
                }
                Ok(Stream::Tls(Box::new(s)))
            }
            Ok(Err(_)) | Err(_) => {
                // The reason, if there is one, is on the control connection.
                let said = tokio::time::timeout(Duration::from_secs(3), self.reply()).await.ok().and_then(|r| r.ok());
                self.broken = true;
                self.prefer_tls12();
                Err(said.and_then(|r| self.reuse_problem(&r).or(Some(refused(&r)))).unwrap_or_else(|| FsError::new(Kind::Network, "The data connection could not be encrypted.")))
            }
        }
    }

    fn prefer_tls12(&self) -> bool {
        let v13 = matches!(&self.ctl, Stream::Tls(s) if s.get_ref().1.protocol_version() == Some(rustls::ProtocolVersion::TLSv1_3));
        v13 && !self.cfg.tls12.swap(true, Ordering::Relaxed)
    }

    /// "522 SSL connection failed; session reuse required"
    fn reuse_problem(&mut self, r: &Reply) -> Option<FsError> {
        let low = r.text().to_lowercase();
        if !(low.contains("reuse") || low.contains("resum") || r.code == 522) || self.tls.is_none() {
            return None;
        }
        self.broken = true;
        self.prefer_tls12().then(|| {
            self.cfg.log.note("The server insists on a reused TLS session. Connecting again with TLS 1.2, where that always works.");
            FsError::new(Kind::Network, "The server insists on a reused TLS session for data. HostForge connects again in a way that allows it.")
        })
    }

    async fn finish(&mut self) -> Result<()> {
        let r = self.reply().await?;
        if r.ok() {
            Ok(())
        } else {
            Err(self.reuse_problem(&r).unwrap_or_else(|| refused(&r)))
        }
    }

    async fn receive(&mut self, mut s: Stream, to: &mut dyn Sink) -> Result<()> {
        let mut buf = vec![0u8; 128 * 1024];
        let wait = Duration::from_secs(self.cfg.timeout);
        loop {
            match tokio::time::timeout(wait, s.read(&mut buf)).await {
                Err(_) => {
                    self.broken = true;
                    return Err(FsError::new(Kind::Network, "The server stopped sending."));
                }
                Ok(Ok(0)) => break,
                // Many servers close without the TLS goodbye. The server's
                // "226" and the file size decide whether everything arrived.
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Ok(Err(e)) => {
                    self.broken = true;
                    return Err(FsError::net(&e));
                }
                Ok(Ok(n)) => {
                    if let Err(e) = to.put(&buf[..n]).await {
                        self.broken = true;
                        return Err(e);
                    }
                }
            }
        }
        drop(s);
        self.finish().await
    }

    async fn transmit(&mut self, mut s: Stream, from: &mut dyn Source) -> Result<()> {
        let mut buf = vec![0u8; 128 * 1024];
        let wait = Duration::from_secs(self.cfg.timeout);
        loop {
            let n = match from.fill(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    self.broken = true;
                    return Err(e);
                }
            };
            if n == 0 {
                break;
            }
            let r = match tokio::time::timeout(wait, s.write_all(&buf[..n])).await {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => FsError::net(&e),
                Err(_) => FsError::new(Kind::Network, "The server stopped accepting data."),
            };
            // A full disk or a used-up quota is explained on the control connection.
            let said = tokio::time::timeout(Duration::from_secs(3), self.reply()).await.ok().and_then(|r| r.ok());
            self.broken = true;
            return Err(match said {
                Some(r) if !r.ok() => refused(&r),
                _ => r,
            });
        }
        let _ = tokio::time::timeout(wait, async {
            s.flush().await?;
            s.shutdown().await
        })
        .await;
        if let Stream::Tls(_) = s {
            // Reading to the end collects the session tickets for the next file.
            let mut rest = [0u8; 256];
            let _ = tokio::time::timeout(Duration::from_secs(5), async { while matches!(s.read(&mut rest).await, Ok(n) if n > 0) {} }).await;
        }
        drop(s);
        self.finish().await
    }

    // ---- Operations ----------------------------------------------------------

    async fn cwd(&mut self, p: &str) -> Result<()> {
        self.expect("CWD", p).await.map(|_| ()).map_err(|mut e| {
            if e.kind == Kind::Other {
                e.kind = Kind::NotFound;
            }
            e
        })
    }

    async fn do_list(&mut self, p: &str) -> Result<Vec<Entry>> {
        self.cwd(p).await?;
        if self.mlsd {
            match self.listing("MLSD").await {
                Ok(raw) => {
                    let mut out = Vec::new();
                    let mut bad = 0;
                    for l in raw.split(|b| *b == b'\n') {
                        let l = l.strip_suffix(b"\r").unwrap_or(l);
                        if l.is_empty() {
                            continue;
                        }
                        match listing::mlsd(&self.cfg.names.decode(l)) {
                            Some(e) => out.push(e),
                            None => bad += 1,
                        }
                    }
                    // `.` and `..` are expected among the lines left out.
                    if out.is_empty() && bad > 2 {
                        self.mlsd = false;
                    } else {
                        return Ok(self.clean(out));
                    }
                }
                Err(e) if e.kind == Kind::Unsupported && !self.broken => self.mlsd = false,
                Err(e) => return Err(e),
            }
        }
        let mut raw = Vec::new();
        if self.list_a {
            match self.listing("LIST -a").await {
                Ok(r) => raw = r,
                Err(e) if self.broken || e.transient() => return Err(e),
                Err(_) => self.list_a = false,
            }
            if raw.is_empty() {
                // Some servers take "-a" for a file name and list nothing.
                self.list_a = false;
            }
        }
        if raw.is_empty() {
            raw = match self.listing("LIST").await {
                Ok(r) => r,
                // An empty folder is an error for some servers.
                Err(e) if e.kind == Kind::NotFound || e.message.to_lowercase().contains("no files") => Vec::new(),
                Err(e) => return Err(e),
            };
        }
        let text: Vec<String> = raw.split(|b| *b == b'\n').map(|l| self.cfg.names.decode(l)).collect();
        let (mut out, bad) = listing::list(&text.join("\n"), crate::model::now() + 86_400);
        if bad > 0 {
            self.cfg.log.add(Dir::Error, format!("{bad} line(s) of the folder listing could not be understood."));
        }
        if out.is_empty() && bad > 1 {
            return Err(FsError::new(Kind::Unsupported, "The server sends its folder listing in a form HostForge does not know. The log shows the details."));
        }
        if !out.is_empty() && out.iter().all(|e| e.perms.is_none()) {
            // Such servers (Windows) have no permissions that could be changed.
            self.chmod = false;
        }
        self.learn_offset(p, &out).await?;
        let off = self.offset.unwrap_or(0);
        for e in &mut out {
            if e.mtime_step < 86_400 {
                e.mtime = e.mtime.map(|t| t - off);
            }
        }
        Ok(self.clean(out))
    }

    /// `LIST` shows the server's own time zone. `MDTM` answers in UTC, so one
    /// file tells the difference.
    async fn learn_offset(&mut self, dir: &str, list: &[Entry]) -> Result<()> {
        if self.offset.is_some() || !(self.has("MDTM") || self.feat.is_empty()) {
            return Ok(());
        }
        let Some(e) = list.iter().filter(|e| e.kind == FileKind::File && e.mtime_step <= 60).max_by_key(|e| e.mtime) else { return Ok(()) };
        let r = self.on_path("MDTM", &path::join(dir, &e.name)).await?;
        self.offset = Some(0);
        if r.code == 213 {
            if let (Some(utc), Some(shown)) = (super::time::parse_compact(r.text().trim()), e.mtime) {
                // Zones are multiples of a quarter hour; `LIST` cuts the seconds.
                let d = shown - (utc - utc.rem_euclid(60));
                if d.rem_euclid(900) == 0 && d.abs() <= 15 * 3600 {
                    self.offset = Some(d);
                }
            }
        }
        Ok(())
    }

    fn clean(&self, mut v: Vec<Entry>) -> Vec<Entry> {
        let before = v.len();
        v.retain(|e| path::listable(&e.name));
        if v.len() != before {
            self.cfg.log.add(Dir::Error, format!("{} name(s) with slashes or control characters were left out of the listing.", before - v.len()));
        }
        v
    }

    async fn listing(&mut self, verb: &str) -> Result<Vec<u8>> {
        let s = self.data(verb, None, 0).await?;
        let mut raw = Vec::new();
        self.receive(s, &mut raw).await?;
        Ok(raw)
    }

    async fn do_stat(&mut self, p: &str, follow: bool) -> Result<Option<Entry>> {
        if p == "/" {
            return Ok(Some(Entry { name: "/".into(), kind: FileKind::Dir, ..Default::default() }));
        }
        let name = path::name_of(p).to_string();
        if self.mlsd {
            let r = self.on_path("MLST", p).await?;
            if r.code == 250 {
                if let Some(mut e) = r.lines.iter().skip(1).find_map(|l| listing::mlsd(self.cfg.names.decode(l).trim_start())) {
                    e.name = name.clone();
                    if !(follow && e.is_link()) {
                        return Ok(Some(e));
                    }
                }
            } else if r.code == 550 && refused(&r).kind == Kind::NotFound {
                return Ok(None);
            } else if r.code < 500 {
                return Err(refused(&r));
            }
        }
        if !follow {
            // SIZE and CWD would silently follow a link: only the folder's
            // listing shows what the name itself is.
            return match self.do_list(&path::parent(p)).await {
                Ok(l) => Ok(l.into_iter().find(|e| e.name == name)),
                Err(e) if e.kind == Kind::NotFound => Ok(None),
                Err(e) => Err(e),
            };
        }
        if !self.no_size {
            let r = self.on_path("SIZE", p).await?;
            if r.code == 213 {
                let size = r.text().trim().parse().unwrap_or(0);
                let m = self.on_path("MDTM", p).await?;
                let mtime = if m.code == 213 { super::time::parse_compact(m.text().trim()) } else { None };
                return Ok(Some(Entry { hidden: name.starts_with('.'), name, size, mtime, mtime_step: 1, ..Default::default() }));
            }
            if (400..500).contains(&r.code) {
                return Err(refused(&r));
            }
            if r.unknown() {
                self.no_size = true;
            }
        }
        if self.on_path("CWD", p).await?.ok() {
            return Ok(Some(Entry { hidden: name.starts_with('.'), name, kind: FileKind::Dir, ..Default::default() }));
        }
        // The last word is the parent folder's listing.
        match self.do_list(&path::parent(p)).await {
            Ok(l) => Ok(l.into_iter().find(|e| e.name == name)),
            Err(e) if e.kind == Kind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn do_write(&mut self, p: &str, offset: u64, from: &mut dyn Source) -> Result<()> {
        if offset == 0 {
            let s = self.data("STOR", Some(p), 0).await?;
            return self.transmit(s, from).await;
        }
        // Appending is the most widely supported way to continue; the caller
        // has checked that the file is exactly `offset` long.
        match self.data("APPE", Some(p), 0).await {
            Ok(s) => self.transmit(s, from).await,
            Err(e) if !self.broken && !e.transient() => {
                let s = self.data("STOR", Some(p), offset).await?;
                self.transmit(s, from).await
            }
            Err(e) => Err(e),
        }
    }

    async fn do_rename(&mut self, a: &str, b: &str) -> Result<()> {
        let r = self.on_path("RNFR", a).await?;
        if r.code != 350 {
            return Err(refused(&r));
        }
        self.expect("RNTO", b).await.map(|_| ())
    }

    async fn do_mtime(&mut self, p: &str, t: i64) -> Result<()> {
        let ts = super::time::compact(t);
        if self.has("MFMT") {
            return self.expect(&format!("MFMT {ts}"), p).await.map(|_| ());
        }
        if self.mdtm_sets && self.has("MDTM") {
            // An older way that some servers offer.
            let r = self.on_path(&format!("MDTM {ts}"), p).await?;
            if r.ok() {
                return Ok(());
            }
            self.mdtm_sets = false;
        }
        Err(FsError::new(Kind::Unsupported, "This server does not let clients set file times."))
    }

    async fn do_chmod(&mut self, p: &str, mode: u32) -> Result<()> {
        let r = self.on_path(&format!("SITE CHMOD {mode:03o}"), p).await?;
        if r.unknown() {
            self.chmod = false;
        }
        if r.ok() && r.code != 202 {
            Ok(())
        } else {
            Err(refused(&r))
        }
    }

    async fn close_now(&mut self) {
        if !self.broken && !self.busy {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.send(b"QUIT")).await;
            let _ = tokio::time::timeout(Duration::from_secs(1), self.ctl.shutdown()).await;
        }
        self.broken = true;
    }
}

/// Runs one operation; a dropped future leaves `busy` set.
macro_rules! op {
    ($s:ident, $e:expr) => {
        Box::pin(async move {
            if $s.busy || $s.broken {
                return Err(FsError::lost());
            }
            $s.busy = true;
            let r = $e.await;
            $s.busy = false;
            r
        })
    };
}

impl RemoteFs for Ftp {
    fn caps(&self) -> Caps {
        Caps { chmod: self.chmod, set_mtime: self.has("MFMT"), resume_up: true, resume_down: true, encrypted: self.tls.is_some(), rename_replaces: false, sees_links: false }
    }
    fn home(&self) -> String {
        self.home.clone()
    }
    fn usable(&self) -> bool {
        !self.busy && !self.broken
    }
    fn list<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<Vec<Entry>>> {
        op!(self, self.do_list(p))
    }
    fn stat<'a>(&'a mut self, p: &'a str, follow: bool) -> Fut<'a, Result<Option<Entry>>> {
        op!(self, self.do_stat(p, follow))
    }
    fn read<'a>(&'a mut self, p: &'a str, offset: u64, to: &'a mut dyn Sink) -> Fut<'a, Result<()>> {
        op!(self, async {
            let s = self.data("RETR", Some(p), offset).await?;
            self.receive(s, to).await
        })
    }
    fn write<'a>(&'a mut self, p: &'a str, offset: u64, from: &'a mut dyn Source) -> Fut<'a, Result<()>> {
        op!(self, self.do_write(p, offset, from))
    }
    fn mkdir<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<()>> {
        op!(self, async { self.expect("MKD", p).await.map(|_| ()) })
    }
    fn rmdir<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<()>> {
        op!(self, async { self.expect("RMD", p).await.map(|_| ()) })
    }
    fn unlink<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<()>> {
        op!(self, async { self.expect("DELE", p).await.map(|_| ()) })
    }
    fn rename<'a>(&'a mut self, a: &'a str, b: &'a str) -> Fut<'a, Result<()>> {
        op!(self, self.do_rename(a, b))
    }
    fn chmod<'a>(&'a mut self, p: &'a str, mode: u32) -> Fut<'a, Result<()>> {
        op!(self, self.do_chmod(p, mode))
    }
    fn set_mtime<'a>(&'a mut self, p: &'a str, t: i64) -> Fut<'a, Result<()>> {
        op!(self, self.do_mtime(p, t))
    }
    fn ping<'a>(&'a mut self) -> Fut<'a, Result<()>> {
        op!(self, async { self.command("NOOP").await.map(|_| ()) })
    }
    fn close<'a>(&'a mut self) -> Fut<'a, ()> {
        Box::pin(self.close_now())
    }
}

/// Finds dead connections, and keeps routers from forgetting the control
/// connection while a big file moves.
fn keep_alive(t: &TcpStream) {
    let k = socket2::TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
    let _ = socket2::SockRef::from(t).set_tcp_keepalive(&k);
}

/// The text between the first quotes; `""` inside means one quote.
fn quoted(l: &[u8]) -> Option<Vec<u8>> {
    let start = l.iter().position(|b| *b == b'"')? + 1;
    let mut out = Vec::new();
    let mut i = start;
    while i < l.len() {
        if l[i] == b'"' {
            if l.get(i + 1) == Some(&b'"') {
                i += 1;
            } else {
                return Some(out);
            }
        }
        out.push(l[i]);
        i += 1;
    }
    None
}

fn epsv_port(t: &str) -> Option<u16> {
    let inner = t.rsplit_once('(')?.1.split(')').next()?;
    let d = inner.chars().next()?;
    inner.split(d).nth(3)?.parse().ok().filter(|p| *p > 0)
}

fn pasv_port(t: &str) -> Option<u16> {
    // With or without brackets: find six numbers in a row.
    let mut nums: Vec<u32> = Vec::new();
    for part in t.split(|c: char| !c.is_ascii_digit() && c != ',') {
        let n: Vec<u32> = part.split(',').filter_map(|x| x.parse().ok()).collect();
        if n.len() >= 6 {
            nums = n;
        }
    }
    let n = nums.get(4..6)?;
    let p = n[0].checked_mul(256)?.checked_add(n[1])?;
    (n[0] < 256 && n[1] < 256 && p > 0).then_some(p as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_parts() {
        assert_eq!(quoted(b"\"/a \"\"b\"\" c\" is current"), Some(b"/a \"b\" c".to_vec()));
        assert_eq!(quoted(b"no quotes"), None);
        assert_eq!(epsv_port("Entering Extended Passive Mode (|||50001|)"), Some(50001));
        assert_eq!(epsv_port("(!!!7!)"), Some(7));
        assert_eq!(epsv_port("nothing"), None);
        assert_eq!(pasv_port("Entering Passive Mode (10,0,0,5,195,81)."), Some(50001));
        assert_eq!(pasv_port("Entering Passive Mode 10,0,0,5,195,81"), Some(50001));
        assert_eq!(pasv_port("(1,2,3,4,999,1)"), None);
        assert_eq!(pasv_port(""), None);
    }

    #[test]
    fn refusals_are_explained() {
        let r = |code, t: &str| refused(&Reply { code, lines: vec![t.as_bytes().to_vec()] }).kind;
        assert_eq!(r(550, "x: No such file or directory"), Kind::NotFound);
        assert_eq!(r(550, "Permission denied."), Kind::Denied);
        assert_eq!(r(550, "File exists"), Kind::Exists);
        assert_eq!(r(550, "does not exist"), Kind::NotFound);
        assert_eq!(r(552, "Quota"), Kind::NoSpace);
        assert_eq!(r(421, "Too many"), Kind::Busy);
        assert_eq!(r(530, "Login incorrect"), Kind::Auth);
    }
}
