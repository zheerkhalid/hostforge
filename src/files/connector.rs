//! Opens connections to one site: the first one with questions to the user if
//! needed, the later ones (for transfers) quietly with what was learned.

use super::certs::{CertProblem, CertStore};
use super::encoding::Names;
use super::error::{FsError, Kind, Result};
use super::ftp::{Ftp, FtpConfig, OpenError, Security};
use super::log::{ConnLog, Dir};
use super::sftp::Sftp;
use super::types::RemoteFs;
use crate::known_hosts::KnownHosts;
use crate::model::Protocol;
use crate::ssh::{Answer, Asker, Connection, Event, Notify, Prompt, Remember, Target};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    Browse,
    Transfer,
}

pub struct Connector {
    /// Jump hosts first, the site itself last.
    chain: Vec<Target>,
    known: Arc<Mutex<KnownHosts>>,
    certs: Arc<Mutex<CertStore>>,
    system: Arc<dyn rustls::client::danger::ServerCertVerifier>,
    pub log: Arc<ConnLog>,
    names: Names,
    /// Passwords typed in this run, by what was asked. Only in memory.
    learned: Mutex<HashMap<String, Zeroizing<String>>>,
    /// One SSH connection carries everything (a one-time code signed it in, or
    /// the server allows only one).
    share: AtomicBool,
    base: Mutex<Option<Arc<Connection>>>,
    tls12: Arc<AtomicBool>,
    /// One sign-in at a time, so that a question is asked once.
    gate: tokio::sync::Mutex<()>,
    asker: Asker,
    events: Mutex<std::sync::mpsc::Receiver<Event>>,
    pub timeout: u64,
}

/// What a password question is remembered under.
fn key_of(p: &Prompt) -> Option<String> {
    match p {
        Prompt::Password { label, .. } => Some(format!("pw:{label}")),
        Prompt::Passphrase { key_name, .. } => Some(format!("pp:{key_name}")),
        Prompt::Username { label } => Some(format!("user:{label}")),
        _ => None,
    }
}

/// `ssh::connect` reports in words; the queue needs to know what kind it was.
pub fn classify(m: String) -> FsError {
    let l = m.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| l.contains(x));
    let kind = if has(&["changed", "not trusted", "trusted server keys"]) {
        Kind::Certificate
    } else if has(&["wrong user name", "refused the key", "cancelled", "does not accept", "no key is chosen", "none of the keys", "no ssh agent", "could not be read", "was not", "did not accept", "further sign-in", "no user name", "not a valid host"]) {
        Kind::Auth
    } else {
        Kind::Network
    };
    FsError::new(kind, m)
}

impl Connector {
    pub fn new(chain: Vec<Target>, known: Arc<Mutex<KnownHosts>>, certs: Arc<Mutex<CertStore>>, notify: Notify) -> std::result::Result<Arc<Connector>, String> {
        let system = super::certs::system_verifier(&super::certs::provider())?;
        Connector::with_verifier(chain, known, certs, notify, system)
    }

    pub fn with_verifier(chain: Vec<Target>, known: Arc<Mutex<KnownHosts>>, certs: Arc<Mutex<CertStore>>, notify: Notify, system: Arc<dyn rustls::client::danger::ServerCertVerifier>) -> std::result::Result<Arc<Connector>, String> {
        let site = chain.last().ok_or("Nothing to connect to.")?;
        let (tx, rx) = std::sync::mpsc::channel();
        Ok(Arc::new(Connector {
            names: Names::new(&site.host.files.encoding),
            chain,
            known,
            certs,
            system,
            log: Default::default(),
            learned: Default::default(),
            share: AtomicBool::new(false),
            base: Mutex::new(None),
            tls12: Default::default(),
            gate: Default::default(),
            asker: Asker::new(tx, notify),
            events: Mutex::new(rx),
            timeout: 60,
        }))
    }

    pub fn host(&self) -> &crate::model::Host {
        &self.chain.last().expect("never empty").host
    }

    /// Whether this connector was made from the same settings and secrets.
    pub fn same(&self, chain: &[Target]) -> bool {
        let net = |h: &crate::model::Host| (h.id.clone(), h.address.clone(), h.port, h.username.clone(), h.auth, h.key_id.clone(), h.keepalive, h.protocol, h.files.encoding.clone(), h.files.active, h.files.anonymous);
        // A password typed here and saved since is no change.
        let now = self.targets();
        self.chain.len() == chain.len() && self.chain.iter().zip(&now).zip(chain).all(|((a, n), b)| net(&a.host) == net(&b.host) && (a.password == b.password || n.password == b.password) && (a.key == b.key || n.key == b.key))
    }

    /// Uses a terminal's connection for browsing instead of signing in again.
    pub fn adopt(&self, c: Arc<Connection>) {
        let mut b = self.base.lock().unwrap();
        if b.as_ref().is_none_or(|x| x.is_closed()) {
            *b = Some(c);
        }
    }

    /// Questions and notices for the user. Answers pass through here, so that
    /// the next connection does not ask again.
    pub fn poll(self: &Arc<Self>) -> Vec<Event> {
        let rx = self.events.lock().unwrap();
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            let Event::Prompt(p, reply) = ev else {
                out.push(ev);
                continue;
            };
            let (tx, answer) = tokio::sync::oneshot::channel();
            let me = self.clone();
            let key = key_of(&p);
            if matches!(p, Prompt::Interactive { .. }) {
                self.share.store(true, Ordering::Relaxed);
            }
            crate::ssh::runtime().spawn(async move {
                if let Ok(a) = answer.await {
                    if let (Some(k), Answer::Secret { value, .. }) = (key, &a) {
                        me.learned.lock().unwrap().insert(k, value.clone());
                    }
                    let _ = reply.send(a);
                }
            });
            out.push(Event::Prompt(p, tx));
        }
        out
    }

    pub async fn open(&self, purpose: Purpose) -> Result<Box<dyn RemoteFs>> {
        let r = match self.host().protocol {
            Protocol::Ssh => self.open_sftp(purpose).await,
            _ => self.open_ftp().await.map(|f| Box::new(f) as Box<dyn RemoteFs>),
        };
        if let Err(e) = &r {
            self.log.add(Dir::Error, e.message.clone());
        }
        r
    }

    fn live_base(&self) -> Option<Arc<Connection>> {
        self.base.lock().unwrap().clone().filter(|c| !c.is_closed())
    }

    async fn open_sftp(&self, purpose: Purpose) -> Result<Box<dyn RemoteFs>> {
        let sub = |c: Arc<Connection>| Sftp::open(c, self.names.clone(), self.log.clone());
        if purpose == Purpose::Browse || self.share.load(Ordering::Relaxed) {
            if let Some(c) = self.live_base() {
                return Ok(Box::new(sub(c).await?));
            }
        }
        let _one = self.gate.lock().await;
        // Someone else may have signed in while we waited.
        if purpose == Purpose::Browse || self.share.load(Ordering::Relaxed) {
            if let Some(c) = self.live_base() {
                return Ok(Box::new(sub(c).await?));
            }
        }
        self.log.note(format!("Connecting to {}…", self.host().target()));
        match crate::ssh::connect(self.targets(), self.known.clone(), &self.asker).await {
            Ok(c) => {
                self.adopt(c.clone());
                drop(_one);
                self.log.note("Signed in.");
                Ok(Box::new(sub(c).await?))
            }
            Err(m) => {
                // A second sign-in is not possible: work over the first one.
                if let Some(c) = self.live_base() {
                    self.log.note("A further connection was refused. Transfers share the open one.");
                    self.share.store(true, Ordering::Relaxed);
                    return Ok(Box::new(sub(c).await?));
                }
                Err(classify(m))
            }
        }
    }

    /// The chain, with what the user typed earlier filled in.
    fn targets(&self) -> Vec<Target> {
        let l = self.learned.lock().unwrap();
        let mut chain = self.chain.clone();
        for t in &mut chain {
            if t.host.username.is_empty() {
                if let Some(u) = l.get(&format!("user:{}", t.host.address)) {
                    t.host.username = u.trim().to_string();
                }
            }
            if let Some(p) = l.get(&format!("pw:{}@{}", t.host.username, t.host.address)) {
                t.password = Some(p.clone());
            }
            if let Some(k) = &mut t.key {
                if let Some(p) = l.get(&format!("pp:{}", k.name)) {
                    k.passphrase = Some(p.to_string());
                }
            }
        }
        chain
    }

    async fn open_ftp(&self) -> Result<Ftp> {
        let _one = self.gate.lock().await;
        let t = self.targets().pop().expect("never empty");
        let h = &t.host;
        let mut user = h.username.clone();
        if h.files.anonymous {
            user.clear();
        } else if user.is_empty() {
            user = match self.asker.ask(Prompt::Username { label: h.address.clone() }).await {
                Some(Answer::Secret { value, .. }) if !value.trim().is_empty() => value.trim().to_string(),
                _ => return Err(FsError::new(Kind::Auth, "Sign-in cancelled.")),
            };
        }
        let label = format!("{user}@{}", h.address);
        let mut password = t.password.clone();
        let mut remember = false;
        let mut wrong = 0;
        loop {
            if password.is_none() && !h.files.anonymous {
                match self.asker.ask(Prompt::Password { label: label.clone(), retry: wrong > 0 }).await {
                    Some(Answer::Secret { value, remember: r }) => {
                        remember = r;
                        password = Some(value);
                    }
                    _ => return Err(FsError::new(Kind::Auth, "Sign-in cancelled.")),
                }
            }
            let pinned = {
                let c = self.certs.lock().unwrap();
                if h.protocol != Protocol::Ftp {
                    if let Some(e) = &c.load_error {
                        return Err(FsError::new(Kind::Certificate, e.clone()));
                    }
                }
                c.get(&h.address, h.port).map(|p| p.sha256.clone())
            };
            let cfg = FtpConfig {
                host: h.address.clone(),
                port: h.port,
                security: match h.protocol {
                    Protocol::Ftp => Security::Plain,
                    Protocol::FtpsImplicit => Security::Implicit,
                    _ => Security::Explicit,
                },
                user: user.clone(),
                password: password.clone().unwrap_or_default(),
                active: h.files.active,
                names: self.names.clone(),
                pinned,
                system: self.system.clone(),
                tls12: self.tls12.clone(),
                log: self.log.clone(),
                timeout: self.timeout,
            };
            match Ftp::connect(cfg).await {
                Ok(f) => {
                    if let (true, Some(p)) = (remember, password) {
                        self.asker.send(Event::Remember(Remember::Password { host_id: h.id.clone(), value: p }));
                    }
                    self.log.note("Signed in.");
                    return Ok(f);
                }
                Err(OpenError::Certificate(p)) => self.ask_certificate(&h.address, h.port, *p).await?,
                Err(OpenError::Fs(e)) if e.kind == Kind::Auth && !h.files.anonymous && wrong < 2 => {
                    wrong += 1;
                    password = None;
                }
                Err(OpenError::Fs(e)) => return Err(e),
            }
        }
    }

    async fn ask_certificate(&self, host: &str, port: u16, p: CertProblem) -> Result<()> {
        let changed = p.changed_from.is_some();
        let q = Prompt::Certificate { host: host.into(), port, problem: Box::new(p.clone()) };
        match self.asker.ask(q).await {
            Some(Answer::Yes) => {
                let mut c = self.certs.lock().unwrap();
                let r = if p.public {
                    // Windows vouches for the new one: no need to pin it.
                    match c.pins.iter().position(|x| x.host.eq_ignore_ascii_case(host) && x.port == port) {
                        Some(i) => c.remove(i),
                        None => Ok(()),
                    }
                } else {
                    c.trust(&p.info, host, port)
                };
                if let Err(e) = r {
                    self.asker.send(Event::Notice(e));
                }
                Ok(())
            }
            _ if changed => Err(FsError::new(Kind::Certificate, "Connection stopped: the server's certificate has CHANGED and was not accepted.")),
            _ => Err(FsError::new(Kind::Certificate, "Connection cancelled: the server's certificate was not trusted.")),
        }
    }
}
