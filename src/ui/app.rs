//! Application state and the window frame: navigation rail, tab strip,
//! terminal panes, side panel, dialogs, toasts and screenshots.

use super::demo::{self, DemoShell};
use super::dialogs::{Dialog, PendingPrompt};
use super::side::{SftpPanel, SideTab};
use super::terminal::{MenuAction, TermCfg, TermView};
use super::theme::{self, pal_ctx, semibold, Icon, TermFonts};
use super::widgets;
use crate::known_hosts::KnownHosts;
use crate::model::{self, Host, Settings, Store};
use crate::ssh::{self, Connection, Event, ForwardHandle, Notify, Remember, Target};
use crate::term::{Match, Term};
use crate::vault::{Opened, Vault, VaultData};
use eframe::egui::{self, vec2, Align, Color32, Frame, Key, Layout, Margin, RichText, Sense, Stroke};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use zeroize::Zeroizing;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub demo: bool,
    pub screenshot: Option<PathBuf>,
    pub view: Option<String>,
    pub light: bool,
    /// High Contrast colours without changing Windows (for pictures).
    pub contrast: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Hosts,
    Keychain,
    Snippets,
    Forwarding,
    KnownHosts,
    Settings,
}

pub enum Backend {
    None,
    Ssh(ssh::Session),
    Demo(DemoShell),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PaneState {
    Connecting(String),
    Connected,
    Closed(Option<String>),
}

pub struct Pane {
    pub id: u64,
    pub host: Host,
    pub term: Arc<Mutex<Term>>,
    pub backend: Backend,
    pub state: PaneState,
    pub conn: Option<Arc<Connection>>,
    pub view: TermView,
    pub forwards: Vec<ForwardHandle>,
    pub title: Option<String>,
    pub bell: Option<f64>,
    pub find: Option<Find>,
}

/// The search bar of a pane (Ctrl+Shift+F).
#[derive(Default)]
pub struct Find {
    pub query: String,
    matches: Vec<Match>,
    current: usize,
    /// The query and terminal state the matches belong to.
    done: Option<(String, u64)>,
    searched_at: f64,
    focus: bool,
}

impl Pane {
    pub fn send(&mut self, bytes: &[u8]) {
        match &mut self.backend {
            Backend::Ssh(s) => s.send(bytes.to_vec()),
            Backend::Demo(d) => d.input(&self.term, bytes),
            Backend::None => {}
        }
    }
    pub fn live(&self) -> bool {
        self.state == PaneState::Connected
    }
}

pub struct Tab {
    pub custom_title: Option<String>,
    pub panes: Vec<Pane>,
    pub focus: usize,
    pub side: SideTab,
    pub sftp: Option<SftpPanel>,
    /// The Files view: alone in the tab (no panes), or beside the terminal.
    pub files: Option<Box<super::files::FilesView>>,
    /// Open the files as soon as the terminal is connected.
    pub want_files: bool,
}

impl Tab {
    pub fn new(pane: Pane) -> Tab {
        Tab { custom_title: None, panes: vec![pane], focus: 0, side: SideTab::History, sftp: None, files: None, want_files: false }
    }
    pub fn files_only(v: super::files::FilesView) -> Tab {
        Tab { custom_title: None, panes: Vec::new(), focus: 0, side: SideTab::History, sftp: None, files: Some(Box::new(v)), want_files: false }
    }
    pub fn title(&self) -> String {
        if let Some(t) = &self.custom_title {
            return t.clone();
        }
        if let (true, Some(f)) = (self.panes.is_empty(), &self.files) {
            return f.host.display_name();
        }
        let names: Vec<String> = self.panes.iter().map(|p| p.host.display_name()).collect();
        names.join(" | ")
    }
    pub fn focused(&self) -> Option<&Pane> {
        self.panes.get(self.focus)
    }
    pub fn focused_mut(&mut self) -> Option<&mut Pane> {
        self.panes.get_mut(self.focus)
    }
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub until: f64,
}

struct Shot {
    path: PathBuf,
    frames: u32,
}

pub struct App {
    pub store: Store,
    pub settings: Settings,
    pub vault: Option<Vault>,
    pub known: Arc<Mutex<KnownHosts>>,
    pub demo: bool,
    pub page: Page,
    pub tabs: Vec<Tab>,
    pub active: Option<usize>,
    pub search: String,
    pub tag_filter: Option<String>,
    pub collapsed: HashSet<String>,
    pub prompts: VecDeque<PendingPrompt>,
    /// Demo pictures: the settings page scrolled to the transfers.
    pub demo_down: bool,
    pub dialog: Option<Dialog>,
    pub forwards: HashMap<String, ForwardHandle>,
    pub toasts: Vec<Toast>,
    pub notify: Notify,
    pub fonts: TermFonts,
    pub side_open: bool,
    pub editor: Option<super::hosts::Editor>,
    pub snippets: super::pages::SnippetState,
    pub unlock_input: Zeroizing<String>,
    pub unlock_error: Option<String>,
    pub load_error: Option<String>,
    pub focus_terminal: bool,
    pub focus_search: bool,
    next_id: u64,
    shot: Option<Shot>,
    last_input: Instant,
    screenshot_mode: bool,
    hwnd: Option<isize>,
    pending_view: Option<String>,
    demo_monitor: Option<u8>,
    /// Files that could not be read at the start and must not be written over.
    keep_store: Option<String>,
    keep_settings: bool,
    /// The user agreed to close the window although servers are connected.
    pub quit_confirmed: bool,
    /// "Start with an empty keychain" was clicked once.
    reset_asked: bool,
    pub files: super::files::Shared,
}

impl App {
    pub fn new(cc: &eframe::CreationContext, options: Options) -> App {
        let fonts = theme::install(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let notify: Notify = Arc::new(move || ctx.request_repaint());
        let hwnd = window_handle(cc);
        let mut startup_toasts: Vec<String> = Vec::new();
        let (mut keep_store, mut keep_settings) = (None, false);
        let (mut store, mut settings, vault, known, load_error) = if options.demo {
            let mut v = Vault::in_memory();
            v.data = demo::vault();
            (demo::store(), Settings { welcomed: true, ..Default::default() }, Some(v), KnownHosts::in_memory(), None)
        } else {
            let settings = Settings::load_checked(&crate::paths::settings_file());
            let store = Store::load_checked(&crate::paths::hosts_file());
            let known = KnownHosts::load(&crate::paths::known_hosts_file());
            keep_settings = settings.keep_file;
            if store.keep_file {
                keep_store = store.message.clone();
            }
            startup_toasts.extend([&store.message, &settings.message, &known.load_error].into_iter().flatten().cloned());
            let (store, settings) = (store.value, settings.value);
            let ctx = cc.egui_ctx.clone();
            crate::single::on_show(&crate::paths::data_dir(), move || {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            });
            match Vault::open(&crate::paths::vault_file()) {
                Ok(Opened::Ready(v)) => (store, settings, Some(v), known, None),
                Ok(Opened::NeedsPassword) => (store, settings, None, known, None),
                Err(e) => (store, settings, None, known, Some(e)),
            }
        };
        if options.light {
            settings.theme = model::ThemeChoice::Light;
        } else if options.screenshot.is_some() {
            settings.theme = model::ThemeChoice::Dark;
        }
        store.hosts.sort_by_key(|h| h.name.to_lowercase());
        theme::set_contrast(options.contrast || (options.screenshot.is_none() && theme::system_contrast()));
        theme::apply_choice(&cc.egui_ctx, settings.theme);
        let (files, msgs) = super::files::Shared::new(options.demo, notify.clone());
        startup_toasts.extend(msgs);
        let mut app = App {
            store,
            side_open: settings.side_panel,
            settings,
            vault,
            known: Arc::new(Mutex::new(known)),
            demo: options.demo,
            page: Page::Hosts,
            tabs: Vec::new(),
            active: None,
            search: String::new(),
            tag_filter: None,
            collapsed: HashSet::new(),
            prompts: VecDeque::new(),
            demo_down: false,
            dialog: None,
            forwards: HashMap::new(),
            toasts: Vec::new(),
            notify,
            fonts,
            editor: None,
            snippets: Default::default(),
            unlock_input: Zeroizing::new(String::new()),
            unlock_error: None,
            load_error,
            focus_terminal: false,
            focus_search: false,
            next_id: 1,
            shot: options.screenshot.clone().map(|path| Shot { path, frames: 0 }),
            last_input: Instant::now(),
            screenshot_mode: options.screenshot.is_some(),
            hwnd,
            pending_view: options.view.clone(),
            demo_monitor: None,
            keep_store,
            keep_settings,
            quit_confirmed: false,
            reset_asked: false,
            files,
        };
        for t in startup_toasts {
            app.toasts.push(Toast { text: t, error: true, until: f64::MAX });
        }
        app.files_started();
        if !app.demo && !app.settings.welcomed && app.store.hosts.is_empty() && app.vault.is_some() {
            app.dialog = Some(Dialog::Welcome);
        }
        app
    }

    pub fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.hwnd
    }

    pub fn toast(&mut self, ctx: &egui::Context, text: impl Into<String>, error: bool) {
        let now = ctx.input(|i| i.time);
        self.toasts.push(Toast { text: text.into(), error, until: now + if error { 7.0 } else { 3.5 } });
    }

    pub fn vault_data(&self) -> Option<&VaultData> {
        self.vault.as_ref().map(|v| &v.data)
    }

    pub fn save_store(&mut self) {
        if self.demo {
            return;
        }
        if let Some(e) = &self.keep_store {
            if !self.toasts.iter().any(|t| &t.text == e) {
                self.toasts.push(Toast { text: e.clone(), error: true, until: f64::MAX });
            }
            return;
        }
        if let Err(e) = self.store.save(&crate::paths::hosts_file()) {
            self.toasts.push(Toast { text: e, error: true, until: f64::MAX });
        }
    }

    pub fn save_settings(&mut self) {
        if !self.demo && !self.screenshot_mode && !self.keep_settings {
            if let Err(e) = self.settings.save(&crate::paths::settings_file()) {
                self.toasts.push(Toast { text: format!("Could not save the settings: {e}"), error: true, until: f64::MAX });
            }
        }
    }

    pub fn save_vault(&mut self) {
        if self.demo {
            return;
        }
        if let Some(v) = &self.vault {
            if let Err(e) = v.save() {
                self.toasts.push(Toast { text: e, error: true, until: f64::MAX });
            }
        }
    }

    // ---- Connecting ------------------------------------------------------

    fn target_for(&self, h: &Host) -> Target {
        let data = self.vault_data();
        Target {
            host: h.clone(),
            password: data.and_then(|d| d.passwords.get(&h.id)).map(|p| Zeroizing::new(p.clone())),
            key: h.key_id.as_ref().and_then(|k| data.and_then(|d| d.key(k))).cloned(),
        }
    }

    pub fn chain_for(&self, h: &Host) -> Result<Vec<Target>, String> {
        let mut chain: Vec<Target> = if self.store.host(&h.id).is_some() { self.store.jump_chain(&h.id)?.iter().map(|j| self.target_for(j)).collect() } else { Vec::new() };
        chain.push(self.target_for(h));
        Ok(chain)
    }

    pub fn new_pane(&mut self, host: &Host) -> Pane {
        let id = self.id();
        let term = Arc::new(Mutex::new(Term::new(24, 80, self.settings.scrollback)));
        let (backend, state) = if self.demo {
            (Backend::Demo(DemoShell::start(&term, host)), PaneState::Connected)
        } else {
            match self.chain_for(host) {
                Ok(chain) => {
                    let spec = ssh::ShellSpec { chain, startup: host.startup_command.clone() };
                    (Backend::Ssh(ssh::start_shell(spec, self.known.clone(), term.clone(), self.notify.clone())), PaneState::Connecting(format!("Connecting to {}…", host.display_name())))
                }
                Err(e) => (Backend::None, PaneState::Closed(Some(e))),
            }
        };
        if let Some(h) = self.store.host_mut(&host.id) {
            h.last_used = model::now();
        }
        Pane { id, host: host.clone(), term, backend, state, conn: None, view: TermView::default(), forwards: Vec::new(), title: None, bell: None, find: None }
    }

    /// Opens a host in a new tab (the main action: double-click a host).
    pub fn connect(&mut self, host: &Host) {
        if host.protocol.files_only() {
            self.open_files(host);
            return;
        }
        let pane = self.new_pane(host);
        self.tabs.push(Tab::new(pane));
        self.active = Some(self.tabs.len() - 1);
        self.focus_terminal = true;
        self.save_store();
    }

    pub fn connect_id(&mut self, id: &str) {
        if let Some(h) = self.store.host(id).cloned() {
            self.connect(&h);
        }
    }

    pub fn split(&mut self, tab: usize, host: Option<Host>) {
        let Some(t) = self.tabs.get(tab) else { return };
        if t.panes.len() >= 2 || t.panes.is_empty() {
            return;
        }
        let host = host.or_else(|| t.focused().map(|p| p.host.clone()));
        if let Some(h) = host.as_ref().filter(|h| h.protocol.files_only()) {
            let h = h.clone();
            self.open_files(&h);
            return;
        }
        if let Some(h) = host {
            let pane = self.new_pane(&h);
            let t = &mut self.tabs[tab];
            t.panes.push(pane);
            t.focus = t.panes.len() - 1;
            self.focus_terminal = true;
        }
    }

    pub fn duplicate(&mut self, tab: usize) {
        if let Some(h) = self.tabs.get(tab).filter(|t| t.panes.is_empty()).and_then(|t| t.files.as_ref()).map(|f| f.host.clone()) {
            self.open_files(&h);
            return;
        }
        if let Some(h) = self.tabs.get(tab).and_then(|t| t.focused()).map(|p| p.host.clone()) {
            self.connect(&h);
        }
    }

    pub fn reconnect(&mut self, tab: usize, pane: usize) {
        if self.tabs.get(tab).is_some_and(|t| t.panes.is_empty()) {
            if let Some(mut v) = self.tabs[tab].files.take() {
                v.reconnect(self);
                self.tabs[tab].files = Some(v);
            }
            return;
        }
        let Some(host) = self.tabs.get(tab).and_then(|t| t.panes.get(pane)).map(|p| p.host.clone()) else { return };
        let fresh = self.new_pane(&host);
        if let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panes.get_mut(pane)) {
            if let Backend::Ssh(s) = &p.backend {
                s.close();
            }
            let old = std::mem::replace(p, fresh);
            self.prompts.retain(|q| q.pane_id != old.id);
        }
        if let Some(t) = self.tabs.get_mut(tab) {
            if let Some(s) = &t.sftp {
                s.cancel_transfers();
            }
            t.sftp = None;
        }
        self.focus_terminal = true;
    }

    pub fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(idx);
        for p in &tab.panes {
            if let Backend::Ssh(s) = &p.backend {
                s.close();
            }
        }
        if let Some(s) = &tab.sftp {
            s.cancel_transfers();
        }
        self.active = if self.tabs.is_empty() {
            None
        } else {
            match self.active {
                Some(a) if a > idx => Some(a - 1),
                Some(a) if a == idx => Some(idx.min(self.tabs.len() - 1)),
                other => other,
            }
        };
        self.prompts.retain(|p| tab.panes.iter().all(|x| x.id != p.pane_id));
    }

    pub fn request_close_tab(&mut self, idx: usize) {
        let connected = self.tabs.get(idx).is_some_and(|t| t.panes.iter().any(|p| p.live()) || t.files.as_ref().is_some_and(|f| f.busy()));
        if connected && self.settings.confirm_close && !self.demo {
            self.dialog = Some(Dialog::ConfirmCloseTab(idx));
        } else {
            self.close_tab(idx);
        }
    }

    pub fn close_pane(&mut self, tab: usize, pane: usize) {
        let Some(t) = self.tabs.get_mut(tab) else { return };
        if t.panes.len() <= 1 {
            self.request_close_tab(tab);
            return;
        }
        let p = t.panes.remove(pane);
        if let Backend::Ssh(s) = &p.backend {
            s.close();
        }
        t.focus = 0;
        self.prompts.retain(|q| q.pane_id != p.id);
    }

    /// Sends text to a pane as if typed (history panel "paste", snippets).
    pub fn type_into(&mut self, tab: usize, text: &str, run: bool) {
        let record = self.settings_record_for(tab);
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.focused_mut()) else { return };
        if !p.live() {
            return;
        }
        let body = text.replace("\r\n", "\n");
        if !run && body.trim_end_matches('\n').contains('\n') {
            // "Paste" must not run anything. Without bracketed paste every line
            // break would, so that is asked first, like any other paste.
            if p.term.lock().unwrap().screen().bracketed_paste() {
                p.view.tracker.paste(&body);
                let bytes = super::terminal::paste_bytes(body.trim_end_matches('\n'), true);
                p.send(&bytes);
                self.focus_terminal = true;
            } else {
                let pane = self.tabs[tab].focus;
                self.dialog = Some(Dialog::ConfirmPaste { tab, pane, text: Zeroizing::new(body) });
            }
            return;
        }
        let body = if run { body } else { body.trim_end_matches('\n').to_string() };
        let lines: Vec<&str> = body.split('\n').collect();
        let mut bytes = Vec::new();
        let mut recorded = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            bytes.extend_from_slice(line.as_bytes());
            if i + 1 < lines.len() || run {
                bytes.push(b'\r');
                if !line.trim().is_empty() {
                    recorded.push(line.trim().to_string());
                }
            }
        }
        if !run {
            p.view.tracker.begin(&p.term.lock().unwrap());
            p.view.tracker.text(&body);
        }
        let host_id = p.host.id.clone();
        p.send(&bytes);
        if record {
            if let Some(v) = &mut self.vault {
                for r in recorded {
                    v.data.record(&host_id, &r);
                }
            }
            self.save_vault();
        }
        self.focus_terminal = true;
    }

    /// Whether commands typed in a tab are recorded: only for saved hosts with
    /// history turned on (the same rule as typed commands), never in the demo.
    fn settings_record_for(&self, tab: usize) -> bool {
        !self.demo && self.tabs.get(tab).and_then(|t| t.focused()).is_some_and(|p| self.store.host(&p.host.id).is_some_and(|h| h.history))
    }

    // ---- Events from sessions --------------------------------------------

    fn poll_sessions(&mut self, ctx: &egui::Context) {
        // Questions nobody waits for any more (the server gave up, the tab was closed).
        self.prompts.retain(|p| p.is_waiting());
        let mut remember = Vec::new();
        let mut adopt: Vec<(usize, String, Arc<Connection>)> = Vec::new();
        let mut notices = Vec::new();
        let mut start_forwards: Vec<(usize, usize)> = Vec::new();
        let now = ctx.input(|i| i.time);
        for (ti, tab) in self.tabs.iter_mut().enumerate() {
            for (pi, pane) in tab.panes.iter_mut().enumerate() {
                {
                    let mut t = pane.term.lock().unwrap();
                    if let Some(title) = t.take_title() {
                        pane.title = Some(title);
                    }
                    if t.take_bell() {
                        pane.bell = Some(now);
                    }
                }
                let Backend::Ssh(s) = &pane.backend else { continue };
                while let Ok(ev) = s.events.try_recv() {
                    match ev {
                        Event::Status(st) => pane.state = PaneState::Connecting(st),
                        Event::Prompt(p, reply) => self.prompts.push_back(PendingPrompt::new(pane.id, pane.host.display_name(), p, reply).saved_host(self.store.host(&pane.host.id).is_some())),
                        Event::Remember(r) => remember.push(r),
                        Event::Notice(n) => notices.push(n),
                        Event::Connected(c) => {
                            pane.state = PaneState::Connected;
                            pane.conn = Some(c.clone());
                            adopt.push((ti, pane.host.id.clone(), c));
                            start_forwards.push((ti, pi));
                        }
                        Event::Closed(reason) => {
                            pane.state = PaneState::Closed(reason);
                            pane.conn = None;
                            for f in &pane.forwards {
                                f.stop();
                            }
                            pane.forwards.clear();
                        }
                    }
                }
            }
        }
        for (ti, id, c) in adopt {
            if let Some(k) = self.files.conns.get(&id) {
                k.adopt(c);
            }
            if std::mem::take(&mut self.tabs[ti].want_files) {
                self.toggle_files(ti);
            }
        }
        // Forwarding rules marked "start with the terminal".
        for (ti, pi) in start_forwards {
            let pane = &self.tabs[ti].panes[pi];
            let rules: Vec<_> = self.store.forwards.iter().filter(|f| f.host_id == pane.host.id && f.with_terminal).cloned().collect();
            let already_running = self.tabs.iter().flat_map(|t| t.panes.iter()).any(|p| p.host.id == pane.host.id && !p.forwards.is_empty());
            if already_running || rules.is_empty() {
                continue;
            }
            let conn = pane.conn.clone();
            let handles: Vec<_> = rules.into_iter().filter_map(|r| conn.clone().map(|c| ssh::forward_on(c, r, self.notify.clone()))).collect();
            self.tabs[ti].panes[pi].forwards = handles;
        }
        // Standalone forwards may ask questions too.
        for (rule, f) in self.forwards.iter() {
            if let Some(rx) = &f.events {
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        Event::Prompt(p, reply) => {
                            let label = self.store.forwards.iter().find(|x| &x.id == rule).map(|x| format!("Port forwarding: {}", x.name)).unwrap_or_default();
                            self.prompts.push_back(PendingPrompt::new(0, label, p, reply).saved_host(true));
                        }
                        Event::Remember(r) => remember.push(r),
                        Event::Notice(n) => notices.push(n),
                        _ => {}
                    }
                }
            }
        }
        for n in notices {
            self.toasts.push(Toast { text: n, error: true, until: f64::MAX });
        }
        self.remember(remember);
    }

    /// A question or notice of a files connection.
    pub fn site_event(&mut self, view: u64, host: &Host, ev: Event) {
        match ev {
            Event::Prompt(p, reply) => {
                let saved = self.store.host(&host.id).is_some();
                self.prompts.push_back(PendingPrompt::new(view, host.display_name(), p, reply).saved_host(saved));
            }
            Event::Remember(r) => self.remember(vec![r]),
            Event::Notice(n) => self.toasts.push(Toast { text: n, error: true, until: f64::MAX }),
            _ => {}
        }
    }

    fn remember(&mut self, remember: Vec<Remember>) {
        if !remember.is_empty() {
            if let Some(v) = &mut self.vault {
                for r in remember {
                    match r {
                        // A quick connection has no host to keep the password for.
                        Remember::Password { host_id, .. } if self.store.host(&host_id).is_none() => {}
                        Remember::Password { host_id, value } => {
                            v.data.passwords.insert(host_id, value.to_string());
                        }
                        Remember::Passphrase { key_id, value } => {
                            if let Some(k) = v.data.keys.iter_mut().find(|k| k.id == key_id) {
                                k.passphrase = Some(value.to_string());
                            }
                        }
                    }
                }
            }
            self.save_vault();
        }
    }

    // ---- Keyboard shortcuts ------------------------------------------------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let asking = self.active.and_then(|a| self.tabs.get(a)).and_then(|t| t.files.as_ref()).is_some_and(|f| f.dialog.is_some());
        if self.dialog.is_some() || !self.prompts.is_empty() || self.editor.is_some() || asking {
            return;
        }
        let (k, shift_tab, next_tab) = ctx.input(|i| {
            let cs = i.modifiers.ctrl && i.modifiers.shift;
            let pick = |key: Key| cs && i.key_pressed(key);
            let k = [Key::T, Key::W, Key::D, Key::R, Key::B, Key::K, Key::F, Key::O].into_iter().find(|&key| pick(key));
            (k, i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(Key::Tab), i.modifiers.ctrl && !i.modifiers.shift && i.key_pressed(Key::Tab))
        });
        let tab_count = self.tabs.len();
        if next_tab && tab_count > 0 {
            self.active = Some(self.active.map(|a| (a + 1) % tab_count).unwrap_or(0));
            self.focus_terminal = true;
        }
        if shift_tab && tab_count > 0 {
            self.active = Some(self.active.map(|a| (a + tab_count - 1) % tab_count).unwrap_or(tab_count - 1));
            self.focus_terminal = true;
        }
        match (k, self.active) {
            (Some(Key::T), _) | (Some(Key::K), _) => {
                self.active = None;
                self.page = Page::Hosts;
                self.focus_search = true;
            }
            (Some(Key::W), Some(a)) => self.request_close_tab(a),
            (Some(Key::D), Some(a)) => self.split(a, None),
            (Some(Key::R), Some(a)) => {
                let f = self.tabs[a].focus;
                self.reconnect(a, f);
            }
            (Some(Key::F), Some(a)) => self.open_find(a),
            (Some(Key::O), Some(a)) => self.toggle_files(a),
            (Some(Key::B), _) => {
                self.side_open = !self.side_open;
                self.settings.side_panel = self.side_open;
                self.save_settings();
            }
            _ => {}
        }
    }

    fn open_find(&mut self, tab: usize) {
        if let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.focused_mut()) {
            p.find.get_or_insert_with(Find::default).focus = true;
        }
    }

    /// Terminals and tunnels that closing the window would end.
    fn live_count(&self) -> usize {
        self.tabs.iter().flat_map(|t| &t.panes).filter(|p| p.live()).count() + self.forwards.values().filter(|f| matches!(f.state(), ssh::FwdState::Running(_))).count()
    }

    /// Ends running tunnels whose rule was deleted (with its host, or by hand).
    pub fn drop_orphan_forwards(&mut self) {
        let rules: HashSet<&str> = self.store.forwards.iter().map(|f| f.id.as_str()).collect();
        self.forwards.retain(|id, _| rules.contains(id.as_str()));
        for p in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            p.forwards.retain(|f| rules.contains(f.rule_id.as_str()));
        }
    }

    // ---- Layout ------------------------------------------------------------

    fn rail(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        egui::SidePanel::left("rail").exact_width(64.0).resizable(false).frame(Frame::new().fill(p.rail).inner_margin(Margin::symmetric(8, 12))).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                let logo = super::logo_texture(ctx);
                ui.add(egui::Image::new(&logo).fit_to_exact_size(vec2(36.0, 36.0))).on_hover_text("HostForge");
                ui.add_space(14.0);
                let items = [
                    (Page::Hosts, Icon::SERVER, "Hosts"),
                    (Page::Keychain, Icon::KEY, "Keychain"),
                    (Page::Snippets, Icon::CODE, "Snippets"),
                    (Page::Forwarding, Icon::NETWORK, "Port forwarding"),
                    (Page::KnownHosts, Icon::SHIELD, "Known hosts"),
                ];
                for (page, icon, label) in items {
                    let selected = self.active.is_none() && self.page == page;
                    if rail_button(ui, icon, label, selected).clicked() {
                        self.page = page;
                        self.active = None;
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                    let selected = self.active.is_none() && self.page == Page::Settings;
                    if rail_button(ui, Icon::SETTINGS, "Settings", selected).clicked() {
                        self.page = Page::Settings;
                        self.active = None;
                    }
                    if self.vault.as_ref().is_some_and(|v| v.has_master_password()) && rail_button(ui, Icon::LOCK, "Lock the keychain now", false).clicked() {
                        self.lock();
                    }
                });
            });
        });
    }

    pub fn lock(&mut self) {
        if let Some(mut v) = self.vault.take() {
            v.data.wipe();
        }
        // Open dialogs and editors can hold secrets (a password being typed, a
        // key being imported, a snippet body): close them with the keychain.
        self.dialog = None;
        self.editor = None;
        self.snippets = Default::default();
        self.unlock_input = Zeroizing::new(String::new());
        self.unlock_error = None;
    }

    fn tab_strip(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        egui::TopBottomPanel::top("tabs").exact_height(42.0).frame(Frame::new().fill(p.rail).inner_margin(Margin { left: 6, right: 8, top: 6, bottom: 0 })).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let home_sel = self.active.is_none();
                let home_label = match self.page {
                    Page::Hosts => "Hosts",
                    Page::Keychain => "Keychain",
                    Page::Snippets => "Snippets",
                    Page::Forwarding => "Port forwarding",
                    Page::KnownHosts => "Known hosts",
                    Page::Settings => "Settings",
                };
                if tab_button(ui, &Icon::LIST.with(home_label), None, home_sel, None, false).0.clicked() {
                    self.active = None;
                }
                let mut close = None;
                let mut activate = None;
                let mut menu_action: Option<(usize, &'static str)> = None;
                let now = ui.input(|i| i.time);
                egui::ScrollArea::horizontal().id_salt("tabscroll").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (i, t) in self.tabs.iter().enumerate() {
                            let state = t.panes.iter().map(|p| match p.state {
                                PaneState::Connected => 1u8,
                                PaneState::Connecting(_) => 0,
                                PaneState::Closed(_) => 2,
                            });
                            let alone = t.files.as_ref().filter(|_| t.panes.is_empty());
                            let worst = alone.map(|f| match f.link {
                                super::files::Link::Ready => 1,
                                super::files::Link::Connecting => 0,
                                super::files::Link::Closed(_) => 2,
                            }).or_else(|| state.clone().max()).unwrap_or(2);
                            let dotc = widgets::status_dot_color(if worst == 2 { 2 } else if worst == 0 { 0 } else { 1 }, &p);
                            let color = t.focused().map(|pn| &pn.host).or(alone.map(|f| &f.host)).and_then(|h| h.color).map(|c| {
                                let [r, g, b] = model::LABELS[c as usize % 8].1;
                                Color32::from_rgb(r, g, b)
                            });
                            let bell = t.panes.iter().any(|pn| pn.bell.is_some_and(|b| now - b < 1.5));
                            let (resp, x) = tab_button(ui, &if alone.is_some() { Icon::FOLDER.with(&t.title()) } else { t.title() }, Some(dotc), self.active == Some(i), color, bell);
                            if resp.clicked() {
                                activate = Some(i);
                            }
                            if resp.middle_clicked() || x {
                                close = Some(i);
                            }
                            resp.context_menu(|ui| {
                                for (label, act) in [("Rename…", "rename"), ("Duplicate", "dup"), ("Reconnect", "reconnect"), ("Split right", "split"), ("Files beside the terminal", "files")] {
                                    if alone.is_some() && matches!(act, "split" | "files") {
                                        continue;
                                    }
                                    if ui.button(label).clicked() {
                                        menu_action = Some((i, act));
                                        ui.close();
                                    }
                                }
                                ui.separator();
                                if ui.button("Close").clicked() {
                                    close = Some(i);
                                    ui.close();
                                }
                            });
                        }
                        if widgets::icon_button(ui, Icon::ADD, "New tab: pick a host (Ctrl+Shift+T)").clicked() {
                            self.active = None;
                            self.page = Page::Hosts;
                            self.focus_search = true;
                        }
                    });
                });
                if let Some(i) = activate {
                    self.active = Some(i);
                    self.focus_terminal = true;
                    for pn in &mut self.tabs[i].panes {
                        pn.bell = None;
                    }
                }
                if let Some((i, act)) = menu_action {
                    match act {
                        "rename" => self.dialog = Some(Dialog::RenameTab(i, self.tabs[i].title())),
                        "dup" => self.duplicate(i),
                        "reconnect" => {
                            let f = self.tabs[i].focus;
                            self.reconnect(i, f);
                        }
                        "split" => self.split(i, None),
                        "files" => {
                            self.active = Some(i);
                            self.toggle_files(i);
                        }
                        _ => {}
                    }
                }
                if let Some(i) = close {
                    self.request_close_tab(i);
                }
            });
        });
    }

    fn status_bar(&mut self, ctx: &egui::Context, tab: usize) {
        let p = pal_ctx(ctx);
        egui::TopBottomPanel::bottom("status").exact_height(26.0).frame(Frame::new().fill(p.rail).inner_margin(Margin::symmetric(10, 4))).show(ctx, |ui| {
            let t = &self.tabs[tab];
            let Some(pane) = t.focused() else {
                super::files::status(self, ui, tab);
                return;
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (code, text) = match &pane.state {
                    PaneState::Connected => (1, "Connected".to_string()),
                    PaneState::Connecting(s) => (0, s.clone()),
                    PaneState::Closed(None) => (2, "Session ended".to_string()),
                    PaneState::Closed(Some(_)) => (2, "Disconnected".to_string()),
                };
                widgets::dot(ui, widgets::status_dot_color(code, &p), 8.0);
                ui.label(RichText::new(text).size(12.0).color(p.muted));
                let target = if self.settings.privacy { pane.host.display_name() } else { pane.host.target() };
                ui.label(RichText::new(target).size(12.0).color(p.muted));
                if pane.host.jump.is_some() {
                    ui.label(RichText::new(Icon::LINK.with("via jump host")).size(12.0).color(p.muted));
                }
                if !pane.forwards.is_empty() {
                    ui.label(RichText::new(Icon::NETWORK.with(&format!("{} forward(s)", pane.forwards.len()))).size(12.0).color(p.muted));
                    if let Some(e) = pane.forwards.iter().find_map(|f| match f.state() {
                        ssh::FwdState::Failed(e) => Some(e),
                        _ => None,
                    }) {
                        ui.label(RichText::new(e).size(12.0).color(p.danger));
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    super::files::speed_label(self, ui);
                    let (r, c) = pane.term.lock().unwrap().size();
                    ui.label(RichText::new(format!("{c} × {r}")).size(12.0).color(p.faint));
                    let rec = self.store.host(&pane.host.id).map(|h| h.history).unwrap_or(false);
                    ui.label(RichText::new(if rec { "History: on" } else { "History: off" }).size(12.0).color(p.faint));
                    if let Some(title) = &pane.title {
                        ui.label(RichText::new(title).size(12.0).color(p.faint));
                    }
                });
            });
        });
    }

    fn terminal_area(&mut self, ctx: &egui::Context, tab: usize) {
        let p = pal_ctx(ctx);
        if self.tabs[tab].panes.is_empty() {
            egui::CentralPanel::default().frame(Frame::new().fill(p.bg)).show(ctx, |ui| self.show_files(ui, tab));
            return;
        }
        if self.side_open {
            egui::SidePanel::right("side").default_width(330.0).width_range(260.0..=560.0).frame(Frame::new().fill(p.card).inner_margin(Margin::same(10)).stroke(Stroke::new(1.0_f32, p.border))).show(ctx, |ui| {
                super::side::show(self, ui, tab);
            });
        }
        if self.tabs[tab].files.is_some() {
            let w = ctx.available_rect().width();
            egui::SidePanel::right("files-beside").default_width(w * 0.55).width_range(320.0..=(w - 260.0).max(330.0)).frame(Frame::new().fill(p.bg).stroke(Stroke::new(1.0_f32, p.border))).show(ctx, |ui| self.show_files(ui, tab));
        }
        let dark = ctx.style().visuals.dark_mode;
        let scheme = theme::scheme(&self.settings.scheme, dark);
        let font = theme::term_font(&self.settings.font, self.settings.font_size, &self.fonts);
        egui::CentralPanel::default().frame(Frame::new().fill(scheme.bg)).show(ctx, |ui| {
            let n = self.tabs[tab].panes.len();
            let full = ui.available_rect_before_wrap();
            let mut actions: Vec<(usize, MenuAction)> = Vec::new();
            let mut sends: Vec<(usize, Vec<u8>, Option<(u16, u16)>)> = Vec::new();
            let mut recorded: Vec<(String, String)> = Vec::new();
            let mut paste_confirm = None;
            let mut copied = false;
            let want_focus = std::mem::take(&mut self.focus_terminal) && self.dialog.is_none() && self.prompts.is_empty();
            for i in 0..n {
                let w = full.width() / n as f32;
                let rect = egui::Rect::from_min_size(full.min + vec2(w * i as f32, 0.0), vec2(w - if i + 1 < n { 2.0 } else { 0.0 }, full.height()));
                let record = {
                    let pane = &self.tabs[tab].panes[i];
                    self.store.host(&pane.host.id).map(|h| h.history).unwrap_or(false) && !self.demo
                };
                let tabref = &mut self.tabs[tab];
                let focus_this = want_focus && tabref.focus == i;
                let pane = &mut tabref.panes[i];
                let live = pane.live();
                let cfg = TermCfg {
                    font: font.clone(),
                    scheme: &scheme,
                    copy_on_select: self.settings.copy_on_select,
                    right_click_paste: self.settings.right_click_paste,
                    cursor_blink: self.settings.cursor_blink && !self.screenshot_mode,
                    record,
                    live,
                    found: &[],
                    found_current: None,
                };
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
                let term = pane.term.clone();
                if let Some(f) = &mut pane.find {
                    f.refresh(&term, ctx);
                }
                let (found, found_current) = pane.find.as_ref().map(|f| (f.matches.as_slice(), f.matches.get(f.current).copied())).unwrap_or_default();
                let cfg = TermCfg { found, found_current, ..cfg };
                let out = pane.view.show(&mut child, &term, &cfg, egui::Id::new(("pane", pane.id)), focus_this);
                if out.focused || out.clicked {
                    tabref.focus = i;
                }
                let pane = &mut tabref.panes[i];
                if pane.find.as_mut().is_some_and(|f| f.bar(&mut child, rect, &p, &term, pane.id)) {
                    pane.find = None;
                    self.focus_terminal = true;
                }
                // Overlay for connecting / closed states.
                match &pane.state {
                    PaneState::Connecting(s) => {
                        overlay(&mut child, rect, &p, s, None);
                    }
                    PaneState::Closed(reason) => {
                        let text = reason.clone().unwrap_or_else(|| "The session ended.".into());
                        if overlay(&mut child, rect, &p, &text, Some("Reconnect  (Ctrl+Shift+R)")) {
                            actions.push((i, MenuAction::Reconnect));
                        }
                    }
                    PaneState::Connected => {}
                }
                for cmd in out.recorded {
                    recorded.push((pane.host.id.clone(), cmd));
                }
                if let Some(m) = out.menu {
                    actions.push((i, m));
                }
                if let Some(t) = out.confirm_paste {
                    paste_confirm = Some((i, t));
                }
                copied |= out.copied;
                if !out.send.is_empty() || out.resized.is_some() {
                    sends.push((i, out.send, out.resized));
                }
                if i + 1 < n {
                    ui.painter().rect_filled(egui::Rect::from_min_size(rect.right_top(), vec2(2.0, rect.height())), 0.0, p.border);
                }
            }
            for (i, bytes, resized) in sends {
                let pane = &mut self.tabs[tab].panes[i];
                if let (Some((c, r)), Backend::Ssh(s)) = (resized, &pane.backend) {
                    s.resize(c, r);
                }
                if !bytes.is_empty() && pane.live() {
                    pane.send(&bytes);
                }
            }
            if !recorded.is_empty() {
                if let Some(v) = &mut self.vault {
                    for (h, c) in recorded {
                        v.data.record(&h, &c);
                    }
                }
                self.save_vault();
            }
            if copied && !self.settings.copy_on_select {
                self.toast(ctx, "Copied", false);
            }
            if let Some((i, text)) = paste_confirm {
                self.dialog = Some(Dialog::ConfirmPaste { tab, pane: i, text: Zeroizing::new(text) });
            }
            for (i, a) in actions {
                match a {
                    MenuAction::Reconnect => self.reconnect(tab, i),
                    MenuAction::SplitRight => self.split(tab, None),
                    MenuAction::Find => {
                        self.tabs[tab].focus = i;
                        self.open_find(tab);
                    }
                    MenuAction::Duplicate => self.duplicate(tab),
                    MenuAction::ClearScrollback => {
                        if let Some(p) = self.tabs[tab].panes.get(i) {
                            let mut t = p.term.lock().unwrap();
                            t.parser.screen_mut().clear_scrollback();
                        }
                    }
                    MenuAction::Close => self.close_pane(tab, i),
                }
            }
        });
    }

    fn unlock_screen(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        egui::CentralPanel::default().frame(Frame::new().fill(p.bg)).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() / 2.0 - 180.0).max(20.0));
                let logo = super::logo_texture(ctx);
                ui.add(egui::Image::new(&logo).fit_to_exact_size(vec2(72.0, 72.0)));
                ui.add_space(10.0);
                ui.label(RichText::new("HostForge is locked").font(semibold(22.0)));
                if let Some(e) = &self.load_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(e).color(p.danger));
                    ui.label(RichText::new(format!("The keychain file is {}.", crate::paths::vault_file().display())).color(p.muted));
                    ui.label(RichText::new("This is normal after moving the data folder to another PC or Windows account: use an encrypted backup to move a keychain. Your hosts are not affected.").color(p.muted));
                    ui.add_space(14.0);
                    self.reset_keychain(ui, &p);
                    return;
                }
                ui.label(RichText::new("Type your master password to open the keychain.").color(p.muted));
                ui.add_space(12.0);
                let r = ui.add(egui::TextEdit::singleline(&mut *self.unlock_input).password(true).hint_text(widgets::hint_text(ui, "Master password")).desired_width(280.0).margin(vec2(10.0, 7.0)));
                if !r.has_focus() && self.unlock_error.is_none() {
                    r.request_focus();
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if let Some(e) = &self.unlock_error {
                    ui.label(RichText::new(e).color(p.danger));
                }
                ui.add_space(8.0);
                if widgets::primary_button(ui, &Icon::UNLOCK.with("Unlock"), !self.unlock_input.is_empty()).clicked() || (enter && !self.unlock_input.is_empty()) {
                    match Vault::unlock(&crate::paths::vault_file(), &self.unlock_input) {
                        Ok(v) => {
                            self.vault = Some(v);
                            self.unlock_input = Zeroizing::new(String::new());
                            self.unlock_error = None;
                            self.last_input = Instant::now();
                        }
                        Err(e) => {
                            self.unlock_error = Some(e);
                            self.unlock_input = Zeroizing::new(String::new());
                        }
                    }
                }
                ui.add_space(20.0);
                ui.label(RichText::new("Forgot it? The keychain cannot be recovered without the master password. Your hosts are kept if you start with an empty one.").size(12.0).color(p.faint));
                ui.add_space(6.0);
                self.reset_keychain(ui, &p);
            });
        });
    }

    /// The way out when the keychain cannot be opened: set it aside and go on without it.
    fn reset_keychain(&mut self, ui: &mut egui::Ui, p: &theme::Palette) {
        if !self.reset_asked {
            if widgets::button(ui, "Start with an empty keychain…").clicked() {
                self.reset_asked = true;
            }
            return;
        }
        ui.label(RichText::new("Saved passwords, keys, snippets and command history will be missing. The old keychain file is kept in the data folder under another name.").color(p.warn));
        ui.add_space(4.0);
        if widgets::danger_button(ui, "Start with an empty keychain", true).clicked() {
            match Vault::start_over(&crate::paths::vault_file()) {
                Ok((v, kept)) => {
                    self.vault = Some(v);
                    self.load_error = None;
                    self.unlock_error = None;
                    self.toasts.push(Toast { text: format!("The old keychain was kept as {}.", kept.display()), error: false, until: f64::MAX });
                }
                Err(e) => self.toasts.push(Toast { text: e, error: true, until: f64::MAX }),
            }
            self.reset_asked = false;
        }
        if widgets::button(ui, "Cancel").clicked() {
            self.reset_asked = false;
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        let p = pal_ctx(ctx);
        let mut dismiss = None;
        egui::Area::new(egui::Id::new("toasts")).anchor(egui::Align2::RIGHT_BOTTOM, vec2(-16.0, -36.0)).order(egui::Order::Foreground).show(ctx, |ui| {
            for (i, t) in self.toasts.iter().enumerate() {
                let r = Frame::new().fill(if t.error { p.danger } else { p.card }).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(10).inner_margin(Margin::symmetric(14, 9)).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(RichText::new(&t.text).color(if t.error { Color32::WHITE } else { p.text }));
                });
                if r.response.interact(Sense::click()).clicked() {
                    dismiss = Some(i);
                }
            }
        });
        if let Some(i) = dismiss {
            self.toasts.remove(i);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }

    fn auto_lock(&mut self, ctx: &egui::Context) {
        let minutes = self.settings.auto_lock_minutes;
        // Check the idle time BEFORE counting this frame's input: after the
        // window was minimized or in the background (no frames, or no input),
        // the first event on return (focus, mouse move) must not reset the
        // timer before the lock happens.
        if idle_expired(self.last_input.elapsed(), minutes) && self.vault.as_ref().is_some_and(|v| v.has_master_password()) {
            self.lock();
        }
        if ctx.input(|i| i.events.iter().any(is_user_input)) {
            self.last_input = Instant::now();
        }
        if minutes > 0 {
            ctx.request_repaint_after(std::time::Duration::from_secs(15));
        }
    }

    fn apply_view(&mut self, ctx: &egui::Context) {
        let Some(view) = self.pending_view.take() else { return };
        match view.as_str() {
            "keychain" => self.page = Page::Keychain,
            "snippets" => {
                self.page = Page::Snippets;
                if let Some(s) = self.vault_data().and_then(|d| d.snippets.first()).cloned() {
                    self.snippets = super::pages::SnippetState { selected: Some(s.id), name: s.name, body: s.body };
                }
            }
            "forwarding" => self.page = Page::Forwarding,
            "known-hosts" => self.page = Page::KnownHosts,
            "settings" => self.page = Page::Settings,
            "settings-files" => {
                self.page = Page::Settings;
                self.demo_down = true;
            }
            "editor" => self.editor = self.store.host("web1").cloned().map(super::hosts::Editor::edit),
            "locked" => self.vault = None,
            "editor-ftp" => self.editor = self.store.host("shop").cloned().map(super::hosts::Editor::edit),
            v if v.starts_with("files") => self.pose_files(v),
            "certificate" | "certificate-changed" => {
                let (tx, rx) = tokio::sync::oneshot::channel();
                std::mem::forget(rx); // a question nobody waits for is not shown
                let h = self.store.host("shop").cloned().unwrap_or_default();
                self.open_files(&h);
                let id = self.tabs[0].files.as_ref().map_or(0, |f| f.id);
                self.prompts.push_back(PendingPrompt::new(id, h.display_name(), super::files::demo::certificate(view == "certificate-changed"), tx));
            }
            "terminal" | "split" | "sftp" | "history" | "find" => {
                self.connect_id("web1");
                self.connect_id("db1");
                self.connect_id("stage");
                self.active = Some(0);
                if view == "split" {
                    self.split(0, self.store.host("web2").cloned());
                    // Drawn once the pane has its real size.
                    self.demo_monitor = Some(3);
                }
                self.side_open = view != "split";
                self.tabs[0].side = if view == "sftp" { SideTab::Files } else { SideTab::History };
                if view == "find" {
                    self.open_find(0);
                    if let Some(f) = self.tabs[0].panes[0].find.as_mut() {
                        f.query = "nginx".into();
                    }
                }
                if view == "sftp" {
                    self.tabs[0].sftp = Some(SftpPanel::demo());
                }
            }
            "hostkey" => {
                self.connect_id("web1");
                self.active = Some(0);
                let (tx, rx) = tokio::sync::oneshot::channel();
                std::mem::forget(rx);
                let p = ssh::Prompt::HostKey { host: "203.0.113.10".into(), port: 22, algorithm: "ssh-ed25519".into(), fingerprint: "SHA256:7n1Yc0Qx3m0ZJt9dGv1Kp2wq4RfLb8sXeHu5oAiDcE0".into(), changed: Some(vec![("ssh-ed25519".into(), "SHA256:Qe3bW9hYt2Lr0cXk7Mv4Nz8pFd1Gs6Aa5Uo3iJyTqR8".into())]) };
                self.prompts.push_back(PendingPrompt::new(self.tabs[0].panes[0].id, "web-01".into(), p, tx));
            }
            _ => {}
        }
        let _ = ctx;
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        shot.frames = shot.frames.saturating_add(1);
        ctx.request_repaint();
        // Wait until the window has settled (size, fonts, first layouts), then capture.
        let settled = ctx.input(|i| i.time) > 2.0 && shot.frames > 30;
        if settled && shot.frames != u32::MAX {
            shot.frames = u32::MAX;
            if std::env::var_os("HOSTFORGE_SHOT_DEBUG").is_some() {
                eprintln!("screen_rect {:?} ppp {}", ctx.screen_rect(), ctx.pixels_per_point());
            }
            let path = shot.path.clone();
            let res = match self.hwnd {
                Some(h) => crate::shot::capture_window(h, &path),
                None => Err("no window handle".into()),
            };
            if let Err(e) = res {
                eprintln!("screenshot failed: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// Auto-lock: `minutes` of no input have passed (0 turns auto-lock off).
pub fn idle_expired(idle: std::time::Duration, minutes: u32) -> bool {
    minutes > 0 && idle.as_secs() >= minutes as u64 * 60
}

/// Input that comes from the person at the keyboard (not focus or window changes).
fn is_user_input(e: &egui::Event) -> bool {
    matches!(
        e,
        egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::PointerButton { .. } | egui::Event::PointerMoved(_) | egui::Event::MouseWheel { .. } | egui::Event::Ime(_) | egui::Event::Touch { .. }
    )
}

fn window_handle(cc: &eframe::CreationContext) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

impl Find {
    /// Searches again when the text or the terminal changed (at most a few
    /// times a second while output streams in).
    fn refresh(&mut self, term: &Arc<Mutex<Term>>, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let mut t = term.lock().unwrap();
        let new_query = self.done.as_ref().is_none_or(|(q, _)| *q != self.query);
        if !new_query && self.done.as_ref().is_some_and(|(_, g)| *g == t.generation) {
            return;
        }
        if !new_query && now - self.searched_at < 0.5 {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
            return;
        }
        self.searched_at = now;
        self.matches = t.find(&self.query);
        if new_query {
            // The newest match first, as when scrolling back by hand.
            self.current = self.matches.len().saturating_sub(1);
            if let Some(m) = self.matches.last() {
                t.show_line(m.line);
            }
        }
        self.current = self.current.min(self.matches.len().saturating_sub(1));
        self.done = Some((self.query.clone(), t.generation));
    }

    /// Goes to the next older (or newer) match, around the ends.
    fn step(&mut self, older: bool, term: &Arc<Mutex<Term>>) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        self.current = if older { (self.current + n - 1) % n } else { (self.current + 1) % n };
        let mut t = term.lock().unwrap();
        t.show_line(self.matches[self.current].line);
        if let Some((_, g)) = &mut self.done {
            *g = t.generation; // scrolling is not new output
        }
    }

    /// Draws the bar in the pane's corner. Returns true when it should close.
    fn bar(&mut self, ui: &mut egui::Ui, pane: egui::Rect, p: &theme::Palette, term: &Arc<Mutex<Term>>, id: u64) -> bool {
        let mut close = false;
        let w = 380.0_f32.min(pane.width() - 20.0);
        let area = egui::Rect::from_min_size(pane.right_top() + vec2(-w - 14.0, 10.0), vec2(w, 40.0));
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("find", id)).max_rect(area).layout(Layout::top_down(Align::Min)));
        Frame::new().fill(p.card).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(10).inner_margin(Margin::symmetric(8, 5)).show(&mut child, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let r = ui.add(egui::TextEdit::singleline(&mut self.query).hint_text(widgets::hint_text(ui, "Find in this terminal")).desired_width((w - 190.0).max(80.0)));
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                let (enter, shift, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
                if r.lost_focus() && enter {
                    self.step(!shift, term);
                    r.request_focus();
                }
                close |= esc && (r.has_focus() || r.lost_focus());
                let count = if self.query.is_empty() {
                    String::new()
                } else if self.matches.is_empty() {
                    "none".into()
                } else {
                    format!("{} / {}", self.current + 1, self.matches.len())
                };
                ui.add_sized(vec2(72.0, 20.0), egui::Label::new(RichText::new(count).size(12.0).color(if self.matches.is_empty() { p.warn } else { p.muted })));
                if widgets::icon_button(ui, Icon::UP, "Older match (Enter)").clicked() {
                    self.step(true, term);
                }
                if widgets::icon_button(ui, Icon::DOWN, "Newer match (Shift+Enter)").clicked() {
                    self.step(false, term);
                }
                close |= widgets::icon_button(ui, Icon::CLOSE, "Close (Esc)").clicked();
            });
        });
        close
    }
}

/// Dims a pane and shows a status message; returns true when the button is clicked.
fn overlay(ui: &mut egui::Ui, rect: egui::Rect, p: &theme::Palette, text: &str, button: Option<&str>) -> bool {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(if button.is_some() { 110 } else { 60 }));
    let mut clicked = false;
    let w = 440.0_f32.min(rect.width() - 40.0);
    let area = egui::Rect::from_center_size(rect.center(), vec2(w, 150.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(Layout::top_down(Align::Center)));
    Frame::new().fill(p.card).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(12).inner_margin(Margin::same(16)).show(&mut child, |ui| {
        ui.set_width(w - 32.0);
        ui.vertical_centered(|ui| {
            if button.is_none() {
                ui.add(egui::Spinner::new().size(18.0).color(p.accent));
            }
            ui.add(egui::Label::new(RichText::new(text).color(p.text)).wrap());
            if let Some(b) = button {
                ui.add_space(6.0);
                clicked = widgets::primary_button(ui, &Icon::RESTART.with(b), true).clicked();
            }
        });
    });
    clicked
}

fn rail_button(ui: &mut egui::Ui, icon: Icon, label: &str, selected: bool) -> egui::Response {
    let p = theme::pal(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(46.0, 42.0), Sense::click());
    let resp = resp.on_hover_text(label);
    if selected {
        ui.painter().rect_filled(rect, 10.0, p.selected);
        ui.painter().rect_filled(egui::Rect::from_min_size(rect.left_center() - vec2(8.0, 10.0), vec2(3.0, 20.0)), 2.0, p.accent);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 10.0, p.hover);
    }
    let glyph = if icon.glyph().is_empty() { &label[..1] } else { icon.glyph() };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(18.0), if selected { p.accent } else { p.muted });
    ui.add_space(4.0);
    resp
}

/// A tab in the strip. Returns (response, close clicked).
fn tab_button(ui: &mut egui::Ui, title: &str, dot: Option<Color32>, selected: bool, color: Option<Color32>, bell: bool) -> (egui::Response, bool) {
    let p = theme::pal(ui);
    let font = egui::FontId::proportional(13.5);
    let shown: String = if title.chars().count() > 28 { format!("{}…", title.chars().take(27).collect::<String>()) } else { title.to_string() };
    let galley = ui.painter().layout_no_wrap(shown, font, if selected { p.text } else { p.muted });
    let closable = dot.is_some();
    let w = galley.size().x + 28.0 + if dot.is_some() { 14.0 } else { 0.0 } + if closable { 22.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w.max(60.0), 36.0), Sense::click());
    let bg = if selected { p.bg } else if resp.hovered() { p.hover } else { p.rail };
    let r = egui::CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 };
    ui.painter().rect_filled(rect, r, bg);
    if bell {
        ui.painter().rect_stroke(rect.shrink(1.0), r, Stroke::new(1.5_f32, p.warn), egui::StrokeKind::Inside);
    }
    if let Some(c) = color {
        ui.painter().rect_filled(egui::Rect::from_min_size(rect.left_top() + vec2(8.0, 0.0), vec2(rect.width() - 16.0, 3.0)), 1.5, c);
    }
    let mut x = rect.left() + 12.0;
    if let Some(d) = dot {
        ui.painter().circle_filled(egui::pos2(x + 4.0, rect.center().y), 4.0, d);
        x += 14.0;
    }
    ui.painter().galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, p.text);
    let mut close = false;
    if closable {
        let cr = egui::Rect::from_center_size(egui::pos2(rect.right() - 16.0, rect.center().y), vec2(18.0, 18.0));
        let hov = ui.rect_contains_pointer(cr);
        if hov {
            ui.painter().rect_filled(cr, 4.0, p.border);
        }
        if selected || resp.hovered() {
            ui.painter().text(cr.center(), egui::Align2::CENTER_CENTER, if Icon::CLOSE.glyph().is_empty() { "×" } else { Icon::CLOSE.glyph() }, egui::FontId::proportional(10.0), p.muted);
        }
        if hov && resp.clicked() {
            close = true;
        }
    }
    (resp, close)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_view(ctx);
        if !self.demo && ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(true))) && theme::system_contrast() != theme::contrast() {
            theme::set_contrast(theme::system_contrast());
            theme::apply_choice(ctx, self.settings.theme);
        }
        self.poll_sessions(ctx);
        self.poll_files(ctx);
        self.auto_lock(ctx);
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_confirmed && !self.demo && self.prompts.is_empty() && (self.settings.confirm_close && self.live_count() > 0 || self.files_running().is_some()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::ConfirmQuit(self.live_count()));
        }
        if self.vault.is_none() {
            self.unlock_screen(ctx);
            if matches!(self.dialog, Some(Dialog::ConfirmQuit(_))) {
                super::dialogs::dialogs(self, ctx);
            }
            self.toasts(ctx);
            self.handle_screenshot(ctx);
            return;
        }
        // Dropped files go to the SFTP panel of the active tab.
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            if let Some(a) = self.active.filter(|a| self.tabs.get(*a).is_some_and(|t| t.files.is_some())) {
                self.drop_on_files(ctx, a, dropped);
            } else if let Some(a) = self.active {
                super::side::upload_dropped(self, a, dropped, ctx.input(|i| i.time));
            }
        }
        self.shortcuts(ctx);
        self.rail(ctx);
        self.tab_strip(ctx);
        match self.active {
            Some(a) if a < self.tabs.len() => {
                self.status_bar(ctx, a);
                self.terminal_area(ctx, a);
            }
            _ => {
                self.active = None;
                let p = pal_ctx(ctx);
                egui::CentralPanel::default().frame(Frame::new().fill(p.bg).inner_margin(Margin::same(22))).show(ctx, |ui| match self.page {
                    Page::Hosts => super::hosts::page(self, ui),
                    Page::Keychain => super::pages::keychain(self, ui),
                    Page::Snippets => super::pages::snippets(self, ui),
                    Page::Forwarding => super::pages::forwarding(self, ui),
                    Page::KnownHosts => super::pages::known_hosts(self, ui),
                    Page::Settings => super::pages::settings(self, ui),
                });
            }
        }
        if let Some(n) = self.demo_monitor {
            self.demo_monitor = n.checked_sub(1);
            ctx.request_repaint();
            if n == 0 {
                if let Some(p) = self.tabs.first().and_then(|t| t.panes.get(1)) {
                    demo::fill_monitor(&p.term);
                }
            }
        }
        super::hosts::editor(self, ctx);
        super::dialogs::prompts(self, ctx);
        super::dialogs::dialogs(self, ctx);
        self.files_questions(ctx);
        self.toasts(ctx);
        self.handle_screenshot(ctx);
    }

    /// A drag out of the window ends in another program: egui never saw the
    /// button come up.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if std::mem::take(&mut self.files.release_pointer) {
            let pos = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
            raw.events.insert(0, egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: raw.modifiers });
            raw.events.insert(1, egui::Event::PointerGone);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for t in &self.tabs {
            for p in &t.panes {
                if let Backend::Ssh(s) = &p.backend {
                    s.close();
                }
            }
        }
        self.end_files();
        self.save_settings();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn auto_lock_timing_and_what_counts_as_input() {
        assert!(!idle_expired(Duration::from_secs(10_000), 0), "0 turns it off");
        assert!(!idle_expired(Duration::from_secs(299), 5));
        assert!(idle_expired(Duration::from_secs(300), 5));
        assert!(is_user_input(&egui::Event::Text("a".into())));
        assert!(!is_user_input(&egui::Event::WindowFocused(true)), "returning to the window is not activity");
    }
}
