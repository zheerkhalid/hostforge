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
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("hostforge-net").enable_all().build().expect("tokio runtime"))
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

type RemoteForwards = Arc<Mutex<HashMap<u32, (String, u16)>>>;

pub struct Client {
    host: String,
    port: u16,
    known: Arc<Mutex<KnownHosts>>,
    asker: Asker,
    rejected: Arc<Mutex<Option<String>>>,
    rforwards: RemoteForwards,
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
        let status = self.known.lock().map(|k| k.check(&self.host, self.port, &key)).unwrap_or(Status::Unknown);
        let changed = match status {
            Status::Trusted => return Ok(true),
            Status::Unknown => None,
            Status::Changed { stored } => Some(stored),
        };
        let was_changed = changed.is_some();
        let prompt = Prompt::HostKey { host: self.host.clone(), port: self.port, algorithm: known_hosts::algorithm(&key), fingerprint: known_hosts::fingerprint(&key), changed };
        match self.asker.ask(prompt).await {
            Some(Answer::Yes) => {
                if let Ok(mut k) = self.known.lock() {
                    let _ = k.add(&self.host, self.port, &key, was_changed);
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
        let Some((host, port)) = dest else {
            drop(reply);
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            if let Ok(Ok(mut tcp)) = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect((host.as_str(), port))).await {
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
        russh_sftp::client::SftpSession::new(ch.into_stream()).await.map_err(|e| format!("SFTP did not start: {e}"))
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
        let handler = Client { host: h.address.clone(), port: h.port, known: known.clone(), asker: asker.clone(), rejected: rejected.clone(), rforwards: rforwards.clone() };
        let cfg = config(h);
        let result = match &via {
            None => {
                asker.status(if total > 1 { format!("Connecting to jump host {label}…") } else { format!("Connecting to {label}…") });
                let tcp = tokio::time::timeout(Duration::from_secs(15), tokio::net::TcpStream::connect((h.address.as_str(), h.port)))
                    .await
                    .map_err(|_| format!("{}:{} did not answer within 15 seconds.", h.address, h.port))?
                    .map_err(|e| friendly_io(&e, &h.address, h.port))?;
                let _ = tcp.set_nodelay(true);
                tokio::time::timeout(Duration::from_secs(30), client::connect_stream(cfg, tcp, handler)).await
            }
            Some(prev) => {
                asker.status(format!("Connecting to {label} through {}…", prev.label));
                let ch = prev
                    .handle
                    .channel_open_direct_tcpip(h.address.clone(), h.port as u32, "127.0.0.1", 0)
                    .await
                    .map_err(|e| format!("The jump host {} could not reach {}:{} ({e}).", prev.label, h.address, h.port))?;
                tokio::time::timeout(Duration::from_secs(30), client::connect_stream(cfg, ch.into_stream(), handler)).await
            }
        };
        let mut handle = match result {
            Err(_) => return Err(format!("{label}: the SSH handshake took too long.")),
            Ok(Err(e)) => {
                if let Some(r) = rejected.lock().unwrap().take() {
                    return Err(r);
                }
                return Err(format!("{label}: SSH handshake failed ({e})."));
            }
            Ok(Ok(h)) => h,
        };
        asker.status(format!("Signing in to {label}…"));
        authenticate(&mut handle, &target, asker).await?;
        via = Some(Arc::new(Connection { handle, rforwards, label, _via: via.take() }));
    }
    via.ok_or_else(|| "Nothing to connect to.".into())
}

fn methods_allow(r: &russh::client::AuthResult, kind: MethodKind) -> bool {
    match r {
        russh::client::AuthResult::Failure { remaining_methods, .. } => remaining_methods.contains(&kind),
        _ => false,
    }
}

async fn authenticate(handle: &mut Handle<Client>, t: &Target, asker: &Asker) -> Result<(), String> {
    let h = &t.host;
    let user = h.username.clone();
    if user.is_empty() {
        return Err(format!("{}: no user name is set. Edit the host and fill in Username.", h.display_name()));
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
                let ok = if r.success() {
                    true
                } else if methods_allow(&r, MethodKind::KeyboardInteractive) {
                    keyboard_interactive(handle, &user, &pw, &label, asker).await?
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
            let r = handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(|e| format!("Sign-in failed: {e}"))?;
            if r.success() {
                if let (true, Some(p)) = (remember, passphrase) {
                    asker.send(Event::Remember(Remember::Passphrase { key_id: entry.id.clone(), value: p }));
                }
                Ok(())
            } else {
                Err(format!("{}: the server refused the key \"{}\". Add its public key to ~/.ssh/authorized_keys on the server.", h.display_name(), entry.name))
            }
        }
        AuthMethod::Agent => agent_auth(handle, &user, h).await,
    }
}

async fn keyboard_interactive(handle: &mut Handle<Client>, user: &str, password: &str, label: &str, asker: &Asker) -> Result<bool, String> {
    use russh::client::KeyboardInteractiveAuthResponse as R;
    let mut resp = handle.authenticate_keyboard_interactive_start(user.to_string(), None).await.map_err(|e| e.to_string())?;
    let mut used_password = false;
    for _ in 0..8 {
        match resp {
            R::Success => return Ok(true),
            R::Failure { .. } => return Ok(false),
            R::InfoRequest { instructions, prompts, .. } => {
                let answers: Vec<String> = if prompts.is_empty() {
                    vec![]
                } else if prompts.len() == 1 && !prompts[0].echo && prompts[0].prompt.to_lowercase().contains("password") && !used_password {
                    used_password = true;
                    vec![password.to_string()]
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

async fn try_agent<S>(handle: &mut Handle<Client>, user: &str, agent: &mut AgentClient<S>) -> Result<bool, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + russh::keys::agent::client::AgentStream,
{
    let ids = agent.request_identities().await.map_err(|e| e.to_string())?;
    for id in ids {
        let AgentIdentity::PublicKey { key, .. } = id else { continue };
        let hash = if key.algorithm().is_rsa() { handle.best_supported_rsa_hash().await.ok().flatten().flatten() } else { None };
        if let Ok(r) = handle.authenticate_publickey_with(user.to_string(), key, hash, agent).await {
            if r.success() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(windows)]
async fn agent_auth(handle: &mut Handle<Client>, user: &str, h: &Host) -> Result<(), String> {
    let mut found_agent = false;
    if let Ok(mut a) = AgentClient::connect_pageant().await {
        found_agent = true;
        if try_agent(handle, user, &mut a).await.unwrap_or(false) {
            return Ok(());
        }
    }
    if let Ok(mut a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        found_agent = true;
        if try_agent(handle, user, &mut a).await.unwrap_or(false) {
            return Ok(());
        }
    }
    if found_agent {
        Err(format!("{}: none of the keys in the SSH agent were accepted.", h.display_name()))
    } else {
        Err("No SSH agent is running. Start Pageant or the Windows \"OpenSSH Authentication Agent\" service, or use a key from the keychain.".into())
    }
}

#[cfg(not(windows))]
async fn agent_auth(_handle: &mut Handle<Client>, _user: &str, _h: &Host) -> Result<(), String> {
    Err("SSH agent support is Windows-only in HostForge.".into())
}

// ---------------------------------------------------------------------------
// Interactive shell sessions
// ---------------------------------------------------------------------------

pub enum Input {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close,
}

/// A running terminal session, owned by a tab.
pub struct Session {
    pub term: Arc<Mutex<Term>>,
    input: mpsc::UnboundedSender<Input>,
    pub events: std::sync::mpsc::Receiver<Event>,
    task: tokio::task::JoinHandle<()>,
    /// Set once the shell is open (from then on Close ends it cleanly).
    shell_open: Arc<AtomicBool>,
}

impl Session {
    pub fn send(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.input.send(Input::Data(bytes.into()));
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.input.send(Input::Resize { cols, rows });
    }
    pub fn close(&self) {
        let _ = self.input.send(Input::Close);
    }
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.input.send(Input::Close);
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
    let task = runtime().spawn(async move {
        let conn = match connect(spec.chain, known, &asker).await {
            Ok(c) => c,
            Err(e) => {
                asker.send(Event::Closed(Some(e)));
                return;
            }
        };
        let (rows, cols) = t2.lock().unwrap().size();
        let mut ch = match conn.open_shell(cols, rows).await {
            Ok(c) => c,
            Err(e) => {
                asker.send(Event::Closed(Some(e)));
                return;
            }
        };
        open_flag.store(true, Ordering::SeqCst);
        asker.send(Event::Connected(conn.clone()));
        if !spec.startup.trim().is_empty() {
            let mut cmd = spec.startup.trim().replace("\r\n", "\r").replace('\n', "\r");
            cmd.push('\r');
            let _ = ch.data(cmd.as_bytes()).await;
        }
        let mut exit_code = None;
        let reason = loop {
            tokio::select! {
                msg = ch.wait() => match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        let reply = {
                            let mut t = t2.lock().unwrap();
                            t.feed(&data);
                            t.take_responses()
                        };
                        if !reply.is_empty() {
                            let _ = ch.data(&reply[..]).await;
                        }
                        notify();
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit_code = Some(exit_status),
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => {
                        break if conn.is_closed() && exit_code.is_none() { Some("The connection was lost.".to_string()) } else { None };
                    }
                    _ => {}
                },
                input = irx.recv() => match input {
                    Some(Input::Data(d)) => {
                        if ch.data(&d[..]).await.is_err() {
                            break Some("The connection was lost.".into());
                        }
                    }
                    Some(Input::Resize { cols, rows }) => {
                        let _ = ch.window_change(cols as u32, rows as u32, 0, 0).await;
                    }
                    Some(Input::Close) | None => {
                        let _ = ch.close().await;
                        break None;
                    }
                },
            }
        };
        drop(conn);
        asker.send(Event::Closed(reason));
    });
    Session { term, input: itx, events: erx, task, shell_open }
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

/// A running forward. Dropping it stops it.
pub struct ForwardHandle {
    pub state: Arc<Mutex<FwdState>>,
    pub active: Arc<AtomicUsize>,
    pub total: Arc<AtomicU64>,
    pub events: Option<std::sync::mpsc::Receiver<Event>>,
    stop: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl ForwardHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.task.abort();
        *self.state.lock().unwrap() = FwdState::Stopped;
    }
    pub fn state(&self) -> FwdState {
        self.state.lock().unwrap().clone()
    }
}

impl Drop for ForwardHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run_forward(conn: Arc<Connection>, rule: Forward, state: Arc<Mutex<FwdState>>, active: Arc<AtomicUsize>, total: Arc<AtomicU64>, notify: Notify) {
    let set = |s: FwdState| {
        *state.lock().unwrap() = s;
        notify();
    };
    match rule.kind {
        ForwardKind::Local => {
            let listener = match tokio::net::TcpListener::bind((rule.bind_addr.as_str(), rule.bind_port)).await {
                Ok(l) => l,
                Err(e) => return set(FwdState::Failed(format!("Could not listen on {}:{}: {e}", rule.bind_addr, rule.bind_port))),
            };
            let port = listener.local_addr().map(|a| a.port()).unwrap_or(rule.bind_port);
            set(FwdState::Running(format!("Listening on {}:{port}", rule.bind_addr)));
            loop {
                let Ok((mut tcp, peer)) = listener.accept().await else { break };
                if conn.is_closed() {
                    break set(FwdState::Failed("The SSH connection closed.".into()));
                }
                let conn = conn.clone();
                let (dh, dp) = (rule.dest_host.clone(), rule.dest_port);
                let active = active.clone();
                total.fetch_add(1, Ordering::Relaxed);
                let notify = notify.clone();
                tokio::spawn(async move {
                    let ch = conn.handle.channel_open_direct_tcpip(dh, dp as u32, peer.ip().to_string(), peer.port() as u32).await;
                    if let Ok(ch) = ch {
                        active.fetch_add(1, Ordering::Relaxed);
                        notify();
                        let mut s = ch.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut s).await;
                        active.fetch_sub(1, Ordering::Relaxed);
                        notify();
                    }
                });
            }
        }
        ForwardKind::Remote => {
            let res = conn.handle.tcpip_forward(rule.bind_addr.clone(), rule.bind_port as u32).await;
            let port = match res {
                Ok(p) if p != 0 => p,
                Ok(_) => rule.bind_port as u32,
                Err(e) => return set(FwdState::Failed(format!("The server refused to listen on {}:{} ({e}). The server may need AllowTcpForwarding yes.", rule.bind_addr, rule.bind_port))),
            };
            conn.rforwards.lock().unwrap().insert(port, (rule.dest_host.clone(), rule.dest_port));
            if port != rule.bind_port as u32 {
                conn.rforwards.lock().unwrap().insert(rule.bind_port as u32, (rule.dest_host.clone(), rule.dest_port));
            }
            set(FwdState::Running(format!("Server listens on {}:{port}", rule.bind_addr)));
            while !conn.is_closed() {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            set(FwdState::Failed("The SSH connection closed.".into()));
        }
    }
}

/// Starts a rule on an existing connection (a terminal tab's).
pub fn forward_on(conn: Arc<Connection>, rule: Forward, notify: Notify) -> ForwardHandle {
    let state = Arc::new(Mutex::new(FwdState::Starting("Starting…".into())));
    let active = Arc::new(AtomicUsize::new(0));
    let total = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (s, a, t) = (state.clone(), active.clone(), total.clone());
    let task = runtime().spawn(run_forward(conn, rule, s, a, t, notify));
    ForwardHandle { state, active, total, events: None, stop, task }
}

/// Connects on its own and starts a rule (the Port forwarding page).
pub fn forward_standalone(chain: Vec<Target>, rule: Forward, known: Arc<Mutex<KnownHosts>>, notify: Notify) -> ForwardHandle {
    let state = Arc::new(Mutex::new(FwdState::Starting("Connecting…".into())));
    let active = Arc::new(AtomicUsize::new(0));
    let total = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (etx, erx) = std::sync::mpsc::channel();
    let asker = Asker::new(etx, notify.clone());
    let (s, a, t) = (state.clone(), active.clone(), total.clone());
    let task = runtime().spawn(async move {
        match connect(chain, known, &asker).await {
            Ok(conn) => {
                asker.send(Event::Connected(conn.clone()));
                run_forward(conn, rule, s, a, t, notify).await
            }
            Err(e) => {
                *s.lock().unwrap() = FwdState::Failed(e);
                notify();
            }
        }
    });
    ForwardHandle { state, active, total, events: Some(erx), stop, task }
}
