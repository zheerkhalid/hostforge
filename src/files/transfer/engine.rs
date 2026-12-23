//! Runs the queue: several transfers at once, a limit per site, retries with
//! growing pauses, questions about existing files, and a copy on disk so that
//! a restart does not lose the list.

use super::job::{Job, NewJob, Rule, Stamp};
use super::limiter::Limiter;
use super::run::{clean_up, run, Ctx, End, Meter};
use crate::files::connector::{Connector, Purpose};
use crate::files::error::{FsError, Kind, Result};
use crate::files::ops::{self, Found, Outcome, Progress, Tree};
use crate::files::path::{parent, Masks};
use crate::files::types::{Entry, Fut, RemoteFs, Sink};
use crate::ssh::{runtime, Notify};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Tries of one file before it goes to the failed list.
const MAX_ATTEMPTS: u32 = 7;
/// Failed connection attempts in a row before the site waits for the user.
const MAX_SITE_FAILS: u32 = 10;
const KEEP_DONE: usize = 2000;
/// How long an unused connection stays open for the next file.
const POOL_IDLE: Duration = Duration::from_secs(20);

fn pause_for(n: u32) -> Duration {
    Duration::from_secs(match n {
        0 | 1 => 2,
        2 => 5,
        3 => 15,
        4 => 30,
        _ => 60,
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ctl {
    Run,
    /// Back to the queue; `true` marks the job itself as paused.
    Pause(bool),
    Cancel,
}

struct Active {
    job: Job,
    meter: Arc<Meter>,
    ctl: watch::Sender<Ctl>,
    speed: f64,
    last: (Instant, u64),
}

struct Site {
    conn: Arc<Connector>,
    max: usize,
    /// Lowered when the server refuses more connections.
    allowed: usize,
    active: usize,
    fails: u32,
    not_before: Option<Instant>,
    stopped: Option<String>,
    pool: Vec<(Instant, Box<dyn RemoteFs>)>,
}

/// A target that already exists; the user decides.
#[derive(Clone, Debug)]
pub struct Ask {
    pub job: Job,
    pub source: Entry,
    pub target: Entry,
    pub why: Option<String>,
}

#[derive(Clone, Debug)]
struct DoneRow {
    job: Job,
    /// `None`: transferred. Otherwise why it was left out.
    note: Option<String>,
}

#[derive(Default)]
struct State {
    next: u64,
    queue: VecDeque<Job>,
    active: Vec<Active>,
    asks: VecDeque<Ask>,
    failed: Vec<Job>,
    done: VecDeque<DoneRow>,
    batches: HashMap<u64, Rule>,
    sites: HashMap<String, Site>,
    paused: bool,
    max_total: usize,
    /// Since the queue last became empty.
    run: Finished,
    dirty: bool,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Saved {
    version: u32,
    jobs: Vec<Job>,
    failed: Vec<Job>,
    batches: HashMap<u64, Rule>,
}

/// What the last run of the queue did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Finished {
    pub ok: u64,
    pub skipped: u64,
    pub failed: u64,
    pub bytes: u64,
}

pub enum Event {
    AllDone(Finished),
    /// Something changed in this server folder.
    Remote(String, String),
    /// Something changed in this folder of the PC.
    Local(PathBuf),
    /// An edited file was sent (with what the server has now), or not.
    Edit(u64, std::result::Result<Option<Stamp>, String>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RowState {
    Active,
    Asking,
    Waiting,
    Paused,
    /// Tried before; next try in so many seconds.
    Retry(u64),
    /// The site has to be opened first.
    NoSite,
    Failed,
    Done,
    Skipped,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub job: Job,
    pub state: RowState,
    pub done: u64,
    pub speed: f64,
    pub note: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SiteState {
    pub id: String,
    pub stopped: Option<String>,
    pub retry_in: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub active: usize,
    pub waiting: usize,
    pub paused: usize,
    pub asking: usize,
    /// Waiting for sites that are not open.
    pub no_site: usize,
    pub failed: usize,
    pub done: usize,
    pub up: f64,
    pub down: f64,
    pub bytes_left: u64,
    pub all_paused: bool,
    pub sites: Vec<SiteState>,
}

impl Summary {
    pub fn eta(&self) -> Option<u64> {
        let s = self.up + self.down;
        (s > 1.0 && self.bytes_left > 0).then(|| (self.bytes_left as f64 / s).ceil() as u64)
    }
}

/// Work on a folder tree, away from the queue.
#[derive(Clone, Debug)]
pub enum Work {
    Delete(Vec<String>),
    /// Exactly these (path, folder, as seen), nothing else that may be in them.
    Remove(Vec<(String, bool, Stamp)>),
    Chmod { paths: Vec<String>, files: u32, dirs: u32, recursive: bool },
    Find { root: String, what: String },
    Scan { root: String, masks: Masks },
    Move { paths: Vec<String>, folder: String },
}

pub enum TaskOut {
    Outcome(Outcome),
    Tree(Tree),
}

pub struct TaskHandle {
    pub progress: Arc<Progress>,
    pub found: Arc<Mutex<Vec<Found>>>,
    pub result: std::sync::mpsc::Receiver<Result<TaskOut>>,
}

impl Drop for TaskHandle {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }
}

struct Inner {
    st: Mutex<State>,
    wake: tokio::sync::Notify,
    notify: Notify,
    up: Arc<Limiter>,
    down: Arc<Limiter>,
    path: Option<PathBuf>,
    events: std::sync::mpsc::Sender<Event>,
    /// Divides all waiting times (tests).
    haste: AtomicU64,
    saving: AtomicUsize,
}

pub struct Engine {
    inner: Arc<Inner>,
    events: Mutex<std::sync::mpsc::Receiver<Event>>,
    task: tokio::task::JoinHandle<()>,
    /// Something was wrong with the saved queue.
    pub message: Option<String>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Engine {
    /// `path`: where the queue is kept (`None`: only in memory).
    pub fn new(path: Option<PathBuf>, notify: Notify) -> Engine {
        let mut st = State { next: 1, max_total: 6, ..Default::default() };
        let mut message = None;
        if let Some(p) = &path {
            match std::fs::read(p) {
                Ok(b) => match serde_json::from_slice::<Saved>(&b) {
                    Ok(s) => {
                        st.next = s.jobs.iter().chain(&s.failed).map(|j| j.id.max(j.batch)).max().unwrap_or(0) + 1;
                        st.queue = s.jobs.into();
                        st.failed = s.failed;
                        st.batches = s.batches;
                    }
                    Err(_) => message = Some(match crate::paths::set_aside(p) {
                        Ok(a) => format!("The saved transfer list could not be read. It was kept as {}.", a.display()),
                        Err(_) => "The saved transfer list could not be read.".into(),
                    }),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => message = Some(format!("The saved transfer list could not be opened: {e}.")),
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = Arc::new(Inner { st: Mutex::new(st), wake: Default::default(), notify, up: Default::default(), down: Default::default(), path, events: tx, haste: AtomicU64::new(1), saving: AtomicUsize::new(0) });
        let task = runtime().spawn(Inner::schedule(inner.clone()));
        Engine { inner, events: Mutex::new(rx), task, message }
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.inner.st.lock().unwrap()
    }

    fn changed(&self, mut st: MutexGuard<'_, State>) {
        st.dirty = true;
        drop(st);
        self.inner.wake.notify_one();
        (self.inner.notify)();
    }

    /// Makes all waiting times shorter, for tests.
    pub fn hurry(&self, times: u64) {
        self.inner.haste.store(times.max(1), Ordering::Relaxed);
    }

    pub fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().try_iter().collect()
    }

    /// Bytes per second, 0 = no limit.
    pub fn limits(&self, up: u64, down: u64) {
        self.inner.up.set(up);
        self.inner.down.set(down);
    }

    pub fn set_max(&self, total: usize) {
        let mut st = self.st();
        if st.max_total != total.clamp(1, 32) {
            st.max_total = total.clamp(1, 32);
            drop(st);
            self.inner.wake.notify_one();
        }
    }

    /// Tells the queue how to reach a site. Jobs of sites it does not know wait.
    pub fn register(&self, id: &str, conn: Arc<Connector>, max: usize) {
        let mut st = self.st();
        let max = max.clamp(1, 16);
        match st.sites.get_mut(id) {
            Some(s) if Arc::ptr_eq(&s.conn, &conn) => {
                if s.max != max {
                    s.max = max;
                    s.allowed = max;
                }
            }
            Some(s) => {
                s.conn = conn;
                s.max = max;
                s.allowed = max;
                s.fails = 0;
                s.not_before = None;
                s.stopped = None;
                s.pool.clear();
            }
            None => {
                st.sites.insert(id.into(), Site { conn, max, allowed: max, active: 0, fails: 0, not_before: None, stopped: None, pool: Vec::new() });
            }
        }
        drop(st);
        self.inner.wake.notify_one();
    }

    pub fn knows(&self, id: &str) -> bool {
        self.st().sites.contains_key(id)
    }

    /// Sites with waiting jobs that are not open.
    pub fn missing_sites(&self) -> Vec<String> {
        let st = self.st();
        let mut v: Vec<String> = Vec::new();
        for j in &st.queue {
            if !st.sites.contains_key(&j.site) && !v.contains(&j.site) {
                v.push(j.site.clone());
            }
        }
        v
    }

    /// Stops everything of a deleted host.
    pub fn forget_site(&self, id: &str) {
        let mut st = self.st();
        st.queue.retain(|j| j.site != id);
        st.failed.retain(|j| j.site != id);
        st.asks.retain(|a| a.job.site != id);
        for a in st.active.iter().filter(|a| a.job.site == id) {
            let _ = a.ctl.send(Ctl::Cancel);
        }
        st.sites.remove(id);
        self.changed(st);
    }

    /// After "stopped: wrong password" and the like.
    pub fn retry_site(&self, id: &str) {
        let mut st = self.st();
        if let Some(s) = st.sites.get_mut(id) {
            s.stopped = None;
            s.fails = 0;
            s.not_before = None;
            s.allowed = s.max;
        }
        self.changed(st);
    }

    pub fn add(&self, site: &str, jobs: Vec<NewJob>) -> u64 {
        let mut st = self.st();
        let batch = st.next;
        st.next += 1;
        for n in jobs {
            let id = st.next;
            let j = Job { id, site: site.into(), up: n.up, local: n.local, remote: n.remote, folder: n.folder, size: n.size, rule: n.rule, batch, expect: n.expect, alone: n.alone, edit: n.edit, ..Default::default() };
            // The same file asked for twice is moved once.
            if st.queue.iter().take(5000).any(|q| q.same_target(&j) && q.edit == j.edit && q.local == j.local && q.remote == j.remote) {
                continue;
            }
            st.next += 1;
            // A failed try of the same file is replaced by this one.
            st.failed.retain(|f| !(f.same_target(&j) && f.site == j.site));
            st.queue.push_back(j);
        }
        self.changed(st);
        batch
    }

    // ---- What the window shows ------------------------------------------------

    pub fn summary(&self) -> Summary {
        let st = self.st();
        let now = Instant::now();
        let mut s = Summary { active: st.active.len(), asking: st.asks.len(), failed: st.failed.len(), done: st.done.len(), all_paused: st.paused, ..Default::default() };
        for a in &st.active {
            if a.job.up {
                s.up += a.speed;
            } else {
                s.down += a.speed;
            }
            s.bytes_left += a.meter.total.load(Ordering::Relaxed).saturating_sub(a.meter.done.load(Ordering::Relaxed));
        }
        for j in &st.queue {
            if !st.sites.contains_key(&j.site) {
                s.no_site += 1;
            } else if j.paused {
                s.paused += 1;
            } else {
                s.waiting += 1;
                s.bytes_left += j.size;
            }
        }
        for (id, x) in &st.sites {
            let retry_in = x.not_before.filter(|t| *t > now).map(|t| (t - now).as_secs() + 1);
            if x.stopped.is_some() || retry_in.is_some() {
                s.sites.push(SiteState { id: id.clone(), stopped: x.stopped.clone(), retry_in });
            }
        }
        s
    }

    /// Rows of the queue: running ones first, then open questions, then waiting.
    pub fn queue_rows(&self, from: usize, to: usize) -> Vec<Row> {
        let st = self.st();
        let now = Instant::now();
        let row = |job: &Job, state| Row { job: job.clone(), state, done: 0, speed: 0.0, note: job.error.clone() };
        let act = st.active.iter().map(|a| Row { done: a.meter.done.load(Ordering::Relaxed), speed: a.speed, ..row(&a.job, RowState::Active) });
        let asks = st.asks.iter().map(|a| row(&a.job, RowState::Asking));
        let wait = st.queue.iter().map(|j| {
            let state = if !st.sites.contains_key(&j.site) {
                RowState::NoSite
            } else if j.paused || st.paused {
                RowState::Paused
            } else if let Some(t) = j.not_before.filter(|t| *t > now) {
                RowState::Retry((t - now).as_secs() + 1)
            } else {
                RowState::Waiting
            };
            row(j, state)
        });
        act.chain(asks).chain(wait).skip(from).take(to.saturating_sub(from)).collect()
    }

    pub fn failed_rows(&self, from: usize, to: usize) -> Vec<Row> {
        let st = self.st();
        st.failed.iter().skip(from).take(to.saturating_sub(from)).map(|j| Row { job: j.clone(), state: RowState::Failed, done: 0, speed: 0.0, note: j.error.clone() }).collect()
    }

    /// Newest first.
    pub fn done_rows(&self, from: usize, to: usize) -> Vec<Row> {
        let st = self.st();
        st.done.iter().rev().skip(from).take(to.saturating_sub(from)).map(|d| Row { job: d.job.clone(), state: if d.note.is_some() { RowState::Skipped } else { RowState::Done }, done: d.job.size, speed: 0.0, note: d.note.clone() }).collect()
    }

    pub fn first_ask(&self) -> Option<Ask> {
        self.st().asks.front().cloned()
    }

    // ---- What the user does -------------------------------------------------------

    /// `None` cancels the transfer. `all`: also for the rest of the same action.
    pub fn answer(&self, id: u64, rule: Option<Rule>, all: bool) {
        let mut st = self.st();
        let Some(i) = st.asks.iter().position(|a| a.job.id == id) else { return };
        let batch = st.asks[i].job.batch;
        let mut picked = vec![st.asks.remove(i).expect("just found")];
        if all {
            let (same, rest): (Vec<Ask>, Vec<Ask>) = std::mem::take(&mut st.asks).into_iter().partition(|a| a.job.batch == batch);
            st.asks = rest.into();
            picked.extend(same);
            match rule {
                Some(r) => {
                    st.batches.insert(batch, r);
                    // Not those already decided one by one.
                    for j in st.queue.iter_mut().filter(|j| j.batch == batch && j.rule == Rule::Ask) {
                        j.rule = r;
                    }
                }
                None => {
                    st.queue.retain(|j| j.batch != batch);
                    for a in st.active.iter().filter(|a| a.job.batch == batch) {
                        let _ = a.ctl.send(Ctl::Cancel);
                    }
                }
            }
        }
        for a in picked.into_iter().rev() {
            if let Some(r) = rule {
                st.queue.push_front(Job { rule: r, ..a.job });
            } else if let Some(e) = a.job.edit {
                let _ = self.inner.events.send(Event::Edit(e, Err("The upload was cancelled.".into())));
            }
        }
        self.changed(st);
    }

    pub fn pause_all(&self, on: bool) {
        let mut st = self.st();
        st.paused = on;
        if on {
            for a in &st.active {
                let _ = a.ctl.send(Ctl::Pause(false));
            }
        }
        self.changed(st);
    }

    pub fn pause(&self, ids: &[u64], on: bool) {
        let mut st = self.st();
        for j in st.queue.iter_mut().filter(|j| ids.contains(&j.id)) {
            j.paused = on;
            if !on {
                j.not_before = None;
            }
        }
        if on {
            for a in st.active.iter().filter(|a| ids.contains(&a.job.id)) {
                let _ = a.ctl.send(Ctl::Pause(true));
            }
        }
        self.changed(st);
    }

    pub fn cancel(&self, ids: &[u64]) {
        let mut st = self.st();
        let ids: std::collections::HashSet<u64> = ids.iter().copied().collect();
        for a in st.active.iter().filter(|a| ids.contains(&a.job.id)) {
            let _ = a.ctl.send(Ctl::Cancel);
        }
        let (gone, keep): (Vec<Job>, Vec<Job>) = std::mem::take(&mut st.queue).into_iter().partition(|j| ids.contains(&j.id));
        st.queue = keep.into();
        st.asks.retain(|a| !ids.contains(&a.job.id));
        let (failed, keep): (Vec<Job>, Vec<Job>) = std::mem::take(&mut st.failed).into_iter().partition(|j| ids.contains(&j.id));
        st.failed = keep;
        self.changed(st);
        for j in gone.into_iter().chain(failed) {
            self.inner.cancelled(j);
        }
    }

    pub fn cancel_all(&self) {
        let ids: Vec<u64> = {
            let st = self.st();
            st.queue.iter().map(|j| j.id).chain(st.active.iter().map(|a| a.job.id)).chain(st.asks.iter().map(|a| a.job.id)).collect()
        };
        self.cancel(&ids);
    }

    /// Puts failed transfers back into the queue (all, when `ids` is empty).
    pub fn retry(&self, ids: &[u64]) {
        let mut st = self.st();
        let (again, keep): (Vec<Job>, Vec<Job>) = std::mem::take(&mut st.failed).into_iter().partition(|j| ids.is_empty() || ids.contains(&j.id));
        st.failed = keep;
        for mut j in again {
            j.attempts = 0;
            j.error = None;
            j.not_before = None;
            j.paused = false;
            st.queue.push_back(j);
        }
        self.changed(st);
    }

    /// Moves waiting jobs: `-1` one up, `1` one down, `i64::MIN`/`MAX` to the ends.
    pub fn shift(&self, ids: &[u64], by: i64) {
        let mut st = self.st();
        let q = &mut st.queue;
        match by {
            i64::MIN | i64::MAX => {
                let (sel, rest): (Vec<Job>, Vec<Job>) = std::mem::take(q).into_iter().partition(|j| ids.contains(&j.id));
                *q = if by < 0 { sel.into_iter().chain(rest).collect() } else { rest.into_iter().chain(sel).collect() };
            }
            _ if by < 0 => {
                for i in 1..q.len() {
                    if ids.contains(&q[i].id) && !ids.contains(&q[i - 1].id) {
                        q.swap(i, i - 1);
                    }
                }
            }
            _ => {
                for i in (0..q.len().saturating_sub(1)).rev() {
                    if ids.contains(&q[i].id) && !ids.contains(&q[i + 1].id) {
                        q.swap(i, i + 1);
                    }
                }
            }
        }
        self.changed(st);
    }

    pub fn clear_done(&self) {
        let mut st = self.st();
        st.done.clear();
        self.changed(st);
    }

    pub fn clear_failed(&self) {
        let ids: Vec<u64> = self.st().failed.iter().map(|j| j.id).collect();
        self.cancel(&ids);
    }

    /// Nothing running or able to run.
    pub fn idle(&self) -> bool {
        let st = self.st();
        st.active.is_empty() && st.asks.is_empty() && st.queue.is_empty()
    }

    pub fn active(&self) -> usize {
        self.st().active.len()
    }

    /// Writes the queue now (when the program ends).
    pub fn save(&self) {
        self.inner.save();
    }

    // ---- Beside the queue ------------------------------------------------------------

    pub fn task(&self, site: &str, work: Work) -> std::result::Result<TaskHandle, String> {
        if !self.knows(site) {
            return Err("This site is not open.".into());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let h = TaskHandle { progress: Default::default(), found: Default::default(), result: rx };
        let (inner, pr, found, site) = (self.inner.clone(), h.progress.clone(), h.found.clone(), site.to_string());
        runtime().spawn(async move {
            let r = inner.work(&site, work, &pr, &found).await;
            let _ = tx.send(r);
            (inner.notify)();
        });
        Ok(h)
    }

    /// Streams a file to someone who takes it piece by piece (drag to
    /// Explorer). Dropping the receiver stops it.
    pub fn reader(&self, site: &str, path: &str, offset: u64) -> tokio::sync::mpsc::Receiver<Result<Vec<u8>>> {
        struct Pipe(tokio::sync::mpsc::Sender<Result<Vec<u8>>>, Arc<Limiter>);
        impl Sink for Pipe {
            fn put<'a>(&'a mut self, d: &'a [u8]) -> Fut<'a, Result<()>> {
                Box::pin(async move {
                    self.1.take(d.len()).await;
                    self.0.send(Ok(d.to_vec())).await.map_err(|_| FsError::cancelled())
                })
            }
        }
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let (inner, site, path) = (self.inner.clone(), site.to_string(), path.to_string());
        runtime().spawn(async move {
            let mut last = None;
            for _ in 0..2 {
                let (mut fs, old) = match inner.connection(&site).await {
                    Ok(x) => x,
                    Err(e) => {
                        last = Some(e);
                        break;
                    }
                };
                let mut pipe = Pipe(tx.clone(), inner.down.clone());
                let before = tx.capacity();
                let r = fs.read(&path, offset, &mut pipe).await;
                let retry = old && matches!(&r, Err(e) if e.transient()) && tx.capacity() == before;
                inner.give_back(&site, fs);
                last = r.err();
                if !retry {
                    break;
                }
            }
            if let Some(e) = last {
                let _ = tx.send(Err(e)).await;
            }
        });
        rx
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap()
    }

    fn wait(&self, d: Duration) -> Duration {
        d / self.haste.load(Ordering::Relaxed).min(u32::MAX as u64) as u32
    }

    /// An open connection, and whether it was used before.
    async fn connection(&self, site: &str) -> Result<(Box<dyn RemoteFs>, bool)> {
        let conn = {
            let mut st = self.lock();
            let s = st.sites.get_mut(site).ok_or_else(|| FsError::new(Kind::Other, "This site is not open."))?;
            while let Some((_, f)) = s.pool.pop() {
                if f.usable() {
                    return Ok((f, true));
                }
            }
            s.conn.clone()
        };
        conn.open(Purpose::Transfer).await.map(|f| (f, false))
    }

    fn give_back(&self, site: &str, fs: Box<dyn RemoteFs>) {
        if fs.usable() {
            if let Some(s) = self.lock().sites.get_mut(site) {
                s.pool.push((Instant::now(), fs));
            }
        }
    }

    async fn work(&self, site: &str, work: Work, pr: &Progress, found: &Mutex<Vec<Found>>) -> Result<TaskOut> {
        loop {
            let (mut fs, old) = self.connection(site).await?;
            let f = fs.as_mut();
            let r = match &work {
                Work::Delete(p) => ops::delete(f, p, pr).await.map(TaskOut::Outcome),
                Work::Remove(l) => ops::remove(f, l, pr).await.map(TaskOut::Outcome),
                Work::Chmod { paths, files, dirs, recursive } => ops::chmod(f, paths, *files, *dirs, *recursive, pr).await.map(TaskOut::Outcome),
                Work::Find { root, what } => ops::find(f, root, what, pr, found).await.map(TaskOut::Tree),
                Work::Scan { root, masks } => ops::scan(f, root, masks, pr, |_, _| true).await.map(TaskOut::Tree),
                Work::Move { paths, folder } => ops::move_into(f, paths, folder, pr).await.map(TaskOut::Outcome),
            };
            self.give_back(site, fs);
            // An idle connection may have been closed by the server meanwhile.
            if old && matches!(&r, Err(e) if e.transient()) && pr.count.load(Ordering::Relaxed) == 0 {
                continue;
            }
            return r;
        }
    }

    // ---- Scheduling ---------------------------------------------------------------

    async fn schedule(self: Arc<Inner>) {
        let mut saved = Instant::now();
        loop {
            let busy = self.start_ready();
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(if busy { 250 } else { 1000 })) => {}
            }
            self.tick();
            let (dirty, len) = {
                let st = self.lock();
                (st.dirty, st.queue.len())
            };
            // Long lists take longer to write; do it less often.
            if dirty && saved.elapsed() > Duration::from_secs(2 + len as u64 / 1000) {
                saved = Instant::now();
                let me = self.clone();
                if me.saving.load(Ordering::SeqCst) == 0 {
                    tokio::task::spawn_blocking(move || me.save());
                }
            }
        }
    }

    /// Starts what may run. Returns whether something is running or due soon.
    fn start_ready(self: &Arc<Inner>) -> bool {
        let mut st = self.lock();
        let now = Instant::now();
        loop {
            if st.paused || st.active.len() >= st.max_total {
                break;
            }
            let free: Vec<String> = st.sites.iter().filter(|(_, s)| s.stopped.is_none() && s.active < s.allowed && s.not_before.is_none_or(|t| t <= now)).map(|(k, _)| k.clone()).collect();
            if free.is_empty() {
                break;
            }
            let pick = st.queue.iter().position(|j| !j.paused && j.not_before.is_none_or(|t| t <= now) && free.contains(&j.site) && !st.active.iter().any(|a| a.job.same_target(j)));
            let Some(i) = pick else { break };
            let mut job = st.queue.remove(i).expect("just found");
            job.not_before = None;
            if let Some(r) = st.batches.get(&job.batch) {
                job.rule = if job.rule == Rule::Ask { *r } else { job.rule };
            }
            let site = st.sites.get_mut(&job.site).expect("checked above");
            site.active += 1;
            let mut pooled = None;
            while let Some((_, f)) = site.pool.pop() {
                if f.usable() {
                    pooled = Some(f);
                    break;
                }
            }
            let conn = site.conn.clone();
            let (tx, rx) = watch::channel(Ctl::Run);
            let meter = Arc::new(Meter::default());
            meter.total.store(job.size, Ordering::Relaxed);
            st.active.push(Active { job: job.clone(), meter: meter.clone(), ctl: tx, speed: 0.0, last: (now, 0) });
            let me = self.clone();
            runtime().spawn(async move { me.run_job(job, conn, pooled, meter, rx).await });
        }
        !st.active.is_empty() || !st.queue.is_empty()
    }

    async fn run_job(self: Arc<Inner>, mut job: Job, conn: Arc<Connector>, mut pooled: Option<Box<dyn RemoteFs>>, meter: Arc<Meter>, mut ctl: watch::Receiver<Ctl>) {
        let ctx = Ctx { meter: meter.clone(), up: self.up.clone(), down: self.down.clone() };
        let r = loop {
            let old = pooled.is_some();
            let mut fs = match pooled.take() {
                Some(f) => f,
                None => tokio::select! {
                    r = conn.open(Purpose::Transfer) => match r {
                        Ok(f) => f,
                        Err(e) => return self.no_connection(job, e),
                    },
                    c = stop(&mut ctl) => return self.stopped(job, c, None).await,
                },
            };
            if let Some(s) = self.lock().sites.get_mut(&job.site) {
                s.fails = 0;
            }
            let r = tokio::select! {
                r = run(fs.as_mut(), &mut job, &ctx) => Ok(r),
                c = stop(&mut ctl) => Err(c),
            };
            match r {
                Err(c) => {
                    let fs = fs.usable().then_some(fs);
                    return self.stopped(job, c, fs).await;
                }
                Ok(r) => {
                    // The server closed a connection that had been waiting: that is no failure.
                    let stale = old && matches!(&r, Err(e) if e.transient()) && meter.moved.load(Ordering::Relaxed) == 0;
                    self.give_back(&job.site, fs);
                    if !stale {
                        break r;
                    }
                }
            }
        };
        self.ended(job, r, &meter);
    }

    fn release(&self, st: &mut State, job: &Job) {
        st.active.retain(|a| a.job.id != job.id);
        if let Some(s) = st.sites.get_mut(&job.site) {
            s.active = s.active.saturating_sub(1);
        }
        st.dirty = true;
    }

    fn no_connection(&self, job: Job, e: FsError) {
        let mut st = self.lock();
        self.release(&mut st, &job);
        if let Some(s) = st.sites.get_mut(&job.site) {
            if e.transient() && s.active > 0 {
                // Others are working: the server just does not want more.
                s.allowed = s.active;
            } else if e.transient() && s.fails < MAX_SITE_FAILS {
                s.fails += 1;
                s.not_before = Some(Instant::now() + self.wait(pause_for(s.fails)));
            } else {
                // A wrong password tried again and again would lock the account.
                s.stopped = Some(e.message.clone());
            }
        }
        st.queue.push_front(Job { error: Some(e.message), ..job });
        self.settled(st);
    }

    async fn stopped(&self, job: Job, c: Ctl, fs: Option<Box<dyn RemoteFs>>) {
        {
            let mut st = self.lock();
            self.release(&mut st, &job);
            if let Ctl::Pause(mark) = c {
                let paused = job.paused || mark;
                st.queue.push_front(Job { paused, ..job });
                return self.settled(st);
            }
            self.settled(st);
        }
        if let Some(f) = fs {
            self.give_back(&job.site, f);
        }
        self.cancelled(job);
    }

    /// Cleans up after a cancelled job in the background.
    fn cancelled(&self, job: Job) {
        if let Some(e) = job.edit {
            let _ = self.events.send(Event::Edit(e, Err("The upload was cancelled.".into())));
        }
        if job.part.is_none() || job.folder {
            return;
        }
        let conn = self.lock().sites.get(&job.site).map(|s| s.conn.clone());
        runtime().spawn(async move {
            // A connection of its own: the broken one cannot be used.
            let mut fs = match conn.filter(|_| job.up) {
                Some(c) => c.open(Purpose::Transfer).await.ok(),
                None => None,
            };
            clean_up(fs.as_mut().map(|f| f.as_mut() as &mut dyn RemoteFs), &job).await;
            if let Some(mut f) = fs {
                f.close().await;
            }
        });
    }

    fn ended(&self, mut job: Job, r: Result<End>, meter: &Meter) {
        let mut st = self.lock();
        self.release(&mut st, &job);
        let moved = meter.moved.load(Ordering::Relaxed);
        st.run.bytes += moved;
        if r.is_ok() {
            job.error = None;
            job.attempts = 0;
        }
        let changed = |job: &Job| {
            let _ = self.events.send(if job.up { Event::Remote(job.site.clone(), parent(&job.remote)) } else { Event::Local(job.local.parent().map(PathBuf::from).unwrap_or_default()) });
        };
        match r {
            Ok(End::Done(after)) => {
                changed(&job);
                if let Some(id) = job.edit {
                    let _ = self.events.send(Event::Edit(id, Ok(after.map(|e| Stamp::of(&e)))));
                }
                st.run.ok += 1;
                st.done.push_back(DoneRow { job, note: None });
            }
            Ok(End::Skipped(why)) => {
                if let Some(id) = job.edit {
                    let _ = self.events.send(Event::Edit(id, Err(why.clone())));
                }
                st.run.skipped += 1;
                st.done.push_back(DoneRow { job, note: Some(why) });
            }
            Ok(End::Ask { source, target, why }) => {
                match st.batches.get(&job.batch).copied().filter(|r| *r != Rule::Ask && job.rule == Rule::Ask) {
                    // "For all" was chosen while this one was looking.
                    Some(r) => st.queue.push_front(Job { rule: r, ..job }),
                    None => st.asks.push_back(Ask { job, source, target, why }),
                }
            }
            Ok(End::Folder(inside, left)) => {
                changed(&job);
                for (j, why) in left {
                    st.run.skipped += 1;
                    let id = st.next;
                    st.next += 1;
                    st.done.push_back(DoneRow { job: Job { id, ..j }, note: Some(why) });
                }
                let first = st.next;
                st.next += inside.len() as u64;
                for (i, j) in inside.into_iter().enumerate().rev() {
                    st.queue.push_front(Job { id: first + i as u64, ..j });
                }
            }
            Err(e) => {
                // Progress was made: this try counts as the first.
                job.attempts = if moved > 0 && e.transient() { 1 } else { job.attempts + 1 };
                job.error = Some(e.message.clone());
                if e.transient() && job.attempts < MAX_ATTEMPTS {
                    job.not_before = Some(Instant::now() + self.wait(pause_for(job.attempts)));
                    st.queue.push_front(job);
                } else {
                    if let Some(id) = job.edit {
                        let _ = self.events.send(Event::Edit(id, Err(e.message)));
                    }
                    st.run.failed += 1;
                    st.failed.push(job);
                }
            }
        }
        while st.done.len() > KEEP_DONE {
            st.done.pop_front();
        }
        self.settled(st);
    }

    fn settled(&self, mut st: MutexGuard<'_, State>) {
        if st.active.is_empty() && st.queue.is_empty() && st.asks.is_empty() {
            st.batches.clear();
            let r = std::mem::take(&mut st.run);
            if r.ok + r.failed + r.skipped > 0 {
                let _ = self.events.send(Event::AllDone(r));
            }
        }
        drop(st);
        self.wake.notify_one();
        (self.notify)();
    }

    fn tick(&self) {
        let mut close = Vec::new();
        let mut st = self.lock();
        let now = Instant::now();
        for a in &mut st.active {
            let dt = (now - a.last.0).as_secs_f64();
            if dt >= 0.5 {
                let m = a.meter.moved.load(Ordering::Relaxed);
                let v = (m.saturating_sub(a.last.1)) as f64 / dt;
                a.speed = if a.last.1 == 0 { v } else { a.speed * 0.7 + v * 0.3 };
                a.last = (now, m);
            }
            a.job.size = a.meter.total.load(Ordering::Relaxed);
        }
        let any = !st.active.is_empty();
        for s in st.sites.values_mut() {
            let (old, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut s.pool).into_iter().partition(|(t, f)| now - *t > POOL_IDLE || !f.usable());
            s.pool = keep;
            close.extend(old.into_iter().map(|x| x.1));
        }
        drop(st);
        for mut f in close {
            runtime().spawn(async move { f.close().await });
        }
        if any {
            (self.notify)();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        self.saving.fetch_add(1, Ordering::SeqCst);
        let json = {
            let mut st = self.lock();
            st.dirty = false;
            let jobs = st.active.iter().map(|a| &a.job).chain(st.asks.iter().map(|a| &a.job)).chain(&st.queue);
            // Uploads of edited files belong to an editor that is gone after a restart.
            let jobs: Vec<Job> = jobs.filter(|j| j.edit.is_none()).cloned().map(|j| Job { paused: false, ..j }).collect();
            let s = Saved { version: 1, jobs, failed: st.failed.iter().filter(|j| j.edit.is_none()).cloned().collect(), batches: st.batches.clone() };
            drop(st);
            serde_json::to_vec(&s).unwrap_or_default()
        };
        if crate::paths::write_atomic(path, &json).is_err() {
            self.lock().dirty = true;
        }
        self.saving.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn stop(c: &mut watch::Receiver<Ctl>) -> Ctl {
    loop {
        let now = *c.borrow_and_update();
        if now != Ctl::Run {
            return now;
        }
        if c.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
