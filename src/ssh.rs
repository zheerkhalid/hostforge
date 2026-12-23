//! SSH connections (russh): authentication, host-key checks, jump hosts,
//! interactive shells, and port forwarding.
//!
//! Everything network-related runs on one background tokio runtime. The UI
//! talks to a running session through channels; questions that need the user
//! (an unknown host key, a missing password) arrive as [`Event::Prompt`] and
//! wait for an [`Answer`].

use crate::known_hosts::{self, KnownHosts, Status};
use crate::model::{AuthMethod, Forward, ForwardKind, Host};
use crate::term::Term;
use crate::vault::KeyEntry;
use russh::client::{self, Handle};
use russh::keys::agent::client::AgentClient;
use russh::keys::agent::AgentIdentity;
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, Disconnect, MethodKind};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

pub type Notify = Arc<dyn Fn() + Send + Sync>;

pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(4).thread_name("hostforge-net").enable_all().build().expect("tokio runtime"))
}

/// One hop of a connection: a saved host plus the secrets the UI already has.
#[derive(Clone)]
pub struct Target {
    pub host: Host,
    pub password: Option<Zeroizing<String>>,
    pub key: Option<KeyEntry>,
}

#[derive(Debug, Clone)]
pub enum Prompt {
    /// The server's key is not trusted yet (`changed` is None) or differs from the stored one.
    HostKey { host: String, port: u16, algorithm: String, fingerprint: String, changed: Option<Vec<(String, String)>> },
    /// The TLS certificate of an FTPS server is not trusted, or differs from the one trusted before.
    Certificate { host: String, port: u16, problem: Box<crate::files::certs::CertProblem> },
    /// The host has no user name saved.
    Username { label: String },
    Password { label: String, retry: bool },
    Passphrase { key_name: String, retry: bool },
    /// Keyboard-interactive prompts other than a plain password (one-time codes...).
    Interactive { label: String, instructions: String, prompts: Vec<(String, bool)> },
}

pub enum Answer {
    Yes,
    No,
    Secret { value: Zeroizing<String>, remember: bool },
    Many(Vec<Zeroizing<String>>),
}

pub enum Remember {
    Password { host_id: String, value: Zeroizing<String> },
    Passphrase { key_id: String, value: Zeroizing<String> },
}

pub enum Event {
    Status(String),
    Prompt(Prompt, oneshot::Sender<Answer>),
    /// A secret the user asked to save, sent only after it worked.
    Remember(Remember),
    /// Something the user should know that does not end the session.
    Notice(String),
    Connected(Arc<Connection>),
    /// The session ended. `None`: the remote shell exited normally.
    Closed(Option<String>),
}

#[derive(Clone)]
pub struct Asker {
    tx: std::sync::mpsc::Sender<Event>,
    notify: Notify,
}

impl Asker {
    pub fn new(tx: std::sync::mpsc::Sender<Event>, notify: Notify) -> Asker {
        Asker { tx, notify }
    }
    pub fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        (self.notify)();
    }
    pub fn status(&self, s: impl Into<String>) {
        self.send(Event::Status(s.into()));
    }
    pub async fn ask(&self, p: Prompt) -> Option<Answer> {
        let (tx, rx) = oneshot::channel();
        self.send(Event::Prompt(p, tx));
        rx.await.ok()
    }
}

/// Where connections to a remotely forwarded port go, with the rule's counters.
#[derive(Clone)]
struct RemoteDest {
    host: String,
    port: u16,
    ctx: ForwardCtx,
}

type RemoteForwards = Arc<Mutex<HashMap<u32, RemoteDest>>>;

pub struct Client {
    host: String,
    port: u16,
    known: Arc<Mutex<KnownHosts>>,
    asker: Asker,
    rejected: Arc<Mutex<Option<String>>>,
    rforwards: RemoteForwards,
    /// True while the user is looking at the host-key question (that time does
    /// not count towards the handshake timeout).
    asking: Arc<AtomicBool>,
}

fn server_key(k: &PublicKeyOrCertificate) -> PublicKey {
    match k {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
        PublicKeyOrCertificate::Certificate(c) => PublicKey::from(c.public_key().clone()),
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let key = server_key(server_public_key);
        if let Some(e) = self.known.lock().ok().and_then(|k| k.load_error.clone()) {
            *self.rejected.lock().unwrap() = Some(e);
            return Ok(false);
        }
        let status = self.known.lock().map(|k| k.check(&self.host, self.port, &key)).unwrap_or(Status::Unknown);
        let changed = match status {
            Status::Trusted => return Ok(true),
            Status::Unknown => None,
            Status::Changed { stored } => Some(stored),
        };
        let was_changed = changed.is_some();
        let prompt = Prompt::HostKey { host: self.host.clone(), port: self.port, algorithm: known_hosts::algorithm(&key), fingerprint: known_hosts::fingerprint(&key), changed };
        self.asking.store(true, Ordering::SeqCst);
        let answer = self.asker.ask(prompt).await;
        self.asking.store(false, Ordering::SeqCst);
        match answer {
            Some(Answer::Yes) => {
                let saved = self.known.lock().map_err(|_| "the list is not available".to_string()).and_then(|mut k| k.add(&self.host, self.port, &key, was_changed));
                if let Err(e) = saved {
                    self.asker.send(Event::Notice(format!("The key of {} is trusted for now, but could not be saved: {e}", self.host)));
                }
                Ok(true)
            }
            _ => {
                *self.rejected.lock().unwrap() = Some(if was_changed {
                    "Connection stopped: the server's host key has CHANGED and was not accepted.".into()
                } else {
                    "Connection cancelled: the server's host key was not trusted.".into()
                });
                Ok(false)
            }
        }
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let dest = self.rforwards.lock().unwrap().get(&connected_port).cloned();
        let Some(RemoteDest { host, port, ctx }) = dest else {
            drop(reply);
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            if let Ok(Ok(mut tcp)) = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect((host.as_str(), port))).await {
                let _count = ctx.count();
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
            }
        });
        Ok(())
    }
}

/// An authenticated SSH connection. Jump connections stay alive as long as it does.
pub struct Connection {
    pub handle: Handle<Client>,
    rforwards: RemoteForwards,
    pub label: String,
    _via: Option<Arc<Connection>>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Connection({})", self.label)
    }
}

impl Connection {
    pub async fn disconnect(&self) {
        let _ = self.handle.disconnect(Disconnect::ByApplication, "", "en").await;
    }

    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    pub async fn open_shell(&self, cols: u16, rows: u16) -> Result<Channel<client::Msg>, String> {
        let ch = self.handle.channel_open_session().await.map_err(|e| format!("Could not open a session: {e}"))?;
        ch.request_pty(true, "xterm-256color", cols as u32, rows as u32, 0, 0, &[]).await.map_err(|e| format!("Could not get a terminal: {e}"))?;
        ch.request_shell(true).await.map_err(|e| format!("Could not start the shell: {e}"))?;
        Ok(ch)
    }

    pub async fn exec(&self, command: &str) -> Result<(Vec<u8>, Option<u32>), String> {
        let mut ch = self.handle.channel_open_session().await.map_err(|e| e.to_string())?;
        ch.exec(true, command).await.map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        let mut code = None;
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => out.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok((out, code))
    }

    pub async fn sftp(&self) -> Result<russh_sftp::client::SftpSession, String> {
        let ch = self.handle.channel_open_session().await.map_err(|e| format!("Could not open a channel for SFTP: {e}"))?;
        ch.request_subsystem(true, "sftp").await.map_err(|e| format!("The server refused SFTP: {e}"))?;
        // The library's 10 seconds per request is too short for a slow uplink,
        // where half a megabyte of writes can be waiting in the queue.
        let cfg = russh_sftp::client::Config { request_timeout_secs: 60, ..Default::default() };
        russh_sftp::client::SftpSession::new_with_config(ch.into_stream(), cfg).await.map_err(|e| format!("SFTP did not start: {e}"))
    }
}

fn friendly_io(e: &std::io::Error, host: &str, port: u16) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => format!("{host}:{port} refused the connection. Is the SSH server running, and is the port right?"),
        TimedOut => format!("{host}:{port} did not answer in time."),
        _ if e.to_string().contains("11001") || e.to_string().to_lowercase().contains("no such host") => format!("The name \"{host}\" could not be found."),
        _ => format!("Could not reach {host}:{port}: {e}"),
    }
}

fn config(host: &Host) -> Arc<client::Config> {
    let mut c = client::Config { nodelay: true, inactivity_timeout: None, ..Default::default() };
    if host.keepalive > 0 {
        c.keepalive_interval = Some(Duration::from_secs(host.keepalive as u64));
        c.keepalive_max = 3;
    }
    Arc::new(c)
}

/// How long the SSH handshake may take, not counting the time the user needs
/// to compare a fingerprint. Milliseconds; changed only by tests.
pub static HANDSHAKE_TIMEOUT_MS: AtomicU64 = AtomicU64::new(30_000);

/// Runs a handshake with a timeout that pauses while `asking` is set.
async fn with_handshake_timeout<T>(fut: impl std::future::Future<Output = T>, asking: &AtomicBool) -> Option<T> {
    const STEP: Duration = Duration::from_millis(100);
    let limit = Duration::from_millis(HANDSHAKE_TIMEOUT_MS.load(Ordering::Relaxed));
    let mut used = Duration::ZERO;
    tokio::pin!(fut);
    loop {
        tokio::select! {
            r = &mut fut => return Some(r),
            _ = tokio::time::sleep(STEP) => {
                if !asking.load(Ordering::SeqCst) {
                    used += STEP;
                    if used >= limit {
                        return None;
                    }
                }
            }
        }
    }
}

/// Connects through every hop of `chain` (jump hosts first) and authenticates each.
pub async fn connect(chain: Vec<Target>, known: Arc<Mutex<KnownHosts>>, asker: &Asker) -> Result<Arc<Connection>, String> {
    let mut via: Option<Arc<Connection>> = None;
    let total = chain.len();
    for target in chain {
        let h = &target.host;
        let label = h.display_name();
        if !known_hosts::valid_host(&h.address) {
            return Err(format!("{label}: the address {:?} is not a valid host name or IP address.", h.address));
        }
        let rejected = Arc::new(Mutex::new(None));
        let rforwards: RemoteForwards = Arc::new(Mutex::new(HashMap::new()));
        let asking = Arc::new(AtomicBool::new(false));
        let handler = Client { host: h.address.clone(), port: h.port, known: known.clone(), asker: asker.clone(), rejected: rejected.clone(), rforwards: rforwards.clone(), asking: asking.clone() };
        let cfg = config(h);
        let result = match &via {
            None => {
                asker.status(if total > 1 { format!("Connecting to jump host {label}…") } else { format!("Connecting to {label}…") });
                let tcp = tokio::time::timeout(Duration::from_secs(15), tokio::net::TcpStream::connect((h.address.as_str(), h.port)))
                    .await
                    .map_err(|_| format!("{}:{} did not answer within 15 seconds.", h.address, h.port))?
                    .map_err(|e| friendly_io(&e, &h.address, h.port))?;
                let _ = tcp.set_nodelay(true);
                with_handshake_timeout(client::connect_stream(cfg, tcp, handler), &asking).await
            }
            Some(prev) => {
                asker.status(format!("Connecting to {label} through {}…", prev.label));
                let ch = tokio::time::timeout(Duration::from_secs(30), prev.handle.channel_open_direct_tcpip(h.address.clone(), h.port as u32, "127.0.0.1", 0))
                    .await
                    .map_err(|_| format!("The jump host {} got no answer from {}:{} within 30 seconds.", prev.label, h.address, h.port))?
                    .map_err(|e| format!("The jump host {} could not reach {}:{} ({e}).", prev.label, h.address, h.port))?;
                with_handshake_timeout(client::connect_stream(cfg, ch.into_stream(), handler), &asking).await
            }
        };
        let mut handle = match result {
            None => return Err(format!("{label}: the SSH handshake took too long.")),
            Some(Err(e)) => {
                if let Some(r) = rejected.lock().unwrap().take() {
                    return Err(r);
                }
                return Err(format!("{label}: SSH handshake failed ({e})."));
            }
            Some(Ok(h)) => h,
        };
        asker.status(format!("Signing in to {label}…"));
        authenticate(&mut handle, &target, asker).await?;
        via = Some(Arc::new(Connection { handle, rforwards, label, _via: via.take() }));
    }
    via.ok_or_else(|| "Nothing to connect to.".into())
}

/// After a first step (a key, the agent or a password) the server may want a
/// second one: `AuthenticationMethods publickey,keyboard-interactive`, as used
/// for one-time codes. Returns whether the user is signed in.
async fn second_step(handle: &mut Handle<Client>, user: &str, first: &russh::client::AuthResult, label: &str, asker: &Asker) -> Result<bool, String> {
    use russh::client::AuthResult as A;
    match first {
        A::Success => Ok(true),
        A::Failure { partial_success: false, .. } => Ok(false),
        A::Failure { .. } if methods_allow(first, MethodKind::KeyboardInteractive) => {
            asker.status("The server asks for a second step…");
            if keyboard_interactive(handle, user, None, label, asker).await? {
                Ok(true)
            } else {
                Err(format!("{label}: the first sign-in step worked, but the server did not accept the second one."))
            }
        }
        A::Failure { .. } if methods_allow(first, MethodKind::Password) => {
            for attempt in 0..3 {
                let Some(Answer::Secret { value, .. }) = asker.ask(Prompt::Password { label: label.to_string(), retry: attempt > 0 }).await else {
                    return Err("Sign-in cancelled.".into());
                };
                if handle.authenticate_password(user.to_string(), value.as_str()).await.map_err(|e| format!("Sign-in failed: {e}"))?.success() {
                    return Ok(true);
                }
            }
            Err(format!("{label}: the key was accepted, but the password was not."))
        }
        A::Failure { .. } => Err(format!("{label}: the server wants a further sign-in step that HostForge does not support.")),
    }
}

fn methods_allow(r: &russh::client::AuthResult, kind: MethodKind) -> bool {
    match r {
        russh::client::AuthResult::Failure { remaining_methods, .. } => remaining_methods.contains(&kind),
        _ => false,
    }
}

async fn authenticate(handle: &mut Handle<Client>, t: &Target, asker: &Asker) -> Result<(), String> {
    let h = &t.host;
    let mut user = h.username.clone();
    if user.is_empty() {
        user = match asker.ask(Prompt::Username { label: h.address.clone() }).await {
            Some(Answer::Secret { value, .. }) => value.trim().to_string(),
            _ => return Err("Sign-in cancelled.".into()),
        };
        if user.is_empty() {
            return Err(format!("{}: no user name was given.", h.display_name()));
        }
    }
    let label = format!("{}@{}", user, h.address);
    match h.auth {
        AuthMethod::Password => {
            let mut password = t.password.clone();
            let mut remember = false;
            for attempt in 0..3 {
                let pw = match password.take() {
                    Some(p) => p,
                    None => match asker.ask(Prompt::Password { label: label.clone(), retry: attempt > 0 }).await {
                        Some(Answer::Secret { value, remember: r }) => {
                            remember = r;
                            value
                        }
                        _ => return Err("Sign-in cancelled.".into()),
                    },
                };
                let r = handle.authenticate_password(user.clone(), pw.as_str()).await.map_err(|e| format!("Sign-in failed: {e}"))?;
                let ok = if second_step(handle, &user, &r, &label, asker).await? {
                    true
                } else if methods_allow(&r, MethodKind::KeyboardInteractive) {
                    keyboard_interactive(handle, &user, Some(&pw), &label, asker).await?
                } else {
                    if !methods_allow(&r, MethodKind::Password) && !methods_allow(&r, MethodKind::KeyboardInteractive) {
                        return Err(format!("{}: the server does not accept passwords. Use a key or the SSH agent.", h.display_name()));
                    }
                    false
                };
                if ok {
                    if remember {
                        asker.send(Event::Remember(Remember::Password { host_id: h.id.clone(), value: pw }));
                    }
                    return Ok(());
                }
            }
            Err(format!("{}: wrong user name or password.", h.display_name()))
        }
        AuthMethod::Key => {
            let entry = t.key.as_ref().ok_or_else(|| format!("{}: no key is chosen. Edit the host and pick a key from the keychain.", h.display_name()))?;
            let mut passphrase: Option<Zeroizing<String>> = None;
            let mut remember = false;
            let key = loop {
                match crate::keys::load(entry, passphrase.as_deref().map(|s| s.as_str())) {
                    Ok(k) => break k,
                    Err(e @ (crate::keys::ImportError::NeedsPassphrase | crate::keys::ImportError::WrongPassphrase)) => {
                        let retry = matches!(e, crate::keys::ImportError::WrongPassphrase);
                        match asker.ask(Prompt::Passphrase { key_name: entry.name.clone(), retry }).await {
                            Some(Answer::Secret { value, remember: r }) => {
                                passphrase = Some(value);
                                remember = r;
                            }
                            _ => return Err("Sign-in cancelled.".into()),
                        }
                    }
                    Err(crate::keys::ImportError::Other(e)) => return Err(format!("The key \"{}\" could not be read: {e}", entry.name)),
                }
            };
            let hash = if key.algorithm().is_rsa() { handle.best_supported_rsa_hash().await.ok().flatten().flatten() } else { None };
            let r = handle.authenticate_publickey(user.clone(), PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(|e| format!("Sign-in failed: {e}"))?;
            if second_step(handle, &user, &r, &label, asker).await? {
                if let (true, Some(p)) = (remember, passphrase) {
                    asker.send(Event::Remember(Remember::Passphrase { key_id: entry.id.clone(), value: p }));
                }
                Ok(())
            } else {
                Err(format!("{}: the server refused the key \"{}\". Add its public key to ~/.ssh/authorized_keys on the server.", h.display_name(), entry.name))
            }
        }
        AuthMethod::Agent => agent_auth(handle, &user, h, &label, asker).await,
    }
}

/// Whether a keyboard-interactive question wants the account's password (and
/// not a "one-time password", which must never be answered with the saved one).
fn asks_for_password(prompt: &str) -> bool {
    let p = prompt.to_lowercase();
    p.contains("password") && !["one-time", "one time", "onetime", "otp", "oath", "code", "token", "new password"].iter().any(|w| p.contains(w))
}

async fn keyboard_interactive(handle: &mut Handle<Client>, user: &str, password: Option<&str>, label: &str, asker: &Asker) -> Result<bool, String> {
    use russh::client::KeyboardInteractiveAuthResponse as R;
    let mut resp = handle.authenticate_keyboard_interactive_start(user.to_string(), None).await.map_err(|e| e.to_string())?;
    let mut password = password;
    for _ in 0..8 {
        match resp {
            R::Success => return Ok(true),
            R::Failure { .. } => return Ok(false),
            R::InfoRequest { instructions, prompts, .. } => {
                let answers: Vec<String> = if prompts.is_empty() {
                    vec![]
                } else if let Some(pw) = password.take_if(|_| prompts.len() == 1 && !prompts[0].echo && asks_for_password(&prompts[0].prompt)) {
                    vec![pw.to_string()]
                } else {
                    let p = Prompt::Interactive { label: label.to_string(), instructions, prompts: prompts.iter().map(|p| (p.prompt.clone(), p.echo)).collect() };
                    match asker.ask(p).await {
                        Some(Answer::Many(v)) => v.iter().map(|s| s.to_string()).collect(),
                        Some(Answer::Secret { value, .. }) => vec![value.to_string()],
                        _ => return Err("Sign-in cancelled.".into()),
                    }
                };
                resp = handle.authenticate_keyboard_interactive_respond(answers).await.map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(false)
}

async fn try_agent<S>(handle: &mut Handle<Client>, user: &str, agent: &mut AgentClient<S>) -> Result<Option<russh::client::AuthResult>, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + russh::keys::agent::client::AgentStream,
{
    let ids = agent.request_identities().await.map_err(|e| e.to_string())?;
    for id in ids {
        let AgentIdentity::PublicKey { key, .. } = id else { continue };
        let hash = if key.algorithm().is_rsa() { handle.best_supported_rsa_hash().await.ok().flatten().flatten() } else { None };
        if let Ok(r) = handle.authenticate_publickey_with(user.to_string(), key, hash, agent).await {
            if r.success() || matches!(r, russh::client::AuthResult::Failure { partial_success: true, .. }) {
                return Ok(Some(r));
            }
        }
    }
    Ok(None)
}

#[cfg(windows)]
async fn agent_auth(handle: &mut Handle<Client>, user: &str, h: &Host, label: &str, asker: &Asker) -> Result<(), String> {
    let mut found_agent = false;
    if let Ok(mut a) = AgentClient::connect_pageant().await {
        found_agent = true;
        if let Ok(Some(r)) = try_agent(handle, user, &mut a).await {
            if second_step(handle, user, &r, label, asker).await? {
                return Ok(());
            }
        }
    }
    if let Ok(mut a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        found_agent = true;
        if let Ok(Some(r)) = try_agent(handle, user, &mut a).await {
            if second_step(handle, user, &r, label, asker).await? {
                return Ok(());
            }
        }
    }
    if found_agent {
        Err(format!("{}: none of the keys in the SSH agent were accepted.", h.display_name()))
    } else {
        Err("No SSH agent is running. Start Pageant or the Windows \"OpenSSH Authentication Agent\" service, or use a key from the keychain.".into())
    }
}

#[cfg(not(windows))]
async fn agent_auth(_handle: &mut Handle<Client>, _user: &str, _h: &Host, _label: &str, _asker: &Asker) -> Result<(), String> {
    Err("SSH agent support is Windows-only in HostForge.".into())
}

// ---------------------------------------------------------------------------
// Interactive shell sessions
// ---------------------------------------------------------------------------

pub enum Input {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

/// A running terminal session, owned by a tab.
pub struct Session {
    pub term: Arc<Mutex<Term>>,
    input: mpsc::UnboundedSender<Input>,
    pub events: std::sync::mpsc::Receiver<Event>,
    task: tokio::task::JoinHandle<()>,
    /// Set once the shell is open (from then on closing ends it cleanly).
    shell_open: Arc<AtomicBool>,
    closer: Arc<tokio::sync::Notify>,
}

impl Session {
    pub fn send(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.input.send(Input::Data(bytes.into()));
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.input.send(Input::Resize { cols, rows });
    }
    pub fn close(&self) {
        // Its own signal, not a message behind input the server may never take.
        self.closer.notify_one();
    }
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
        // Still connecting or signing in (perhaps to a server that stalls, or
        // waiting on a prompt): nothing reads the input yet, so stop the task.
        if !self.shell_open.load(Ordering::SeqCst) {
            self.task.abort();
        }
    }
}

pub struct ShellSpec {
    pub chain: Vec<Target>,
    pub startup: String,
}

/// Starts connecting and, once signed in, opens a shell that feeds `term`.
pub fn start_shell(spec: ShellSpec, known: Arc<Mutex<KnownHosts>>, term: Arc<Mutex<Term>>, notify: Notify) -> Session {
    let (etx, erx) = std::sync::mpsc::channel();
    let (itx, mut irx) = mpsc::unbounded_channel::<Input>();
    let asker = Asker::new(etx, notify.clone());
    let t2 = term.clone();
    let shell_open = Arc::new(AtomicBool::new(false));
    let open_flag = shell_open.clone();
    let closer = Arc::new(tokio::sync::Notify::new());
    let closed = closer.clone();
    let replies = itx.clone();
    let task = runtime().spawn(async move {
        let conn = match connect(spec.chain, known, &asker).await {
            Ok(c) => c,
            Err(e) => {
                asker.send(Event::Closed(Some(e)));
                return;
            }
        };
        let (rows, cols) = t2.lock().unwrap().size();
        let ch = match conn.open_shell(cols, rows).await {
            Ok(c) => c,
            Err(e) => {
                asker.send(Event::Closed(Some(e)));
                return;
            }
        };
        open_flag.store(true, Ordering::SeqCst);
        asker.send(Event::Connected(conn.clone()));
        let (mut output, input) = ch.split();
        let input = Arc::new(input);
        let startup = spec.startup.trim().replace("\r\n", "\r").replace('\n', "\r");
        // Input has a task of its own. If one task did both, it could wait for
        // the server to take more input while the server waits for its output
        // to be read, and a big paste would freeze the session for good.
        let writer = {
            let input = input.clone();
            tokio::spawn(async move {
                if !startup.is_empty() && input.data(format!("{startup}\r").as_bytes()).await.is_err() {
                    return;
                }
                while let Some(msg) = irx.recv().await {
                    let ok = match msg {
                        Input::Data(d) => input.data(&d[..]).await.is_ok(),
                        Input::Resize { cols, rows } => input.window_change(cols as u32, rows as u32, 0, 0).await.is_ok(),
                    };
                    if !ok {
                        return; // the connection is gone; the reader reports it
                    }
                }
            })
        };
        let mut exit_code = None;
        let mut answered = 0;
        let reason = loop {
            tokio::select! {
                msg = output.wait() => match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        let reply = {
                            let mut t = t2.lock().unwrap();
                            t.feed(&data);
                            t.take_responses()
                        };
                        if !reply.is_empty() {
                            let _ = replies.send(Input::Data(reply));
                        }
                        notify();
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit_code = Some(exit_status),
                    // The answers to the two requests of `open_shell`: terminal, then shell.
                    Some(ChannelMsg::Success) => answered += 1,
                    Some(ChannelMsg::Failure) => {
                        answered += 1;
                        if answered == 2 {
                            break Some("The server does not allow a shell for this account. Its files may still work, and so may port forwarding.".to_string());
                        }
                    }
                    Some(ChannelMsg::Close) => {
                        break if conn.is_closed() && exit_code.is_none() { Some("The connection was lost.".to_string()) } else { None };
                    }
                    // No Close message: the connection itself went away.
                    None => break if exit_code.is_none() { Some("The connection was lost.".to_string()) } else { None },
                    _ => {}
                },
                _ = closed.notified() => {
                    writer.abort();
                    let _ = tokio::time::timeout(Duration::from_secs(2), input.close()).await;
                    break None;
                }
            }
        };
        writer.abort();
        drop(conn);
        asker.send(Event::Closed(reason));
    });
    Session { term, input: itx, events: erx, task, shell_open, closer }
}

// ---------------------------------------------------------------------------
// Port forwarding
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum FwdState {
    Starting(String),
    Running(String),
    Failed(String),
    Stopped,
}

/// What a running rule shares with the window.
#[derive(Clone)]
struct ForwardCtx {
    state: Arc<Mutex<FwdState>>,
    active: Arc<AtomicUsize>,
    total: Arc<AtomicU64>,
    notify: Notify,
}

/// Counts one open connection until it is dropped.
struct OpenCount(ForwardCtx);

impl Drop for OpenCount {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
        (self.0.notify)();
    }
}

impl ForwardCtx {
    fn new(state: &str, notify: Notify) -> ForwardCtx {
        ForwardCtx { state: Arc::new(Mutex::new(FwdState::Starting(state.into()))), active: Default::default(), total: Default::default(), notify }
    }
    fn set(&self, s: FwdState) {
        let mut st = self.state.lock().unwrap();
        // Once the user stopped the rule, nothing else may change what is shown.
        if *st != FwdState::Stopped {
            *st = s;
        }
        drop(st);
        (self.notify)();
    }
    fn count(&self) -> OpenCount {
        self.total.fetch_add(1, Ordering::Relaxed);
        self.active.fetch_add(1, Ordering::Relaxed);
        (self.notify)();
        OpenCount(self.clone())
    }
}

/// A running forward. Dropping it stops it.
pub struct ForwardHandle {
    pub rule_id: String,
    pub state: Arc<Mutex<FwdState>>,
    pub active: Arc<AtomicUsize>,
    pub total: Arc<AtomicU64>,
    pub events: Option<std::sync::mpsc::Receiver<Event>>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl ForwardHandle {
    /// Stops listening, ends the tunnel's open connections and, for a remote
    /// rule, tells the server to stop listening too.
    pub fn stop(&self) {
        *self.state.lock().unwrap() = FwdState::Stopped;
        let _ = self.stop.send(true);
    }
    pub fn state(&self) -> FwdState {
        self.state.lock().unwrap().clone()
    }
}

impl Drop for ForwardHandle {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

type Stopped = tokio::sync::watch::Receiver<bool>;

/// Waits until the rule is stopped (or its handle is dropped).
async fn stopped(rx: &mut Stopped) {
    let _ = rx.wait_for(|s| *s).await;
}

async fn closed(conn: &Connection) {
    while !conn.is_closed() {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

const CONNECTION_CLOSED: &str = "The SSH connection closed.";

async fn run_forward(conn: Arc<Connection>, rule: Forward, ctx: ForwardCtx, mut stop: Stopped) {
    match rule.kind {
        ForwardKind::Local | ForwardKind::Dynamic => {
            let listener = match tokio::net::TcpListener::bind((rule.bind_addr.as_str(), rule.bind_port)).await {
                Ok(l) => l,
                Err(e) => return ctx.set(FwdState::Failed(format!("Could not listen on {}:{}: {e}", rule.bind_addr, rule.bind_port))),
            };
            let port = listener.local_addr().map(|a| a.port()).unwrap_or(rule.bind_port);
            let what = if rule.kind == ForwardKind::Dynamic { "SOCKS5 proxy on" } else { "Listening on" };
            ctx.set(FwdState::Running(format!("{what} {}:{port}", rule.bind_addr)));
            // Dropped together with this task, which ends the open connections.
            let mut open = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = stopped(&mut stop) => return,
                    _ = closed(&conn) => return ctx.set(FwdState::Failed(CONNECTION_CLOSED.into())),
                    Some(_) = open.join_next() => {}
                    r = listener.accept() => match r {
                        Ok((tcp, peer)) => {
                            let (conn, rule, ctx) = (conn.clone(), rule.clone(), ctx.clone());
                            open.spawn(async move { tunnel(&conn, &rule, tcp, peer, &ctx).await });
                        }
                        // One client that vanished before it was accepted; the listener is fine.
                        Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                    },
                }
            }
        }
        ForwardKind::Remote => {
            let res = tokio::select! {
                _ = stopped(&mut stop) => return,
                r = conn.handle.tcpip_forward(rule.bind_addr.clone(), rule.bind_port as u32) => r,
            };
            let port = match res {
                Ok(p) if p != 0 => p,
                Ok(_) => rule.bind_port as u32,
                Err(e) => return ctx.set(FwdState::Failed(format!("The server refused to listen on {}:{} ({e}). The server may need AllowTcpForwarding yes.", rule.bind_addr, rule.bind_port))),
            };
            let ports = [port, rule.bind_port as u32];
            for p in ports {
                conn.rforwards.lock().unwrap().insert(p, RemoteDest { host: rule.dest_host.clone(), port: rule.dest_port, ctx: ctx.clone() });
            }
            ctx.set(FwdState::Running(format!("Server listens on {}:{port}", rule.bind_addr)));
            tokio::select! {
                _ = closed(&conn) => return ctx.set(FwdState::Failed(CONNECTION_CLOSED.into())),
                _ = stopped(&mut stop) => {}
            }
            for p in ports {
                conn.rforwards.lock().unwrap().remove(&p);
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.handle.cancel_tcpip_forward(rule.bind_addr.clone(), port)).await;
        }
    }
}

/// Carries one accepted connection of a local or dynamic rule.
async fn tunnel(conn: &Connection, rule: &Forward, mut tcp: tokio::net::TcpStream, peer: std::net::SocketAddr, ctx: &ForwardCtx) {
    let socks = rule.kind == ForwardKind::Dynamic;
    let (host, port) = if socks {
        match tokio::time::timeout(Duration::from_secs(15), crate::socks::accept(&mut tcp)).await {
            Ok(Ok(dest)) => dest,
            _ => return,
        }
    } else {
        (rule.dest_host.clone(), rule.dest_port)
    };
    let opened = conn.handle.channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32).await;
    if socks && crate::socks::reply(&mut tcp, opened.is_ok()).await.is_err() {
        return;
    }
    if let Ok(ch) = opened {
        let _count = ctx.count();
        let mut s = ch.into_stream();
        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut s).await;
    }
}

/// Starts a rule on an existing connection (a terminal tab's).
pub fn forward_on(conn: Arc<Connection>, rule: Forward, notify: Notify) -> ForwardHandle {
    let ctx = ForwardCtx::new("Starting…", notify);
    let (stop, rx) = tokio::sync::watch::channel(false);
    let handle = ForwardHandle { rule_id: rule.id.clone(), state: ctx.state.clone(), active: ctx.active.clone(), total: ctx.total.clone(), events: None, stop };
    runtime().spawn(run_forward(conn, rule, ctx, rx));
    handle
}

/// Connects on its own and starts a rule (the Port forwarding page).
pub fn forward_standalone(chain: Vec<Target>, rule: Forward, known: Arc<Mutex<KnownHosts>>, notify: Notify) -> ForwardHandle {
    let ctx = ForwardCtx::new("Connecting…", notify.clone());
    let (stop, mut rx) = tokio::sync::watch::channel(false);
    let (etx, erx) = std::sync::mpsc::channel();
    let handle = ForwardHandle { rule_id: rule.id.clone(), state: ctx.state.clone(), active: ctx.active.clone(), total: ctx.total.clone(), events: Some(erx), stop };
    let asker = Asker::new(etx, notify);
    runtime().spawn(async move {
        let conn = tokio::select! {
            _ = stopped(&mut rx) => return,
            c = connect(chain, known, &asker) => c,
        };
        match conn {
            Ok(conn) => run_forward(conn, rule, ctx, rx).await,
            Err(e) => ctx.set(FwdState::Failed(e)),
        }
    });
    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_password_never_answers_a_one_time_code() {
        for p in ["Password: ", "me@host's password:", "Password for me:"] {
            assert!(asks_for_password(p), "{p}");
        }
        for p in ["One-time password (OATH) for `me': ", "Verification code: ", "OTP password:", "Enter token password", "New password: "] {
            assert!(!asks_for_password(p), "{p}");
        }
    }
}
