//! The Files view: this PC on the left, the server on the right, transfers and
//! the log below. Everything slow happens in tasks; this file only shows what
//! they report and tells them what to do next.

pub mod demo;
mod dialogs;
mod list;
mod os;
mod queue;
mod sync;
#[cfg(test)]
mod tests;

use super::app::App;
use super::theme::{pal, semibold, Icon};
use super::widgets;
use crate::files::browser::{Browser, Cmd, Reply};
use crate::files::certs::CertStore;
use crate::files::connector::Connector;
use crate::files::edit::{Do, Edits, With};
use crate::files::error::{FsError, Kind};
use crate::files::path as rpath;
use crate::files::transfer::{Engine, Event as QEvent, NewJob, TaskHandle, TaskOut, Work};
use crate::files::types::{Caps, Entry};
use crate::model::{Host, Protocol};
use crate::ssh::{runtime, Notify};
use dialogs::Dialog;
use eframe::egui::{self, vec2, Align, Color32, Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, Ui};
use list::{item, Act, List, Out};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use queue::conflict;

/// What all Files views share.
pub struct Shared {
    pub engine: Arc<Engine>,
    pub certs: Arc<Mutex<CertStore>>,
    pub conns: HashMap<String, Arc<Connector>>,
    pub edits: Edits,
    /// What "Copy" put on the clipboard.
    copied: Option<Copied>,
    /// "Do this for all" in the question about existing files.
    pub for_all: bool,
    /// A drag out of the window took the mouse button's release with it.
    pub release_pointer: bool,
    pub demo_queue: Option<demo::Queue>,
    /// `last folder` changed; saved a little later.
    store_dirty: Option<f64>,
}

struct Copied {
    #[cfg(windows)]
    clip: crate::files::dataobj::Clip,
    site: Option<String>,
    items: Vec<(String, bool, u64)>,
}

impl Copied {
    fn is_current(&self) -> bool {
        #[cfg(windows)]
        return self.clip.is_current();
        #[cfg(not(windows))]
        false
    }
}

impl Shared {
    /// Returns messages for the user as well.
    pub fn new(demo: bool, notify: Notify) -> (Shared, Vec<String>) {
        let mut msgs = Vec::new();
        let engine;
        let (certs, edits);
        if demo {
            engine = Engine::new(None, notify);
            certs = CertStore::in_memory();
            // Never used: nothing is opened in the demo.
            edits = Edits::new(std::env::temp_dir().join("hostforge-demo-unused")).0;
        } else {
            engine = Engine::new(Some(crate::paths::queue_file()), notify);
            certs = CertStore::load(&crate::paths::certificates_file());
            let (e, kept) = Edits::new(crate::paths::edit_dir());
            edits = e;
            msgs.extend(kept);
            msgs.extend(engine.message.clone());
            msgs.extend(certs.message.clone());
        }
        (Shared { engine: Arc::new(engine), certs: Arc::new(Mutex::new(certs)), conns: HashMap::new(), edits, copied: None, for_all: false, release_pointer: false, demo_queue: None, store_dirty: None }, msgs)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    Connecting,
    Ready,
    Closed(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bottom {
    Queue,
    Failed,
    Done,
    Log,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Nav {
    #[default]
    New,
    Back,
    Forward,
}

struct Drag {
    from_left: bool,
    names: Vec<String>,
}

pub struct Task {
    handle: TaskHandle,
    title: &'static str,
}

type LocalReply = (u64, String, bool, Result<Vec<Entry>, FsError>);

pub struct FilesView {
    pub id: u64,
    pub host: Host,
    pub conn: Option<Arc<Connector>>,
    browser: Option<Browser>,
    pub caps: Caps,
    pub link: Link,
    pub left: List,
    pub right: List,
    pub on_right: bool,
    pub show_local: bool,
    pub bottom: Option<Bottom>,
    pub dialog: Option<Dialog>,
    tasks: Vec<Task>,
    drag: Option<Drag>,
    split: f32,
    nav: [Nav; 2],
    local_tx: std::sync::mpsc::Sender<LocalReply>,
    local_rx: std::sync::mpsc::Receiver<LocalReply>,
    local_gen: u64,
    /// The local folder's own change time, to notice changes by other programs.
    watch: Arc<Mutex<Option<(String, std::time::SystemTime)>>>,
    watched: Option<(String, std::time::SystemTime)>,
    watch_at: f64,
    refresh_at: [Option<f64>; 2],
    local_ops: Vec<std::sync::mpsc::Receiver<Result<Option<String>, FsError>>>,
    pub queue_sel: std::collections::HashSet<u64>,
    log_follow: bool,
}

impl FilesView {
    pub fn new(id: u64, host: &Host, hidden: bool) -> FilesView {
        let (tx, rx) = std::sync::mpsc::channel();
        let (mut left, mut right) = (List::new(true), List::new(false));
        left.hidden = hidden;
        right.hidden = hidden;
        right.want_focus = true;
        FilesView {
            id,
            host: host.clone(),
            conn: None,
            browser: None,
            caps: Caps::default(),
            link: Link::Connecting,
            left,
            right,
            on_right: true,
            show_local: true,
            bottom: None,
            dialog: None,
            tasks: vec![],
            drag: None,
            split: 0.5,
            nav: Default::default(),
            local_tx: tx,
            local_rx: rx,
            local_gen: 0,
            watch: Default::default(),
            watched: None,
            watch_at: 0.0,
            refresh_at: [None; 2],
            local_ops: vec![],
            queue_sel: Default::default(),
            log_follow: true,
        }
    }

    fn start(&mut self, conn: Arc<Connector>, notify: Notify) {
        self.browser = Some(Browser::start(conn.clone(), self.host.keepalive, notify));
        self.conn = Some(conn);
        let f = &self.host.files;
        let first = if f.remote_dir.is_empty() { f.last_remote.clone() } else { f.remote_dir.clone() };
        self.list_remote(first, true);
        let f = &self.host.files;
        let first = if f.local_dir.is_empty() { f.last_local.clone() } else { f.local_dir.clone() };
        let start = if first.is_empty() { crate::paths::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_else(|| "C:\\".into()) } else { first };
        self.list_local(start, true);
    }

    fn list(&mut self, right: bool) -> &mut List {
        if right {
            &mut self.right
        } else {
            &mut self.left
        }
    }

    fn list_remote(&mut self, path: String, soft: bool) {
        self.right.loading = Some((path.clone(), f64::MAX));
        if let Some(b) = &self.browser {
            b.send(Cmd::List { path, soft });
        }
    }

    fn list_local(&mut self, path: String, soft: bool) {
        self.local_gen += 1;
        self.left.loading = Some((path.clone(), f64::MAX));
        let (tx, gen) = (self.local_tx.clone(), self.local_gen);
        runtime().spawn_blocking(move || {
            let mut p = PathBuf::from(&path);
            if soft {
                p = crate::files::local::nearest(&p).or_else(crate::paths::home_dir).unwrap_or(p);
            }
            let r = crate::files::local::list(&p);
            let _ = tx.send((gen, p.to_string_lossy().into_owned(), soft && p != Path::new(&path), r));
        });
    }

    /// Opens a folder on one side. Typed paths may be relative.
    pub fn go(&mut self, right: bool, path: &str) {
        self.nav[right as usize] = Nav::New;
        if right {
            let p = if path == "~" { String::new() } else { rpath::resolve(&self.right.path, path) };
            self.list_remote(p, false);
        } else {
            let mut p = path.replace('/', "\\");
            if p.len() == 2 && p.ends_with(':') {
                p.push('\\');
            }
            let full = Path::new(&self.left.path).join(&p);
            // Tidies `..` without touching the disk.
            let full = std::path::absolute(&full).unwrap_or(full);
            self.list_local(full.to_string_lossy().into_owned(), false);
        }
    }

    pub fn refresh(&mut self, right: bool) {
        self.nav[right as usize] = Nav::New;
        if right {
            if self.link == Link::Ready || matches!(self.link, Link::Closed(_)) {
                self.list_remote(self.right.path.clone(), true);
            }
        } else if !self.left.path.is_empty() {
            self.list_local(self.left.path.clone(), true);
        }
    }

    fn landed(&mut self, right: bool, path: String, entries: Vec<Entry>, now: f64) {
        let nav = std::mem::take(&mut self.nav[right as usize]);
        let l = self.list(right);
        let old = l.path.clone();
        if !old.is_empty() && old != path {
            match nav {
                Nav::New => {
                    l.back.push(old);
                    l.forward.clear();
                }
                Nav::Back => {
                    l.back.pop();
                    l.forward.push(old);
                }
                Nav::Forward => {
                    l.forward.pop();
                    l.back.push(old);
                }
            }
            if l.back.len() > 100 {
                l.back.remove(0);
            }
        }
        l.set(path, entries, now);
    }

    /// Whether closing would lose anything that runs only in this view.
    pub fn busy(&self) -> bool {
        !self.tasks.is_empty()
    }

    // ---- Results of tasks --------------------------------------------------------

    pub fn poll(&mut self, app: &mut App, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        for l in [&mut self.left, &mut self.right] {
            if let Some((_, t)) = &mut l.loading {
                *t = t.min(now);
            }
        }
        for r in self.browser.as_ref().map(|b| b.poll()).unwrap_or_default() {
            match r {
                Reply::Connecting => self.link = Link::Connecting,
                Reply::Ready { caps, .. } => {
                    self.caps = caps;
                    self.link = Link::Ready;
                    self.right.want_focus |= self.on_right && !ctx.wants_keyboard_input();
                }
                Reply::Listed { path, entries, asked } => {
                    if !asked.is_empty() && asked != "~" && asked != path {
                        app.toast(ctx, format!("{asked} is not there any more. This is {path}."), false);
                    }
                    self.landed(true, path.clone(), entries, now);
                    self.remember(app, now);
                }
                Reply::ListFailed { path, error } => {
                    self.right.loading = None;
                    self.nav[1] = Nav::New;
                    if self.right.loaded {
                        if error.kind != Kind::Cancelled {
                            app.toast(ctx, format!("{path}: {}", error.message), true);
                        }
                    } else {
                        self.right.error = Some(error.message);
                    }
                }
                Reply::Changed { folder, select } => {
                    if self.right.path == folder {
                        self.right.select_after = select;
                        self.refresh(true);
                    }
                }
                Reply::Failed(e) => app.toast(ctx, e.message, true),
                Reply::Stat(p, e) => dialogs::stat_arrived(self, &p, e),
                Reply::Lost(e) => {
                    self.right.loading = None;
                    self.link = Link::Closed(e.message);
                }
            }
        }
        while let Ok((gen, path, moved, r)) = self.local_rx.try_recv() {
            if gen != self.local_gen {
                continue;
            }
            match r {
                Ok(e) => {
                    if moved && self.left.loaded {
                        app.toast(ctx, format!("The folder is gone. This is {path}."), false);
                    }
                    self.landed(false, path.clone(), e, now);
                    self.remember(app, now);
                    self.watched = None;
                }
                Err(e) => {
                    self.left.loading = None;
                    self.nav[0] = Nav::New;
                    if self.left.loaded {
                        app.toast(ctx, e.message, true);
                    } else {
                        self.left.error = Some(e.message);
                    }
                }
            }
        }
        let mut ops = std::mem::take(&mut self.local_ops);
        ops.retain(|r| match r.try_recv() {
            Ok(Ok(select)) => {
                self.left.select_after = select;
                self.refresh(false);
                false
            }
            Ok(Err(e)) => {
                app.toast(ctx, e.message, true);
                self.refresh(false);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        self.local_ops = ops;
        self.poll_tasks(app, ctx);
        self.watch_local(ctx, now);
        for right in [false, true] {
            if self.refresh_at[right as usize].is_some_and(|t| now >= t) && self.list(right).loading.is_none() {
                self.refresh_at[right as usize] = None;
                self.refresh(right);
            }
        }
        dialogs::poll(self, app, ctx);
    }

    /// The queue changed something in a folder; shown at most twice a second.
    fn touched(&mut self, right: bool, now: f64) {
        let t = &mut self.refresh_at[right as usize];
        if t.is_none() {
            *t = Some(now + 0.6);
        }
    }

    fn poll_tasks(&mut self, app: &mut App, ctx: &egui::Context) {
        let mut i = 0;
        while i < self.tasks.len() {
            let r = match self.tasks[i].handle.result.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    i += 1;
                    continue;
                }
                Err(_) => Err(FsError::cancelled()),
            };
            let t = self.tasks.remove(i);
            match r {
                Ok(TaskOut::Outcome(o)) if o.failed.is_empty() => app.toast(ctx, format!("{}: {} done", t.title, o.done), false),
                Ok(TaskOut::Outcome(o)) => self.dialog = Some(Dialog::Failures { title: format!("{}: {} done, {} not", t.title, o.done, o.failed.len()), list: o.failed }),
                Ok(_) => {}
                Err(e) if e.kind == Kind::Cancelled => app.toast(ctx, format!("{}: stopped", t.title), false),
                Err(e) => app.toast(ctx, format!("{}: {}", t.title, e.message), true),
            }
            self.refresh(true);
        }
        if !self.tasks.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }

    fn watch_local(&mut self, ctx: &egui::Context, now: f64) {
        if !self.show_local || self.left.path.is_empty() || self.conn.is_none() || !ctx.input(|i| i.focused) {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        if now - self.watch_at < 2.0 {
            return;
        }
        self.watch_at = now;
        let seen = self.watch.lock().unwrap().clone();
        if let Some(s) = seen.filter(|s| s.0 == self.left.path) {
            if self.watched.as_ref().is_some_and(|w| *w != s) && self.left.loading.is_none() {
                self.refresh(false);
            }
            self.watched = Some(s);
        }
        let (w, p) = (self.watch.clone(), self.left.path.clone());
        runtime().spawn_blocking(move || {
            if let Ok(t) = std::fs::metadata(&p).and_then(|m| m.modified()) {
                *w.lock().unwrap() = Some((p, t));
            }
        });
    }

    fn remember(&self, app: &mut App, now: f64) {
        if let Some(h) = app.store.host_mut(&self.host.id) {
            let (l, r) = (&self.left.path, &self.right.path);
            if (!l.is_empty() && h.files.last_local != *l) || (!r.is_empty() && h.files.last_remote != *r) {
                if !l.is_empty() {
                    h.files.last_local = l.clone();
                }
                if !r.is_empty() {
                    h.files.last_remote = r.clone();
                }
                app.files.store_dirty.get_or_insert(now + 3.0);
            }
        }
    }

    // ---- Actions -------------------------------------------------------------------

    pub fn site(&self) -> String {
        self.host.id.clone()
    }

    fn work(&mut self, app: &mut App, ctx: &egui::Context, title: &'static str, w: Work) {
        match app.files.engine.task(&self.site(), w) {
            Ok(handle) => self.tasks.push(Task { handle, title }),
            Err(e) => app.toast(ctx, e, true),
        }
    }

    /// Runs a change on this PC away from the window.
    fn local_op(&mut self, notify: Notify, f: impl FnOnce() -> Result<Option<String>, FsError> + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.local_ops.push(rx);
        runtime().spawn_blocking(move || {
            let _ = tx.send(f());
            notify();
        });
    }

    /// Adds transfers of the named items of one side to a folder of the other.
    fn transfer(&mut self, app: &mut App, ctx: &egui::Context, from_left: bool, names: &[String], to: Option<String>) {
        let mut jobs = Vec::new();
        let mut bad = Vec::new();
        for n in names {
            let l = self.list(!from_left);
            let Some(e) = l.entries.iter().find(|e| &e.name == n) else { continue };
            let (folder, size) = (e.opens(), e.size);
            if from_left {
                let dir = to.clone().unwrap_or_else(|| self.right.path.clone());
                jobs.push(NewJob { up: true, local: Path::new(&self.left.path).join(n), remote: rpath::join(&dir, n), folder, size, ..Default::default() });
            } else {
                let dir = to.clone().unwrap_or_else(|| self.left.path.clone());
                match rpath::local_child(Path::new(&dir), n) {
                    Some(local) => jobs.push(NewJob { up: false, local, remote: rpath::join(&self.right.path, n), folder, size, ..Default::default() }),
                    None => bad.push(n.clone()),
                }
            }
        }
        if let Some(b) = bad.first() {
            app.toast(ctx, format!("Windows does not allow the name \"{b}\", so it was left out. Rename it on the server first."), true);
        }
        self.enqueue(app, ctx, jobs);
    }

    pub fn enqueue(&mut self, app: &mut App, ctx: &egui::Context, jobs: Vec<NewJob>) {
        if jobs.is_empty() {
            return;
        }
        if app.demo {
            app.toast(ctx, "Nothing is transferred in the demo.", false);
            return;
        }
        app.files.engine.add(&self.site(), jobs);
        if self.bottom.is_none() {
            self.bottom = Some(Bottom::Queue);
        }
    }

    /// Files dropped from Explorer (or pasted) go to the server.
    pub fn upload_paths(&mut self, app: &mut App, ctx: &egui::Context, paths: Vec<PathBuf>, at: Option<Pos2>) {
        if at.is_some_and(|p| self.show_local && self.left.area.contains(p)) {
            app.toast(ctx, "To upload, drop the files on the server's side.", false);
            return;
        }
        if self.right.path.is_empty() {
            app.toast(ctx, "Wait until the server's folder is open, then try again.", false);
            return;
        }
        let dir = at.and_then(|p| self.right.row_at(p)).map(|i| self.right.entries[i as usize].clone()).filter(|e| e.opens()).map_or(self.right.path.clone(), |e| self.right.full(&e.name));
        let jobs = paths
            .into_iter()
            .filter_map(|p| {
                let n = p.file_name()?.to_string_lossy().into_owned();
                let m = std::fs::metadata(&p).ok();
                Some(NewJob { up: true, remote: rpath::join(&dir, &n), folder: m.as_ref().is_some_and(|m| m.is_dir()), size: m.map_or(0, |m| m.len()), local: p, ..Default::default() })
            })
            .collect();
        self.enqueue(app, ctx, jobs);
    }

    fn edit(&mut self, app: &mut App, ctx: &egui::Context, path: &str, text: bool) {
        if app.demo {
            app.toast(ctx, "Files are not opened in the demo.", false);
            return;
        }
        let with = if text || !app.settings.editor.is_empty() { With::Program(app.settings.editor.clone()) } else { With::Default };
        let r = app.files.edits.open(&self.site(), path, with);
        match r {
            Ok(d) => run_do(app, ctx, d),
            Err(e) => app.toast(ctx, e, true),
        }
    }

    fn act(&mut self, app: &mut App, ctx: &egui::Context, a: Act, right: bool) {
        self.on_right = right;
        let names: Vec<String> = self.list(right).picked().iter().map(|e| e.name.clone()).collect();
        let one: Option<Entry> = match &self.list(right).picked()[..] {
            [e] => Some((*e).clone()),
            _ => None,
        };
        let live = !app.demo;
        match a {
            Act::Go => {}
            Act::Open => {
                let Some(e) = one else { return };
                let p = self.list(right).full(&e.name);
                if e.opens() {
                    if app.demo {
                        demo::open(self, right, &p);
                    } else {
                        self.go(right, &p);
                    }
                } else if right {
                    self.edit(app, ctx, &p, false);
                } else if live {
                    if let Err(e) = crate::files::edit::open_with_windows(Path::new(&p)) {
                        app.toast(ctx, e, true);
                    }
                }
            }
            Act::Back | Act::Forward => {
                let l = self.list(right);
                let to = if a == Act::Back { l.back.last() } else { l.forward.last() }.cloned();
                if let Some(p) = to {
                    self.go(right, &p);
                    self.nav[right as usize] = if a == Act::Back { Nav::Back } else { Nav::Forward };
                }
            }
            Act::Up => {
                let l = self.list(right);
                if let Some(p) = l.parent_of(&l.path.clone()) {
                    if app.demo {
                        demo::open(self, right, &p);
                    } else {
                        self.go(right, &p);
                    }
                }
            }
            Act::Refresh => self.refresh(right),
            Act::Stop => {
                if right {
                    if let Some(b) = &self.browser {
                        b.send(Cmd::Stop);
                    }
                } else {
                    self.local_gen += 1;
                    self.left.loading = None;
                }
            }
            Act::Transfer => self.transfer(app, ctx, !right, &names, None),
            Act::TransferAs => {
                let start = self.left.path.clone();
                if live && right {
                    if let Some(d) = rfd::FileDialog::new().set_title("Download to").set_directory(start).pick_folder() {
                        self.transfer(app, ctx, false, &names, Some(d.to_string_lossy().into_owned()));
                    }
                }
            }
            Act::Edit | Act::EditText => {
                if let Some(e) = one.filter(|e| !e.opens()) {
                    let p = self.list(right).full(&e.name);
                    if right {
                        self.edit(app, ctx, &p, a == Act::EditText);
                    } else if live {
                        let ed = if app.settings.editor.is_empty() { "notepad.exe".to_string() } else { app.settings.editor.clone() };
                        if let Err(e) = std::process::Command::new(ed.trim_matches('"')).arg(&p).spawn() {
                            app.toast(ctx, format!("Could not start the editor: {e}"), true);
                        }
                    }
                }
            }
            Act::Rename => {
                if let Some(e) = one {
                    self.dialog = Some(Dialog::name(dialogs::NameFor::Rename(e.name), right));
                }
            }
            Act::NewFolder => self.dialog = Some(Dialog::name(dialogs::NameFor::Folder, right)),
            Act::NewFile => self.dialog = Some(Dialog::name(dialogs::NameFor::File, right)),
            Act::Delete if !names.is_empty() => {
                let folders = self.list(right).picked().iter().filter(|e| e.is_dir()).count();
                self.dialog = Some(Dialog::Delete { right, names, folders });
            }
            Act::Delete => {}
            Act::Perms if right && !names.is_empty() && self.caps.chmod => {
                let sel: Vec<Entry> = self.right.picked().into_iter().cloned().collect();
                self.dialog = Some(Dialog::perms(&sel, &self.right.path));
            }
            Act::Perms => {}
            Act::Props => {
                if let Some(e) = one {
                    let path = self.list(right).full(&e.name);
                    if let (true, Some(b), true) = (right, &self.browser, e.is_link()) {
                        b.send(Cmd::Stat(path.clone()));
                    }
                    self.dialog = Some(Dialog::Props { entry: e, path, right, target: None, size: None });
                }
            }
            Act::CopyPath => {
                let l = self.list(right);
                let t: Vec<String> = if names.is_empty() { vec![l.path.clone()] } else { names.iter().map(|n| l.full(n)).collect() };
                ctx.copy_text(t.join("\r\n"));
                app.toast(ctx, if t.len() == 1 { "Path copied" } else { "Paths copied" }, false);
            }
            Act::CopyUrl => {
                let l = &self.right;
                let t: Vec<String> = if names.is_empty() { vec![url(&self.host, &l.path)] } else { names.iter().map(|n| url(&self.host, &l.full(n))).collect() };
                ctx.copy_text(t.join("\r\n"));
                app.toast(ctx, "Address copied (without the password)", false);
            }
            Act::Copy if !names.is_empty() => self.copy(app, ctx, right),
            Act::Copy => {}
            Act::Paste => self.paste(app, ctx, right),
            Act::SwitchPane => {
                if self.show_local {
                    self.on_right = !right;
                    self.list(!right).want_focus = true;
                }
            }
            Act::Find => {
                if right {
                    self.dialog = Some(Dialog::Find(dialogs::Find::new(self.right.path.clone())));
                }
            }
            Act::Drag => self.drag = Some(Drag { from_left: !right, names }),
            Act::ShowInExplorer => {
                if live {
                    let mut c = std::process::Command::new("explorer.exe");
                    match one {
                        Some(e) => c.arg("/select,").arg(self.left.full(&e.name)),
                        None => c.arg(&self.left.path),
                    };
                    let _ = c.spawn();
                }
            }
            Act::TogglePath => self.list(right).edit_path(),
        }
    }

    fn toggle_bookmark(&mut self, app: &mut App, right: bool, p: &str) {
        let toggle = |f: &mut crate::model::SiteFiles| {
            let b = if right { &mut f.bookmarks } else { &mut f.local_bookmarks };
            match b.iter().position(|x| x == p) {
                Some(i) => {
                    b.remove(i);
                }
                None => b.push(p.to_string()),
            }
        };
        toggle(&mut self.host.files);
        if let Some(h) = app.store.host_mut(&self.host.id) {
            toggle(&mut h.files);
            app.save_store();
        }
    }

    #[cfg(windows)]
    fn data_object(&self, app: &App, right: bool) -> Result<windows::Win32::System::Com::IDataObject, String> {
        use crate::files::dataobj;
        let l = if right { &self.right } else { &self.left };
        let sel: Vec<Entry> = l.picked().into_iter().cloned().collect();
        if right {
            let roots = sel.iter().map(|e| (l.full(&e.name), e.opens(), e.size, e.mtime)).collect();
            dataobj::server_files(Arc::new(dataobj::Remote::new(app.files.engine.clone(), &self.site(), roots)))
        } else {
            dataobj::local_files(sel.iter().map(|e| Path::new(&l.path).join(&e.name)).collect())
        }
    }

    fn copy(&mut self, app: &mut App, ctx: &egui::Context, right: bool) {
        if app.demo {
            return;
        }
        #[cfg(windows)]
        {
            let l = if right { &self.right } else { &self.left };
            let items = l.picked().iter().map(|e| (l.full(&e.name), e.opens(), e.size)).collect::<Vec<_>>();
            let n = items.len();
            match self.data_object(app, right).and_then(crate::files::dataobj::copy) {
                Ok(clip) => {
                    app.files.copied = Some(Copied { clip, site: right.then(|| self.site()), items });
                    app.toast(ctx, format!("{n} copied. Paste here or in Explorer."), false);
                }
                Err(e) => app.toast(ctx, e, true),
            }
        }
        #[cfg(not(windows))]
        let _ = (ctx, right);
    }

    fn paste(&mut self, app: &mut App, ctx: &egui::Context, right: bool) {
        if app.demo {
            return;
        }
        if let Some(c) = app.files.copied.as_ref().filter(|c| c.is_current()) {
            let site = c.site.clone();
            let items = c.items.clone();
            match (site, right) {
                (Some(s), false) => {
                    let dir = PathBuf::from(&self.left.path);
                    let jobs = items.into_iter().filter_map(|(p, folder, size)| Some(NewJob { up: false, local: rpath::local_child(&dir, rpath::name_of(&p))?, remote: p, folder, size, ..Default::default() })).collect();
                    // From whichever server it was copied.
                    app.files.engine.add(&s, jobs);
                    self.bottom.get_or_insert(Bottom::Queue);
                }
                (Some(_), true) => app.toast(ctx, "Files cannot be copied from server to server directly. Download them first.", false),
                (None, true) => self.upload_paths(app, ctx, items.into_iter().map(|i| i.0.into()).collect(), None),
                (None, false) => app.toast(ctx, "Use Explorer to copy files within this PC.", false),
            }
            return;
        }
        #[cfg(windows)]
        {
            let files = crate::files::dataobj::copied_files();
            if files.is_empty() {
                return;
            }
            if right {
                self.upload_paths(app, ctx, files, None);
            } else {
                app.toast(ctx, "Use Explorer to copy files within this PC.", false);
            }
        }
    }

    // ---- Drag and drop ------------------------------------------------------------------

    /// Where something would go if dropped at `p`: side, and folder if not the open one.
    fn drop_at(&self, p: Pos2) -> Option<(bool, Option<String>)> {
        for (right, l) in [(true, &self.right), (false, &self.left)] {
            if (right || self.show_local) && l.area.contains(p) && !l.path.is_empty() {
                let folder = l.row_at(p).map(|i| &l.entries[i as usize]).filter(|e| e.opens()).map(|e| l.full(&e.name));
                return Some((right, folder));
            }
        }
        None
    }

    fn dragging(&mut self, app: &mut App, ctx: &egui::Context) {
        let Some(d) = &self.drag else { return };
        let (pos, down, esc) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down(), i.key_pressed(egui::Key::Escape)));
        if esc {
            self.drag = None;
            return;
        }
        let from_left = d.from_left;
        let outside = pos.is_none_or(|p| !ctx.screen_rect().contains(p)) || os::left_window(app.hwnd());
        if down && outside && !app.demo {
            // The system takes over: Explorer, the desktop and other programs.
            self.drag = None;
            #[cfg(windows)]
            match self.data_object(app, !from_left) {
                Ok(o) => {
                    crate::files::dataobj::drag(&o);
                    app.files.release_pointer = true;
                }
                Err(e) => app.toast(ctx, e, true),
            }
            return;
        }
        let target = pos.and_then(|p| self.drop_at(p));
        if down {
            let p = super::theme::pal_ctx(ctx);
            let names = &self.drag.as_ref().expect("checked").names;
            let what = if names.len() == 1 { names[0].clone() } else { format!("{} items", names.len()) };
            let does = match &target {
                Some((r, f)) if *r == from_left => Some((if from_left { "Upload to" } else { "Download to" }, f.clone().unwrap_or_else(|| if *r { self.right.path.clone() } else { self.left.path.clone() }))),
                Some((r, Some(f))) if names.iter().all(|n| self.list_ref(*r).full(n) != *f) => Some(("Move to", f.clone())),
                _ => None,
            };
            ctx.set_cursor_icon(if does.is_some() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::NoDrop });
            if let Some(at) = pos {
                egui::Area::new(egui::Id::new("files-drag")).order(egui::Order::Tooltip).fixed_pos(at + vec2(14.0, 12.0)).interactable(false).show(ctx, |ui| {
                    Frame::new().fill(p.card).stroke(Stroke::new(1.0_f32, p.accent)).corner_radius(8).inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
                        ui.set_max_width(320.0);
                        super::rtl::label(ui, &what, 13.5, p.text);
                        if let Some((verb, to)) = does {
                            super::rtl::label(ui, &format!("{verb} {to}"), 12.0, p.muted);
                        }
                    });
                });
            }
            return;
        }
        let Some(d) = self.drag.take() else { return };
        match target {
            Some((r, folder)) if r == from_left => self.transfer(app, ctx, from_left, &d.names, folder),
            Some((r, Some(folder))) if d.names.iter().all(|n| self.list_ref(r).full(n) != folder) => {
                self.dialog = Some(Dialog::Move { right: r, names: d.names, to: folder });
            }
            _ => {}
        }
    }

    fn list_ref(&self, right: bool) -> &List {
        if right {
            &self.right
        } else {
            &self.left
        }
    }

    // ---- Layout -------------------------------------------------------------------------

    pub fn show(&mut self, app: &mut App, ui: &mut Ui) {
        let p = pal(ui);
        let ctx = ui.ctx().clone();
        let mut acts: Vec<(Act, bool)> = Vec::new();
        Frame::new().fill(p.bg).inner_margin(Margin { left: 10, right: 10, top: 6, bottom: 6 }).show(ui, |ui| {
            self.top_bar(app, ui, &mut acts);
            self.running(ui);
            let bottom_id = egui::Id::new(("files-bottom", self.id));
            if self.bottom.is_some() {
                egui::TopBottomPanel::bottom(bottom_id).resizable(true).default_height(190.0).height_range(110.0..=(ui.available_height() * 0.6).max(120.0)).frame(Frame::new().inner_margin(Margin { top: 6, ..Default::default() })).show_inside(ui, |ui| {
                    queue::bottom(self, app, ui);
                });
            }
            let full = ui.available_rect_before_wrap();
            let both = self.show_local && full.width() > 420.0;
            let gap = 10.0;
            let lw = if both { ((full.width() - gap) * self.split).clamp(200.0, full.width() - 210.0) } else { 0.0 };
            // Something from Explorer hovers over the window.
            let outside = if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
                ctx.request_repaint();
                os::cursor(app.hwnd(), &ctx)
            } else {
                None
            };
            let inside = self.drag.as_ref().and_then(|d| ctx.input(|i| i.pointer.latest_pos()).map(|p| (d.from_left, p)));
            if both {
                let r = Rect::from_min_size(full.min, vec2(lw, full.height()));
                self.pane(app, ui, r, false, inside.map(|x| x.1), &mut acts);
                let grip = Rect::from_min_size(full.min + vec2(lw, 0.0), vec2(gap, full.height()));
                let g = ui.interact(grip, ui.id().with("split"), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                if g.dragged() {
                    self.split = (self.split + g.drag_delta().x / full.width()).clamp(0.2, 0.8);
                }
            }
            let x = if both { lw + gap } else { 0.0 };
            let r = Rect::from_min_max(full.min + vec2(x, 0.0), full.max);
            self.pane(app, ui, r, true, outside.or(inside.map(|x| x.1)), &mut acts);
        });
        for (a, right) in acts {
            self.act(app, &ctx, a, right);
        }
        self.dragging(app, &ctx);
    }

    fn top_bar(&mut self, app: &mut App, ui: &mut Ui, acts: &mut Vec<(Act, bool)>) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (c, t) = match &self.link {
                Link::Connecting => (0, "Connecting…"),
                Link::Ready => (1, "Connected"),
                Link::Closed(_) => (2, "Not connected"),
            };
            widgets::dot(ui, widgets::status_dot_color(c, &p), 8.0);
            let who = if app.settings.privacy { self.host.display_name() } else { self.host.target() };
            ui.label(RichText::new(who).font(semibold(13.5))).on_hover_text(t);
            security_mark(ui, self.host.protocol);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let s = queue::counts(app);
                let label = if s.0 > 0 { format!("Transfers ({})", s.0) } else { "Transfers".into() };
                let open = matches!(self.bottom, Some(Bottom::Queue | Bottom::Failed | Bottom::Done));
                if widgets::chip(ui, &Icon::SWITCH.with(&label), open, (s.1 > 0).then_some(p.danger)).on_hover_text("Show or hide the transfer queue").clicked() {
                    self.bottom = if open { None } else { Some(if s.1 > 0 && s.0 == 0 { Bottom::Failed } else { Bottom::Queue }) };
                }
                let log = self.bottom == Some(Bottom::Log);
                if widgets::chip(ui, &Icon::LIST.with("Log"), log, None).on_hover_text("What HostForge and the server said to each other").clicked() {
                    self.bottom = if log { None } else { Some(Bottom::Log) };
                }
                if widgets::chip(ui, &Icon::SYNC.with("Compare…"), false, None).on_hover_text("Compare both folders and make them equal").clicked() {
                    self.dialog = Some(Dialog::Sync(Box::new(sync::Sync::new(self))));
                }
                if widgets::chip(ui, &Icon::SEARCH.with("Find…"), false, None).on_hover_text("Find files on the server by name (F3)").clicked() {
                    acts.push((Act::Find, true));
                }
                if widgets::chip(ui, &Icon::PC.with("This PC"), self.show_local, None).on_hover_text("Show or hide the files of this PC").clicked() {
                    self.show_local = !self.show_local;
                }
            });
        });
        ui.add_space(2.0);
    }

    /// Deleting, changing permissions… with progress and a way to stop.
    fn running(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        for t in &self.tasks {
            let pr = &t.handle.progress;
            Frame::new().fill(p.card).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(8).inner_margin(Margin::symmetric(10, 4)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                    ui.label(RichText::new(format!("{}: {}", t.title, pr.count.load(std::sync::atomic::Ordering::Relaxed))).size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, "Stop").clicked() {
                            pr.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        let now = pr.now.lock().unwrap().clone();
                        super::rtl::label(ui, &now, 12.0, p.muted);
                    });
                });
            });
        }
    }

    fn pane(&mut self, app: &mut App, ui: &mut Ui, rect: Rect, right: bool, drop: Option<Pos2>, acts: &mut Vec<(Act, bool)>) {
        let p = pal(ui);
        let id = egui::Id::new(("files-pane", self.id, right));
        let over = drop.is_some_and(|d| self.list_ref(right).area.contains(d));
        let has_focus = ui.memory(|m| m.has_focus(id));
        let edge = if over { p.accent } else if has_focus { p.accent.gamma_multiply(0.6) } else { p.border };
        ui.painter().rect(rect, 10.0, p.card, Stroke::new(1.0_f32, edge), egui::StrokeKind::Inside);
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("pane", right)).max_rect(rect.shrink(8.0)).layout(Layout::top_down(Align::Min)));
        let ui = &mut child;
        ui.set_clip_rect(rect.shrink(1.0).intersect(ui.clip_rect()));
        ui.spacing_mut().item_spacing.y = 4.0;
        let mut out = Out::default();
        let blocked = self.dialog.is_some() || app.dialog.is_some() || app.editor.is_some() || !app.prompts.is_empty() || queue::asks(app);
        let marks = if right { self.host.files.bookmarks.clone() } else { self.host.files.local_bookmarks.clone() };
        let mut toggle = None;
        let demo = app.demo;
        let here = self.list_ref(right).path.clone();
        self.list(right).path_bar(ui, &mut out, |ui, out| {
            let ic = if right { Icon::STAR } else { Icon::DRIVE };
            let tip = if right { "Bookmarks of this server" } else { "Drives, folders and bookmarks" };
            let on = marks.contains(&here);
            let glyph = if right && on { Icon::STAR_ON } else { ic };
            let b = ui.menu_button(RichText::new(glyph.glyph()).size(14.0).color(if on && right { p.accent } else { p.muted }), |ui| {
                ui.set_min_width(230.0);
                if !right && !demo {
                    for d in crate::files::local::drives() {
                        let d = d.to_string_lossy().into_owned();
                        if item(ui, Icon::DRIVE, &d, "", true) {
                            out.go = Some(d);
                        }
                    }
                    ui.separator();
                    for (n, d) in crate::files::local::places() {
                        if item(ui, Icon::FOLDER, n, "", true) {
                            out.go = Some(d.to_string_lossy().into_owned());
                        }
                    }
                    ui.separator();
                }
                if right && item(ui, Icon::SERVER, "Start folder", "", true) {
                    out.go = Some("~".into());
                }
                for m in &marks {
                    if item(ui, Icon::STAR_ON, m, "", true) {
                        out.go = Some(m.clone());
                    }
                }
                if item(ui, Icon::STAR, if on { "Remove this folder's bookmark" } else { "Bookmark this folder" }, "", !here.is_empty()) {
                    toggle = Some(here.clone());
                }
            });
            b.response.on_hover_text(tip);
        });
        if let Some(t) = toggle {
            self.toggle_bookmark(app, right, &t);
        }
        // Rows, then one line below them.
        let foot = 32.0;
        let r = ui.available_rect_before_wrap();
        let rows = Rect::from_min_max(r.min, egui::pos2(r.right(), (r.bottom() - foot).max(r.top() + 40.0)));
        let mut body = ui.new_child(egui::UiBuilder::new().id_salt("rows").max_rect(rows).layout(Layout::top_down(Align::Min)));
        body.set_clip_rect(rows.intersect(ui.clip_rect()));
        let active = self.on_right == right;
        let caps = self.caps;
        let closed = right && matches!(self.link, Link::Closed(_));
        if closed {
            self.closed(app, &mut body);
        } else {
            self.list(right).rows(&mut body, id, active, drop, blocked, &mut out, |ui, l, out| menu(ui, l, out, right, caps));
        }
        let fr = Rect::from_min_max(egui::pos2(r.left(), rows.bottom() + 3.0), r.max);
        let mut f = ui.new_child(egui::UiBuilder::new().id_salt("foot").max_rect(fr).layout(Layout::left_to_right(Align::Center)));
        if !closed {
            let l = self.list_ref(right);
            let n = l.picked().len();
            f.add_space(4.0);
            f.label(RichText::new(l.count_text()).size(12.5).color(p.muted));
            let ready = !self.right.path.is_empty() && !self.left.path.is_empty();
            f.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (ic, t, tip) = if right { (Icon::DOWNLOAD, "Download", format!("To {}", self.left.path)) } else { (Icon::UPLOAD, "Upload", format!("To {}", self.right.path)) };
                if widgets::primary_button(ui, &ic.with(t), n > 0 && ready).on_hover_text(tip + "  (F6)").clicked() {
                    out.acts.push(Act::Transfer);
                }
                if fr.width() > 330.0 && widgets::icon_button(ui, Icon::NEW_FOLDER, "New folder (F7)").clicked() {
                    out.acts.push(Act::NewFolder);
                }
            });
        }
        if out.focused {
            self.on_right = right;
        }
        if let Some(g) = out.go {
            if app.demo {
                demo::open(self, right, &g);
            } else {
                self.go(right, &g);
            }
            self.list(right).want_focus = true;
        }
        acts.extend(out.acts.into_iter().map(|a| (a, right)));
    }

    fn closed(&mut self, app: &mut App, ui: &mut Ui) {
        let p = pal(ui);
        let Link::Closed(why) = self.link.clone() else { return };
        self.right.area = Rect::NOTHING;
        ui.vertical_centered(|ui| {
            ui.add_space(36.0);
            ui.label(RichText::new(Icon::PLUG.glyph()).size(30.0).color(p.faint));
            ui.add_space(4.0);
            ui.label(RichText::new("Not connected").font(semibold(17.0)));
            ui.scope(|ui| {
                ui.set_max_width((ui.available_width() - 40.0).min(460.0));
                ui.add(egui::Label::new(RichText::new(why).color(p.muted)).wrap());
            });
            ui.add_space(10.0);
            if widgets::primary_button(ui, &Icon::RESTART.with("Connect again"), true).clicked() {
                self.reconnect(app);
            }
        });
    }

    /// Uses the host's settings as they are now.
    pub fn reconnect(&mut self, app: &mut App) {
        if let Some(h) = app.store.host(&self.host.id) {
            self.host = h.clone();
        }
        let path = self.right.path.clone();
        app.files.engine.retry_site(&self.host.id);
        match app.connector(&self.host) {
            Ok(c) => {
                let local = self.left.path.clone();
                self.link = Link::Connecting;
                self.start(c, app.notify.clone());
                if !path.is_empty() {
                    self.list_remote(path, true);
                }
                if !local.is_empty() {
                    self.list_local(local, true);
                }
            }
            Err(e) => self.link = Link::Closed(e),
        }
    }
}

/// The status bar of a tab that shows only files.
pub fn status(app: &App, ui: &mut Ui, tab: usize) {
    let p = pal(ui);
    let Some(v) = app.tabs.get(tab).and_then(|t| t.files.as_ref()) else { return };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let (c, t) = match &v.link {
            Link::Connecting => (0, "Connecting…"),
            Link::Ready => (1, "Connected"),
            Link::Closed(_) => (2, "Not connected"),
        };
        widgets::dot(ui, widgets::status_dot_color(c, &p), 8.0);
        ui.label(RichText::new(t).size(12.0).color(p.muted));
        for e in app.files.edits.list.iter().filter(|e| e.site == v.host.id).take(3) {
            ui.label(RichText::new(Icon::EDIT.with(rpath::name_of(&e.remote))).size(12.0).color(p.muted)).on_hover_text("Open in an editor. It is uploaded when you save it.");
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| speed_label(app, ui));
    });
}

/// `2 transfers · ↓ 11 MB/s · 1 min left`, when something runs.
pub fn speed_label(app: &App, ui: &mut Ui) {
    if let Some(t) = queue::short(app) {
        ui.label(RichText::new(t).size(12.0).color(pal(ui).muted));
    }
}

/// A lock, or a clear warning.
fn security_mark(ui: &mut Ui, pr: Protocol) {
    let p = pal(ui);
    let (icon, text, color, tip) = match pr {
        Protocol::Ssh => (Icon::LOCK, "SFTP", p.muted, "Encrypted (SSH)"),
        Protocol::FtpsExplicit | Protocol::FtpsImplicit => (Icon::LOCK, "FTPS", p.muted, "Commands and files are encrypted (TLS)"),
        Protocol::Ftp => (Icon::WARNING, "Not encrypted", p.warn, "Plain FTP: anyone on the way can read the password and the files. Use SFTP or FTPS if the server offers it."),
    };
    let warn = pr == Protocol::Ftp;
    let fill = if warn { p.warn.gamma_multiply(if p.dark { 0.18 } else { 0.12 }) } else { Color32::TRANSPARENT };
    Frame::new().fill(fill).corner_radius(10).inner_margin(Margin::symmetric(8, 2)).show(ui, |ui| ui.label(RichText::new(icon.with(text)).size(12.0).color(color))).inner.on_hover_text(tip);
}

fn menu(ui: &mut Ui, l: &List, out: &mut Out, right: bool, caps: Caps) {
    ui.set_min_width(250.0);
    ui.spacing_mut().item_spacing.y = 2.0;
    let sel = l.picked();
    let one = if let [e] = sel[..] { Some(e) } else { None };
    let any = !sel.is_empty();
    let mut add = |ui: &mut Ui, ic, t: &str, key: &str, on: bool, a: Act| {
        if item(ui, ic, t, key, on) {
            out.acts.push(a);
        }
    };
    if any {
        let file = one.is_some_and(|e| !e.opens());
        if one.is_some() {
            add(ui, if file { Icon::DOCUMENT } else { Icon::FOLDER }, "Open", "Enter", true, Act::Open);
        }
        if file {
            add(ui, Icon::EDIT, "Edit as text", "", true, Act::EditText);
        }
        if right {
            add(ui, Icon::DOWNLOAD, "Download", "F6", true, Act::Transfer);
            add(ui, Icon::DOWNLOAD, "Download to…", "", true, Act::TransferAs);
        } else {
            add(ui, Icon::UPLOAD, "Upload", "F6", true, Act::Transfer);
        }
        ui.separator();
        add(ui, Icon::COPY, "Copy", "Ctrl+C", true, Act::Copy);
    }
    if right {
        add(ui, Icon::PASTE, "Paste files", "Ctrl+V", true, Act::Paste);
    }
    if any {
        add(ui, Icon::LINK, "Copy path", "", true, Act::CopyPath);
        if right {
            add(ui, Icon::GLOBE, "Copy address (URL)", "", true, Act::CopyUrl);
        }
        ui.separator();
        add(ui, Icon::RENAME, "Rename…", "F2", one.is_some(), Act::Rename);
        add(ui, Icon::DELETE, "Delete…", "Del", true, Act::Delete);
        if right && caps.chmod {
            add(ui, Icon::LOCK, "Permissions…", "", true, Act::Perms);
        }
        add(ui, Icon::INFO, "Properties", "Alt+Enter", one.is_some(), Act::Props);
    }
    ui.separator();
    add(ui, Icon::NEW_FOLDER, "New folder…", "F7", true, Act::NewFolder);
    add(ui, Icon::DOCUMENT, "New file…", "", true, Act::NewFile);
    if right {
        add(ui, Icon::SEARCH, "Find on the server…", "F3", true, Act::Find);
    } else {
        add(ui, Icon::FOLDER, "Show in Explorer", "", true, Act::ShowInExplorer);
    }
    add(ui, Icon::REFRESH, "Refresh", "F5", true, Act::Refresh);
}

/// `sftp://user@host:port/path`, never with a password.
pub fn url(h: &Host, path: &str) -> String {
    let esc = |s: &str, keep: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || keep.as_bytes().contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    let user = if h.username.is_empty() || h.files.anonymous { String::new() } else { format!("{}@", esc(&h.username, "-._~")) };
    let port = if h.port == h.protocol.default_port() { String::new() } else { format!(":{}", h.port) };
    let host = if h.address.contains(':') { format!("[{}]", h.address) } else { h.address.clone() };
    format!("{}://{user}{host}{port}{}", h.protocol.scheme(), esc(path, "/-._~"))
}

fn run_do(app: &mut App, ctx: &egui::Context, d: Do) {
    match d {
        Do::Queue(site, job) => {
            app.files.engine.add(&site, vec![job]);
        }
        Do::Tell(t) => {
            let bad = t.contains("NOT") || t.contains("could not") || t.contains("Could not");
            app.toast(ctx, t, bad)
        }
    }
}

// ---- What the app calls ----------------------------------------------------------------------

impl App {
    /// The way to a site, shared by all its tabs and transfers.
    pub fn connector(&mut self, h: &Host) -> Result<Arc<Connector>, String> {
        let chain = self.chain_for(h)?;
        let max = if h.files.transfers > 0 { h.files.transfers } else { self.settings.transfers_per_site } as usize;
        let known = self.files.conns.get(&h.id).filter(|c| c.same(&chain)).cloned();
        let c = match known {
            Some(c) => c,
            None => {
                let c = Connector::new(chain, self.known.clone(), self.files.certs.clone(), self.notify.clone())?;
                self.files.conns.insert(h.id.clone(), c.clone());
                c
            }
        };
        self.files.engine.register(&h.id, c.clone(), max);
        self.apply_limits();
        Ok(c)
    }

    pub fn apply_limits(&self) {
        let s = &self.settings;
        self.files.engine.set_max(s.transfers_total as usize);
        self.files.engine.limits(s.limit_up as u64 * 1024, s.limit_down as u64 * 1024);
    }

    fn files_view(&mut self, h: &Host) -> FilesView {
        let live = self.tabs.iter().flat_map(|t| &t.panes).filter(|p| p.host.id == h.id && p.live()).find_map(|p| p.conn.clone());
        let id = self.id();
        let mut v = FilesView::new(id, h, self.settings.files_hidden);
        if self.demo {
            demo::fill(&mut v);
            return v;
        }
        match self.connector(h) {
            Ok(c) => {
                // An open terminal's connection carries the browsing: no second sign-in.
                if let Some(live) = live {
                    c.adopt(live);
                }
                v.start(c, self.notify.clone())
            }
            Err(e) => v.link = Link::Closed(e),
        }
        v
    }

    /// Opens a host's files in a tab of their own.
    pub fn open_files(&mut self, h: &Host) {
        let v = self.files_view(h);
        if let Some(s) = self.store.host_mut(&h.id) {
            s.last_used = crate::model::now();
        }
        self.tabs.push(super::app::Tab::files_only(v));
        self.active = Some(self.tabs.len() - 1);
        self.save_store();
    }

    /// Shows or hides the files beside a tab's terminal.
    pub fn toggle_files(&mut self, tab: usize) {
        let Some(t) = self.tabs.get(tab) else { return };
        if t.panes.is_empty() {
            return;
        }
        if t.files.is_some() {
            self.tabs[tab].files = None;
            self.focus_terminal = true;
            return;
        }
        let Some((h, live)) = t.focused().map(|p| (p.host.clone(), p.live())) else { return };
        if !live {
            self.tabs[tab].want_files = true;
            return;
        }
        let mut v = self.files_view(&h);
        v.show_local = false;
        self.tabs[tab].files = Some(Box::new(v));
    }

    /// After the start: transfers of last time wait for their site.
    pub fn files_started(&mut self) {
        if self.demo {
            return;
        }
        self.apply_limits();
        let mut names = Vec::new();
        for id in self.files.engine.missing_sites() {
            match self.store.host(&id) {
                Some(h) => names.push(h.display_name()),
                None => self.files.engine.forget_site(&id),
            }
        }
        if !names.is_empty() {
            self.toasts.push(super::app::Toast { text: format!("Unfinished transfers are waiting. They go on when you open the files of {}.", names.join(", ")), error: false, until: 15.0 });
        }
    }

    /// What closing HostForge would interrupt, in words.
    pub fn files_running(&self) -> Option<String> {
        if self.demo {
            return None;
        }
        let mut t = Vec::new();
        let n = self.files.engine.active();
        if n > 0 && self.settings.confirm_close {
            t.push(format!("{n} transfer(s) are running. They go on where they stopped when you open the host's files again."));
        }
        if self.tabs.iter().filter_map(|t| t.files.as_ref()).any(|f| f.busy()) {
            t.push("Files on a server are still being changed. That stops in the middle.".into());
        }
        let u = self.files.edits.unsent();
        if !u.is_empty() {
            let names: Vec<&str> = u.iter().map(|e| rpath::name_of(&e.remote)).collect();
            t.push(format!("Changes that are NOT on the server yet: {}. The edited copies are kept on this PC.", names.join(", ")));
        }
        (!t.is_empty()).then(|| t.join("\n\n"))
    }

    /// The host was deleted.
    pub fn forget_files(&mut self, id: &str) {
        self.files.conns.remove(id);
        self.files.engine.forget_site(id);
    }

    /// Dialogs of the open tab, then the question about existing files.
    pub fn files_questions(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() || !self.prompts.is_empty() || self.editor.is_some() {
            return;
        }
        if let Some(a) = self.active.filter(|a| self.tabs.get(*a).and_then(|t| t.files.as_ref()).is_some_and(|f| f.dialog.is_some())) {
            self.files_dialog(ctx, a);
            return;
        }
        conflict(self, ctx);
    }

    /// Demo views for pictures.
    pub fn pose_files(&mut self, view: &str) {
        if !self.demo {
            return;
        }
        let host = self.store.host(if view == "files-log" { "shop" } else if view == "files-ftp" { "scanner" } else { "web1" }).cloned().unwrap_or_default();
        self.files.demo_queue = Some(demo::Queue::new(view == "files-conflict"));
        if view == "files-beside" {
            self.connect(&host);
            self.side_open = false;
            self.toggle_files(0);
        } else {
            self.open_files(&host);
        }
        if let Some(v) = self.tabs[0].files.as_mut() {
            demo::pose(v, view);
        }
    }

    pub fn poll_files(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        // Questions of connections.
        let conns: Vec<(String, Arc<Connector>)> = self.files.conns.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
        for (id, c) in conns {
            for ev in c.poll() {
                let tab = self.tabs.iter().filter_map(|t| t.files.as_ref()).find(|v| v.host.id == id).map_or(0, |v| v.id);
                self.site_event(tab, c.host(), ev);
            }
        }
        for ev in self.files.engine.events() {
            match ev {
                QEvent::AllDone(f) => {
                    if self.settings.transfer_notice {
                        queue::finished(self, ctx, f);
                    }
                }
                QEvent::Remote(site, folder) => {
                    for v in self.tabs.iter_mut().filter_map(|t| t.files.as_mut()).filter(|v| v.host.id == site && v.right.path == folder) {
                        v.touched(true, now);
                    }
                }
                QEvent::Local(folder) => {
                    for v in self.tabs.iter_mut().filter_map(|t| t.files.as_mut()).filter(|v| Path::new(&v.left.path) == folder) {
                        v.touched(false, now);
                    }
                }
                QEvent::Edit(id, r) => {
                    if let Some(d) = self.files.edits.finished(id, r) {
                        run_do(self, ctx, d);
                    }
                }
            }
        }
        for d in self.files.edits.poll() {
            run_do(self, ctx, d);
        }
        if !self.files.edits.list.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        for i in 0..self.tabs.len() {
            if let Some(mut v) = self.tabs[i].files.take() {
                v.poll(self, ctx);
                if let Some(t) = self.tabs.get_mut(i) {
                    t.files = Some(v);
                }
            }
        }
        if self.files.store_dirty.is_some_and(|t| now > t) {
            self.files.store_dirty = None;
            self.save_store();
        } else if self.files.store_dirty.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
    }

    /// Files dropped on the window by another program.
    pub fn drop_on_files(&mut self, ctx: &egui::Context, tab: usize, paths: Vec<PathBuf>) {
        let at = os::cursor(self.hwnd(), ctx);
        if let Some(mut v) = self.tabs[tab].files.take() {
            v.upload_paths(self, ctx, paths, at);
            self.tabs[tab].files = Some(v);
        }
    }

    pub fn show_files(&mut self, ui: &mut Ui, tab: usize) {
        if let Some(mut v) = self.tabs[tab].files.take() {
            v.show(self, ui);
            if let Some(t) = self.tabs.get_mut(tab) {
                t.files = Some(v);
            }
        }
    }

    pub fn files_dialog(&mut self, ctx: &egui::Context, tab: usize) {
        if let Some(mut v) = self.tabs[tab].files.take() {
            dialogs::show(&mut v, self, ctx);

            if let Some(t) = self.tabs.get_mut(tab) {
                t.files = Some(v);
            }
        }
    }

    /// Everything that must be on the disk before HostForge ends.
    pub fn end_files(&mut self) {
        if self.demo {
            return;
        }
        self.files.copied = None;
        self.files.engine.pause_all(true);
        self.files.engine.save();
        self.files.edits.end();
        if self.files.store_dirty.take().is_some() {
            self.save_store();
        }
    }
}
