//! The whole window without a screen: egui gets invented key presses and mouse
//! moves, the servers run on 127.0.0.1, all files are in temporary folders.

use super::*;
use crate::files::testftp::{self, Options, TestFtp};
use crate::testserver;
use crate::ui::app::Options as AppOptions;
use eframe::App as _;
use egui::{Event, Key, Modifiers, PointerButton, RawInput};


#[test]
fn addresses_without_secrets() {
    let mut h = Host { address: "ftp.example.com".into(), port: 21, username: "a@b".into(), protocol: Protocol::FtpsExplicit, ..Default::default() };
    assert_eq!(url(&h, "/web/my file#1.txt"), "ftpes://a%40b@ftp.example.com/web/my%20file%231.txt");
    h.port = 2121;
    h.files.anonymous = true;
    assert_eq!(url(&h, "/سڵاو"), "ftpes://ftp.example.com:2121/%D8%B3%DA%B5%D8%A7%D9%88");
}

struct Win {
    ctx: egui::Context,
    app: App,
    frame: eframe::Frame,
    time: f64,
    pos: Pos2,
    /// The data folder is one for the process: one window at a time.
    _turn: std::sync::MutexGuard<'static, ()>,
}

/// One data folder for all window tests of this process.
fn home() -> PathBuf {
    static H: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    H.get_or_init(|| {
        let d = testserver::temp_dir("window-home");
        std::env::set_var("HOSTFORGE_HOME", &d);
        d
    })
    .clone()
}

impl Win {
    fn new() -> Win {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        for f in std::fs::read_dir(home()).unwrap().flatten() {
            let _ = std::fs::remove_file(f.path());
        }
        let ctx = egui::Context::default();
        let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), AppOptions::default());
        let mut w = Win { ctx, app, frame: eframe::Frame::_new_kittest(), time: 1.0, pos: Pos2::ZERO, _turn: turn };
        w.app.dialog = None;
        w.step(vec![], Modifiers::NONE);
        w
    }
    fn step(&mut self, events: Vec<Event>, modifiers: Modifiers) {
        self.time += 0.016;
        let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))), time: Some(self.time), events, modifiers, focused: true, ..Default::default() };
        self.app.raw_input_hook(&self.ctx.clone(), &mut raw);
        let (app, frame) = (&mut self.app, &mut self.frame);
        let _ = self.ctx.run(raw, |ctx| app.update(ctx, frame));
    }
    fn key(&mut self, key: Key, m: Modifiers) {
        for pressed in [true, false] {
            self.step(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: m }], m);
        }
        self.step(vec![], Modifiers::NONE);
    }
    fn text(&mut self, t: &str) {
        self.step(vec![Event::Text(t.into())], Modifiers::NONE);
    }
    fn move_to(&mut self, p: Pos2) {
        self.pos = p;
        self.step(vec![Event::PointerMoved(p)], Modifiers::NONE);
    }
    fn button(&mut self, pressed: bool) {
        self.step(vec![Event::PointerButton { pos: self.pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }], Modifiers::NONE);
    }
    fn until(&mut self, what: &str, mut f: impl FnMut(&App) -> bool) {
        let t = std::time::Instant::now();
        while !f(&self.app) {
            assert!(t.elapsed().as_secs() < 30, "timed out: {what}; toasts {:?}", self.app.toasts.iter().map(|t| &t.text).collect::<Vec<_>>());
            self.step(vec![], Modifiers::NONE);
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    }
    fn view(&self) -> &FilesView {
        view(&self.app)
    }
    fn focus(&mut self, right: bool) {
        self.app.tabs[0].files.as_mut().unwrap().list(right).want_focus = true;
        self.step(vec![], Modifiers::NONE);
        self.step(vec![], Modifiers::NONE);
    }
    fn row(&self, right: bool, name: &str) -> Pos2 {
        let l = self.view().list_ref(right);
        (0..200).map(|n| egui::pos2(l.area.left() + 60.0, l.area.top() + 3.0 + n as f32 * 10.0)).find(|p| l.row_at(*p).is_some_and(|i| l.entries[i as usize].name == name)).unwrap_or_else(|| panic!("no row {name}"))
    }
}

fn view(a: &App) -> &FilesView {
    a.tabs[0].files.as_ref().unwrap()
}
fn names(l: &List) -> Vec<String> {
    l.entries.iter().map(|e| e.name.clone()).collect()
}
fn has(l: &List, n: &str) -> bool {
    l.entries.iter().any(|e| e.name == n)
}

struct Place {
    dir: PathBuf,
    here: PathBuf,
    there: PathBuf,
    host: Host,
    _srv: TestFtp,
}
impl Drop for Place {
    fn drop(&mut self) {
        testserver::remove_dir(&self.dir);
    }
}

fn place(tag: &str) -> Place {
    let dir = testserver::temp_dir(tag);
    let (here, there) = (dir.join("here"), dir.join("there"));
    std::fs::create_dir_all(here.join("album/day 1")).unwrap();
    std::fs::create_dir_all(there.join("inbox")).unwrap();
    std::fs::write(here.join("album/day 1/سڵاو.txt"), "slaw").unwrap();
    std::fs::write(here.join("note.txt"), "a note").unwrap();
    std::fs::write(there.join("from server.txt"), "from the server").unwrap();
    std::fs::write(there.join("zebra.log"), "z").unwrap();
    let srv = runtime().block_on(testftp::start(Options::new(there.clone()))).unwrap();
    let mut host = Host { name: tag.into(), address: "127.0.0.1".into(), port: srv.port, username: testftp::USER.into(), protocol: Protocol::Ftp, ..Default::default() };
    host.files.local_dir = here.to_string_lossy().into_owned();
    Place { dir, here, there, host, _srv: srv }
}

fn open(p: &Place) -> Win {
    let mut w = Win::new();
    w.app.store.hosts.push(p.host.clone());
    w.app.vault.as_mut().unwrap().data.passwords.insert(p.host.id.clone(), testftp::PASSWORD.into());
    w.app.connect(&p.host);
    w.until("both folders", |a| view(a).left.loaded && view(a).right.loaded && view(a).link == Link::Ready);
    w.step(vec![], Modifiers::NONE);
    w
}

#[test]
fn a_session_with_keyboard_and_mouse() {
    let p = place("window");
    let mut w = open(&p);
    assert!(w.app.tabs[0].panes.is_empty(), "no terminal for an FTP host");
    assert_eq!(w.view().right.path, "/");

    // Tab changes sides; Ctrl+A and F6 upload everything here.
    w.focus(true);
    w.key(Key::Tab, Modifiers::NONE);
    assert!(!w.view().on_right);
    w.key(Key::A, Modifiers::CTRL);
    assert_eq!(w.view().left.picked().len(), 2);
    w.key(Key::F6, Modifiers::NONE);
    w.until("the upload to show up", |a| has(&view(a).right, "album") && has(&view(a).right, "note.txt") && a.files.engine.idle());
    assert_eq!(std::fs::read_to_string(p.there.join("album/day 1/سڵاو.txt")).unwrap(), "slaw");

    // A new folder on the server.
    w.key(Key::Tab, Modifiers::NONE);
    w.key(Key::F7, Modifiers::NONE);
    w.text("new one");
    w.key(Key::Enter, Modifiers::NONE);
    w.until("the new folder", |a| has(&view(a).right, "new one") && view(a).right.loading.is_none());
    assert!(p.there.join("new one").is_dir());
    assert_eq!(w.view().right.picked()[0].name, "new one", "it is selected");

    // F2 renames it; the old name is selected in the field and typed over.
    w.key(Key::F2, Modifiers::NONE);
    w.text("renamed");
    w.key(Key::Enter, Modifiers::NONE);
    w.until("the new name", |a| has(&view(a).right, "renamed") && !has(&view(a).right, "new one") && view(a).right.loading.is_none());

    // Typing finds a name, Del asks, and Enter answers only the question.
    w.focus(true);
    w.text("z");
    assert_eq!(w.view().right.picked()[0].name, "zebra.log");
    w.key(Key::Delete, Modifiers::NONE);
    assert!(matches!(w.view().dialog, Some(Dialog::Delete { .. })) && p.there.join("zebra.log").exists());
    w.key(Key::Escape, Modifiers::NONE);
    assert!(w.view().dialog.is_none() && p.there.join("zebra.log").exists());
    w.focus(true);
    w.key(Key::Delete, Modifiers::NONE);
    w.key(Key::Enter, Modifiers::NONE);
    w.until("the deletion", |a| !has(&view(a).right, "zebra.log"));
    assert!(!p.there.join("zebra.log").exists() && w.app.files.edits.list.is_empty());

    // Dragging a server file over to this PC.
    let from = w.row(true, "from server.txt");
    let to = egui::pos2(w.view().left.area.center().x, w.view().left.area.bottom() - 10.0);
    w.move_to(from);
    w.button(true);
    w.move_to(from + vec2(-20.0, 5.0));
    w.move_to(to);
    assert!(w.view().drag.is_some());
    w.button(false);
    w.until("the download", |a| has(&view(a).left, "from server.txt") && a.files.engine.idle());
    assert_eq!(std::fs::read_to_string(p.here.join("from server.txt")).unwrap(), "from the server");

    // Dragging onto a folder of the same side moves, after a question.
    let (from, to) = (w.row(true, "note.txt"), w.row(true, "inbox"));
    w.move_to(from);
    w.button(true);
    w.move_to(from - vec2(0.0, 10.0));
    w.move_to(to);
    w.button(false);
    assert!(matches!(w.view().dialog, Some(Dialog::Move { .. })));
    w.key(Key::Enter, Modifiers::NONE);
    w.until("the move", |a| !has(&view(a).right, "note.txt"));
    assert!(p.there.join("inbox/note.txt").exists());

    // Double click opens a folder, Backspace leaves it, Alt+Left goes back in.
    w.move_to(w.row(true, "inbox"));
    for b in [true, false, true, false] {
        w.button(b);
    }
    w.until("the folder", |a| view(a).right.path == "/inbox");
    w.focus(true);
    w.key(Key::Backspace, Modifiers::NONE);
    w.until("the parent", |a| view(a).right.path == "/");
    assert_eq!(w.view().right.picked()[0].name, "inbox", "where we came from is selected");
    w.key(Key::ArrowLeft, Modifiers::ALT);
    w.until("back", |a| view(a).right.path == "/inbox");
    assert_eq!((w.view().right.back.len(), w.view().right.forward.len()), (1, 1));

    // Ctrl+L: a typed path.
    w.key(Key::L, Modifiers::CTRL);
    w.step(vec![Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::CTRL }], Modifiers::CTRL);
    w.text("/album/day 1");
    w.key(Key::Enter, Modifiers::NONE);
    w.until("the typed path", |a| view(a).right.path == "/album/day 1");
    assert_eq!(names(&w.view().right), ["سڵاو.txt"]);
    // A folder that is not there leaves us where we are.
    w.app.tabs[0].files.as_mut().unwrap().go(true, "/nowhere");
    w.until("the message", |a| a.toasts.iter().any(|t| t.text.contains("/nowhere")));
    assert_eq!(w.view().right.path, "/album/day 1");

    // The last folders are remembered, and used by the next tab.
    w.app.end_files();
    let kept = w.app.store.host(&p.host.id).unwrap().clone();
    assert_eq!((kept.files.last_remote.as_str(), kept.files.last_local.as_str()), ("/album/day 1", &*p.here.to_string_lossy()));
    std::fs::remove_dir_all(p.there.join("album/day 1")).unwrap();
    w.app.close_tab(0);
    w.app.files.engine.pause_all(false);
    w.app.connect(&kept);
    w.until("the nearest folder", |a| view(a).right.loaded);
    assert_eq!(w.view().right.path, "/album", "politely one level up");
}

#[test]
fn existing_files_ask_and_dialogs_keep_the_keys() {
    let p = place("window-ask");
    let mut w = open(&p);
    std::fs::write(p.there.join("note.txt"), "older and longer").unwrap();
    w.focus(false);
    w.text("note");
    w.key(Key::F6, Modifiers::NONE);
    w.until("the question", |a| a.files.engine.first_ask().is_some());
    w.step(vec![], Modifiers::NONE);
    // Keys do not reach the files behind the question.
    w.key(Key::Delete, Modifiers::NONE);
    assert!(w.view().dialog.is_none());
    let id = w.app.files.engine.first_ask().unwrap().job.id;
    w.app.files.engine.answer(id, Some(crate::files::transfer::Rule::Overwrite), false);
    w.until("the overwritten file", |a| a.files.engine.idle());
    assert_eq!(std::fs::read_to_string(p.there.join("note.txt")).unwrap(), "a note");

    // Compare: nothing happens before the last button.
    w.key(Key::Escape, Modifiers::NONE);
    let s = sync::Sync::new(w.view());
    w.app.tabs[0].files.as_mut().unwrap().dialog = Some(Dialog::Sync(Box::new(s)));
    w.step(vec![], Modifiers::NONE);
    assert!(matches!(w.view().dialog, Some(Dialog::Sync(_))));
}

#[test]
fn files_beside_a_terminal_use_its_connection() {
    let dir = testserver::temp_dir("window-ssh");
    std::fs::write(dir.join("hello.txt"), "hi").unwrap();
    let srv = runtime().block_on(testserver::start(testserver::Config::new(dir.clone()))).unwrap();
    let h = Host { name: "ssh".into(), address: "127.0.0.1".into(), port: srv.port, username: testserver::USER.into(), ..Default::default() };
    let mut w = Win::new();
    w.app.store.hosts.push(h.clone());
    w.app.vault.as_mut().unwrap().data.passwords.insert(h.id.clone(), testserver::PASSWORD.into());
    w.app.connect(&h);
    // Asked for before the terminal is connected.
    w.app.toggle_files(0);
    w.until("the host key question", |a| !a.prompts.is_empty());
    w.app.prompts.front_mut().unwrap().answer(crate::ssh::Answer::Yes);
    w.until("the files beside it", |a| a.tabs[0].files.as_ref().is_some_and(|f| f.right.loaded));
    assert!(w.app.tabs[0].panes[0].live() && has(&w.view().right, "hello.txt"));
    assert!(w.app.prompts.is_empty(), "no second question");
    w.app.toggle_files(0);
    assert!(w.app.tabs[0].files.is_none() && w.app.tabs[0].panes[0].live());
    w.app.close_tab(0);
    testserver::remove_dir(&dir);
}

#[test]
fn fifty_thousand_rows_draw_fast() {
    let mut w = Win::new();
    w.app.demo = true;
    let host = Host { name: "many".into(), ..Default::default() };
    w.app.open_files(&host);
    demo::pose(w.app.tabs[0].files.as_mut().unwrap(), "files-50000");
    w.focus(true);
    let t = std::time::Instant::now();
    for _ in 0..60 {
        w.key(Key::PageDown, Modifiers::NONE);
    }
    let each = t.elapsed() / 180;
    eprintln!("one frame with 50,000 rows: {each:?}");
    assert!(each.as_millis() < 16, "{each:?}");
    assert!(w.view().right.row_at(w.view().right.area.center()).is_some_and(|i| i > 500), "scrolled");
}

#[test]
fn imported_sites_and_their_passwords() {
    let mut w = Win::new();
    let site = |n: &str| crate::files::sites::Site { name: n.into(), group: "Shops".into(), address: format!("{n}.test"), port: 21, username: "me".into(), protocol: Protocol::Ftp, remote_dir: "/www".into(), password: Some(zeroize::Zeroizing::new("open".into())), ..Default::default() };
    let sites = [site("one"), site("two"), site("three")];
    assert_eq!(crate::ui::hosts::add_sites(&mut w.app, &sites, &[true, false, true], false), "2 site(s) added");
    let saved = |w: &Win, n: &str| w.app.store.hosts.iter().find(|h| h.name == n).cloned();
    let one = saved(&w, "one").unwrap();
    assert_eq!((one.protocol, one.files.remote_dir.as_str(), one.group.as_str()), (Protocol::Ftp, "/www", "Shops"));
    assert!(saved(&w, "two").is_none() && w.app.store.groups.contains(&"Shops".to_string()));
    assert!(!w.app.vault.as_ref().unwrap().data.passwords.contains_key(&one.id), "only with consent");
    assert_eq!(crate::ui::hosts::add_sites(&mut w.app, &sites, &[true; 3], true), "1 site(s) added, 2 already saved");
    let two = saved(&w, "two").unwrap();
    assert_eq!(w.app.vault.as_ref().unwrap().data.passwords.get(&two.id).map(String::as_str), Some("open"));
}
