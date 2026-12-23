//! The connection behind the server's side of a Files view. It lives in a task
//! of its own: the window sends commands and picks up results, and never waits.

use super::connector::{Connector, Purpose};
use super::error::{FsError, Kind, Result};
use super::types::{Caps, Entry, RemoteFs};
use crate::ssh::{runtime, Notify};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// Empty path: the folder the server starts in. `soft`: if it is gone, show
    /// the nearest one above that still exists.
    List { path: String, soft: bool },
    Mkdir(String),
    NewFile(String),
    Rename(String, String),
    /// Follows a link to see where it leads.
    Stat(String),
    /// Give up what is running.
    Stop,
    Reconnect,
}

pub enum Reply {
    Connecting,
    Ready { caps: Caps, home: String },
    Listed { path: String, entries: Vec<Entry>, asked: String },
    ListFailed { path: String, error: FsError },
    /// A change was made; the folder that shows it.
    Changed { folder: String, select: Option<String> },
    Failed(FsError),
    Stat(String, Option<Entry>),
    Lost(FsError),
}

pub struct Browser {
    tx: mpsc::UnboundedSender<Cmd>,
    rx: Mutex<std::sync::mpsc::Receiver<Reply>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Browser {
    pub fn start(conn: Arc<Connector>, keepalive: u32, notify: Notify) -> Browser {
        let (tx, crx) = mpsc::unbounded_channel();
        let (rtx, rx) = std::sync::mpsc::channel();
        let out = Out { tx: rtx, notify };
        let task = runtime().spawn(run(conn, keepalive, crx, out));
        Browser { tx, rx: Mutex::new(rx), task }
    }
    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
    pub fn poll(&self) -> Vec<Reply> {
        self.rx.lock().unwrap().try_iter().collect()
    }
}

struct Out {
    tx: std::sync::mpsc::Sender<Reply>,
    notify: Notify,
}
impl Out {
    fn send(&self, r: Reply) {
        let _ = self.tx.send(r);
        (self.notify)();
    }
}

async fn run(conn: Arc<Connector>, keepalive: u32, mut rx: mpsc::UnboundedReceiver<Cmd>, out: Out) {
    let mut fs: Option<Box<dyn RemoteFs>> = None;
    let mut waiting = std::collections::VecDeque::new();
    let idle = Duration::from_secs(if keepalive == 0 { u32::MAX as u64 } else { keepalive.max(10) as u64 });
    // Sign in at once.
    waiting.push_back(Cmd::Reconnect);
    loop {
        let cmd = match waiting.pop_front() {
            Some(c) => c,
            None => tokio::select! {
                c = rx.recv() => match c {
                    Some(c) => c,
                    None => return,
                },
                _ = tokio::time::sleep(idle) => {
                    if let Some(f) = &mut fs {
                        // A lost connection is opened again when it is needed.
                        if f.ping().await.is_err() || !f.usable() {
                            fs = None;
                        }
                    }
                    continue;
                }
            },
        };
        if cmd == Cmd::Stop {
            continue;
        }
        if cmd == Cmd::Reconnect {
            if let Some(mut f) = fs.take() {
                f.close().await;
            }
        }
        // While this runs, a newer listing or "Stop" ends it.
        let work = async {
            for again in [true, false] {
                let fresh = fs.as_ref().is_none_or(|f| !f.usable());
                if fresh {
                    fs = None;
                    out.send(Reply::Connecting);
                    match conn.open(Purpose::Browse).await {
                        Ok(f) => {
                            out.send(Reply::Ready { caps: f.caps(), home: f.home() });
                            fs = Some(f);
                        }
                        Err(e) => {
                            out.send(Reply::Lost(e));
                            return;
                        }
                    }
                }
                let f = fs.as_mut().expect("just opened");
                match act(f.as_mut(), &cmd).await {
                    Ok(None) => return,
                    Ok(Some(r)) => return out.send(r),
                    // The server had closed the idle connection.
                    Err(e) if again && !fresh && (e.transient() || !f.usable()) => fs = None,
                    Err(error) => {
                        return out.send(match &cmd {
                            Cmd::List { path, .. } => Reply::ListFailed { path: path.clone(), error },
                            _ => Reply::Failed(error),
                        })
                    }
                }
            }
        };
        tokio::pin!(work);
        let stopped = loop {
            tokio::select! {
                _ = &mut work => break false,
                c = rx.recv() => match c {
                    None => return,
                    Some(Cmd::Stop) => break true,
                    Some(c) => {
                        let replace = matches!((&cmd, &c), (Cmd::List { .. }, Cmd::List { .. }) | (_, Cmd::Reconnect));
                        waiting.push_back(c);
                        if replace {
                            break true;
                        }
                    }
                },
            }
        };
        if stopped {
            if let Cmd::List { path, .. } = &cmd {
                if waiting.is_empty() {
                    out.send(Reply::ListFailed { path: path.clone(), error: FsError::cancelled() });
                }
            }
        }
    }
}

async fn act(fs: &mut dyn RemoteFs, cmd: &Cmd) -> Result<Option<Reply>> {
    use super::path::{name_of, parent};
    let changed = |p: &str| Ok(Some(Reply::Changed { folder: parent(p), select: Some(name_of(p).to_string()) }));
    match cmd {
        Cmd::List { path, soft } => {
            let asked = path.clone();
            let mut at = if path.is_empty() || path == "~" { fs.home() } else { path.clone() };
            loop {
                match fs.list(&at).await {
                    Ok(entries) => return Ok(Some(Reply::Listed { path: at, entries, asked })),
                    Err(e) if *soft && at != "/" && fs.usable() && !e.transient() && e.kind != Kind::Cancelled => at = parent(&at),
                    Err(e) => return Err(e),
                }
            }
        }
        Cmd::Mkdir(p) => {
            fs.mkdir(p).await?;
            changed(p)
        }
        Cmd::NewFile(p) => {
            if fs.stat(p, false).await?.is_some() {
                return Err(FsError::new(Kind::Exists, format!("{} already exists.", name_of(p))));
            }
            fs.write(p, 0, &mut std::io::Cursor::new(Vec::new())).await?;
            changed(p)
        }
        Cmd::Rename(a, b) => {
            // Many servers would replace the other file without a word.
            if let Some(there) = fs.stat(b, false).await? {
                // `a` → `A` on a server that takes both for the same file is fine.
                let same = a.to_lowercase() == b.to_lowercase() && fs.stat(a, false).await?.is_some_and(|x| (x.size, x.mtime, x.kind) == (there.size, there.mtime, there.kind));
                if !same {
                    return Err(FsError::new(Kind::Exists, format!("{} already exists.", name_of(b))));
                }
            }
            fs.rename(a, b).await?;
            changed(b)
        }
        Cmd::Stat(p) => {
            let e = fs.stat(p, true).await?;
            Ok(Some(Reply::Stat(p.clone(), e)))
        }
        Cmd::Stop | Cmd::Reconnect => Ok(None),
    }
}
