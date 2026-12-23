//! The panel to the right of a terminal: command history, snippets and the
//! SFTP file browser.

use super::app::App;
use super::theme::{pal, semibold, Icon};
use super::widgets;
use crate::sftp::{self, Entry, Progress};
use crate::ssh::{self, Connection};
use eframe::egui::{self, vec2, Align, Layout, RichText, Sense};
use russh_sftp::client::SftpSession;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SideTab {
    History,
    Snippets,
    Files,
}

enum Msg {
    Opened(Arc<SftpSession>, String),
    Listed(String, Vec<Entry>),
    Error(String),
    Done(String),
    /// A link was double-clicked: its name, and whether it leads to a folder.
    Link(String, bool),
}

pub struct Transfer {
    pub label: String,
    pub progress: Arc<Progress>,
    pub result: Arc<std::sync::Mutex<Option<Result<String, String>>>>,
}

pub struct SftpPanel {
    conn: Option<Arc<Connection>>,
    session: Option<Arc<SftpSession>>,
    pub path: String,
    entries: Vec<Entry>,
    loading: bool,
    error: Option<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub transfers: Vec<Transfer>,
    selected: Option<String>,
    rename: Option<(String, String)>,
    new_folder: Option<String>,
    confirm_delete: Option<String>,
    /// A download that would replace an existing local file or folder: (remote name, local folder, existing path).
    confirm_download: Option<(String, PathBuf, PathBuf)>,
    /// Uploads that would replace files on the server, and the names that clash.
    confirm_upload: Option<(Vec<PathBuf>, Vec<String>)>,
    path_edit: String,
    demo: bool,
}

impl SftpPanel {
    fn blank(conn: Option<Arc<Connection>>, demo: bool) -> SftpPanel {
        let (tx, rx) = std::sync::mpsc::channel();
        SftpPanel {
            conn,
            session: None,
            path: String::new(),
            entries: Vec::new(),
            loading: true,
            error: None,
            tx,
            rx,
            transfers: Vec::new(),
            selected: None,
            rename: None,
            new_folder: None,
            confirm_delete: None,
            confirm_download: None,
            confirm_upload: None,
            path_edit: String::new(),
            demo,
        }
    }

    pub fn open(conn: Arc<Connection>, notify: ssh::Notify) -> SftpPanel {
        let panel = SftpPanel::blank(Some(conn.clone()), false);
        let tx = panel.tx.clone();
        ssh::runtime().spawn(async move {
            match conn.sftp().await {
                Ok(s) => {
                    let home = sftp::home(&s).await;
                    let _ = tx.send(Msg::Opened(Arc::new(s), home));
                }
                Err(e) => {
                    let _ = tx.send(Msg::Error(e));
                }
            }
            notify();
        });
        panel
    }

    pub fn demo() -> SftpPanel {
        let mut p = SftpPanel::blank(None, true);
        p.path = "/var/www".into();
        p.path_edit = p.path.clone();
        p.loading = false;
        let e = |name: &str, dir: bool, size: u64, perms: u32| Entry { name: name.into(), is_dir: dir, is_link: false, size, mtime: 1_766_050_000, perms };
        p.entries = vec![e("app", true, 4096, 0o40755), e("backups", true, 4096, 0o40750), e("releases", true, 4096, 0o40755), e(".env", false, 612, 0o100600), e("deploy.sh", false, 1_204, 0o100755), e("nginx.conf", false, 3_870, 0o100644), e("site-2026-12-18.tar.gz", false, 48_311_202, 0o100644)];
        p.transfers.push(Transfer { label: "site-2026-12-18.tar.gz".into(), progress: Arc::new(Progress::default()), result: Arc::new(std::sync::Mutex::new(None)) });
        p.transfers[0].progress.total.store(48_311_202, Ordering::Relaxed);
        p.transfers[0].progress.done.store(31_402_281, Ordering::Relaxed);
        p
    }

    /// Stops running transfers (their tab is closing).
    pub fn cancel_transfers(&self) {
        for t in &self.transfers {
            t.progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Asks the server whether a link leads to a folder; the answer opens or downloads it.
    fn follow(&self, name: String, notify: &ssh::Notify) {
        let Some(s) = self.session.clone() else { return };
        let (tx, notify, path) = (self.tx.clone(), notify.clone(), sftp::join(&self.path, &name));
        ssh::runtime().spawn(async move {
            let _ = tx.send(match s.metadata(path.as_str()).await {
                Ok(m) => Msg::Link(name, m.is_dir()),
                Err(e) => Msg::Error(format!("The link {name} leads nowhere ({e}).")),
            });
            notify();
        });
    }

    fn list(&mut self, path: String, notify: &ssh::Notify) {
        let Some(s) = self.session.clone() else { return };
        self.loading = true;
        self.selected = None;
        let tx = self.tx.clone();
        let notify = notify.clone();
        ssh::runtime().spawn(async move {
            match sftp::list(&s, &path).await {
                Ok(l) => {
                    let _ = tx.send(Msg::Listed(path, l));
                }
                Err(e) => {
                    let _ = tx.send(Msg::Error(e));
                }
            }
            notify();
        });
    }

    fn op<F>(&mut self, notify: &ssh::Notify, done: String, f: F)
    where
        F: FnOnce(Arc<SftpSession>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> + Send + 'static,
    {
        let Some(s) = self.session.clone() else { return };
        let tx = self.tx.clone();
        let notify = notify.clone();
        ssh::runtime().spawn(async move {
            let r = f(s).await;
            let _ = tx.send(match r {
                Ok(()) => Msg::Done(done),
                Err(e) => Msg::Error(e),
            });
            notify();
        });
    }

    /// Uploads into the current folder, asking first if a name is already there.
    pub fn upload(&mut self, files: Vec<PathBuf>, notify: &ssh::Notify) {
        if self.demo || self.session.is_none() {
            return;
        }
        let clashes = upload_clashes(&files, &self.entries);
        if clashes.is_empty() {
            self.upload_now(files, notify);
        } else {
            self.confirm_upload = Some((files, clashes));
        }
    }

    fn upload_now(&mut self, files: Vec<PathBuf>, notify: &ssh::Notify) {
        let Some(s) = self.session.clone() else { return };
        for f in files {
            let progress = Arc::new(Progress::default());
            let result = Arc::new(std::sync::Mutex::new(None));
            let label = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.transfers.push(Transfer { label: format!("↑ {label}"), progress: progress.clone(), result: result.clone() });
            let (s, dir, tx, notify) = (s.clone(), self.path.clone(), self.tx.clone(), notify.clone());
            ssh::runtime().spawn(async move {
                let r = sftp::upload(&s, &f, &dir, &progress).await;
                *result.lock().unwrap() = Some(r.clone().map(|_| "Uploaded".to_string()));
                let _ = tx.send(Msg::Done(String::new()));
                notify();
            });
        }
    }

    /// Downloads into `dest`, asking first if that would replace something there.
    fn download(&mut self, name: &str, dest: PathBuf, notify: &ssh::Notify) {
        match sftp::download_target(name, &dest) {
            None => self.error = Some(format!("{name:?} is not a safe file name on Windows, so it was not downloaded.")),
            Some(target) if std::fs::symlink_metadata(&target).is_ok() => self.confirm_download = Some((name.to_string(), dest, target)),
            Some(_) => self.download_now(name, dest, notify),
        }
    }

    fn download_now(&mut self, name: &str, dest: PathBuf, notify: &ssh::Notify) {
        let Some(s) = self.session.clone() else { return };
        let progress = Arc::new(Progress::default());
        let result = Arc::new(std::sync::Mutex::new(None));
        self.transfers.push(Transfer { label: format!("↓ {name}"), progress: progress.clone(), result: result.clone() });
        let remote = sftp::join(&self.path, name);
        let notify = notify.clone();
        ssh::runtime().spawn(async move {
            let r = sftp::download(&s, &remote, &dest, &progress).await;
            let skipped = progress.skipped.load(Ordering::Relaxed);
            *result.lock().unwrap() = Some(r.map(|p| if skipped > 0 { format!("Saved to {} ({skipped} link(s) or unsafe name(s) skipped)", p.display()) } else { format!("Saved to {}", p.display()) }));
            notify();
        });
    }

    /// Handles answers from the server. `linked` is set to a link to a file, to be downloaded.
    fn poll(&mut self, notify: &ssh::Notify, linked: &mut Option<String>) -> Option<String> {
        let mut toast = None;
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Opened(s, home) => {
                    self.session = Some(s);
                    self.list(home, notify);
                }
                Msg::Listed(path, list) => {
                    self.loading = false;
                    self.error = None;
                    self.path_edit = path.clone();
                    self.path = path;
                    self.entries = list;
                }
                Msg::Error(e) => {
                    self.loading = false;
                    self.error = Some(e);
                }
                Msg::Link(name, true) => self.list(sftp::join(&self.path, &name), notify),
                Msg::Link(name, false) => *linked = Some(name),
                Msg::Done(msg) => {
                    if !msg.is_empty() {
                        toast = Some(msg);
                    }
                    let p = self.path.clone();
                    self.list(p, notify);
                }
            }
        }
        toast
    }
}

/// Names of `files` that already exist in the listed folder.
fn upload_clashes(files: &[PathBuf], entries: &[Entry]) -> Vec<String> {
    files.iter().filter_map(|f| f.file_name().map(|n| n.to_string_lossy().to_string())).filter(|n| entries.iter().any(|e| &e.name == n)).collect()
}

pub fn upload_dropped(app: &mut App, tab: usize, files: Vec<PathBuf>, now: f64) {
    let notify = app.notify.clone();
    let Some(t) = app.tabs.get_mut(tab) else { return };
    match &mut t.sftp {
        Some(panel) if panel.session.is_some() => {
            panel.upload(files, &notify);
            t.side = SideTab::Files;
            app.side_open = true;
        }
        _ => {
            let ctx_msg = "Open the Files panel of a connected tab, then drop files on it to upload them.";
            app.toasts.push(super::app::Toast { text: ctx_msg.into(), error: false, until: now + 6.0 });
        }
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui, tab: usize) {
    ui.horizontal(|ui| {
        let cur = app.tabs[tab].side;
        for (t, label) in [(SideTab::History, Icon::HISTORY.with("History")), (SideTab::Snippets, Icon::CODE.with("Snippets")), (SideTab::Files, Icon::FOLDER.with("Files"))] {
            if widgets::chip(ui, &label, cur == t, None).clicked() {
                app.tabs[tab].side = t;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::icon_button(ui, Icon::CLOSE, "Hide the panel (Ctrl+Shift+B)").clicked() {
                app.side_open = false;
                app.settings.side_panel = false;
                app.save_settings();
            }
        });
    });
    ui.separator();
    match app.tabs[tab].side {
        SideTab::History => history(app, ui, tab),
        SideTab::Snippets => snippets(app, ui, tab),
        SideTab::Files => files(app, ui, tab),
    }
}

fn history(app: &mut App, ui: &mut egui::Ui, tab: usize) {
    let p = pal(ui);
    let Some(pane) = app.tabs[tab].focused() else { return };
    let host_id = pane.host.id.clone();
    let host_name = pane.host.display_name();
    let saved = app.store.host(&host_id).is_some();
    let recording = app.store.host(&host_id).map(|h| h.history).unwrap_or(false);
    let id = egui::Id::new("history-search");
    let mut q: String = ui.data_mut(|d| d.get_temp(id).unwrap_or_default());
    ui.add(egui::TextEdit::singleline(&mut q).hint_text(widgets::hint_text(ui, format!("Search {host_name}'s history"))).desired_width(f32::INFINITY).margin(vec2(8.0, 5.0)));
    ui.data_mut(|d| d.insert_temp(id, q.clone()));
    let entries: Vec<(String, u32)> = app.vault_data().and_then(|d| d.history.get(&host_id)).map(|l| l.iter().rev().filter(|e| q.is_empty() || e.cmd.to_lowercase().contains(&q.to_lowercase())).map(|e| (e.cmd.clone(), e.count)).collect()).unwrap_or_default();
    let mut paste: Option<(String, bool)> = None;
    let mut delete: Option<String> = None;
    let footer_h = 74.0;
    egui::ScrollArea::vertical().max_height(ui.available_height() - footer_h).auto_shrink([false, false]).show(ui, |ui| {
        if entries.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(if q.is_empty() { "No commands yet" } else { "Nothing matches" }).font(semibold(14.0)));
                widgets::small(ui, if !saved { "History is kept for saved hosts." } else if recording { "Commands you type in this host's tabs appear here." } else { "Recording is off for this host." });
            });
        }
        for (cmd, count) in &entries {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            let hovered = resp.hovered();
            if hovered {
                ui.painter().rect_filled(rect, 6.0, p.hover);
            }
            let font = egui::FontId::monospace(12.5);
            let g = ui.painter().layout_no_wrap(cmd.clone(), font, p.text);
            ui.painter().with_clip_rect(rect.shrink2(vec2(30.0, 0.0)).translate(vec2(-22.0, 0.0))).galley(rect.left_center() + vec2(8.0, -g.size().y / 2.0), g, p.text);
            if *count > 1 && !hovered {
                ui.painter().text(rect.right_center() - vec2(8.0, 0.0), egui::Align2::RIGHT_CENTER, format!("×{count}"), egui::FontId::proportional(11.0), p.faint);
            }
            let run_rect = egui::Rect::from_center_size(rect.right_center() - vec2(16.0, 0.0), vec2(24.0, 24.0));
            let over_run = hovered && ui.rect_contains_pointer(run_rect);
            if hovered {
                ui.painter().rect_filled(run_rect, 5.0, if over_run { p.accent } else { p.border });
                ui.painter().text(run_rect.center(), egui::Align2::CENTER_CENTER, if Icon::PLAY.glyph().is_empty() { "▶" } else { Icon::PLAY.glyph() }, egui::FontId::proportional(11.0), if over_run { p.on_accent } else { p.text });
            }
            let resp = resp.on_hover_text("Click: paste into the terminal · ▶ or double-click: run");
            if resp.double_clicked() || (resp.clicked() && over_run) {
                paste = Some((cmd.clone(), true));
            } else if resp.clicked() {
                paste = Some((cmd.clone(), false));
            }
            resp.context_menu(|ui| {
                if ui.button("Paste").clicked() {
                    paste = Some((cmd.clone(), false));
                    ui.close();
                }
                if ui.button("Run").clicked() {
                    paste = Some((cmd.clone(), true));
                    ui.close();
                }
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(cmd.clone());
                    ui.close();
                }
                if ui.button("Remove from history").clicked() {
                    delete = Some(cmd.clone());
                    ui.close();
                }
            });
        }
    });
    if let Some((cmd, run)) = paste {
        app.type_into(tab, &cmd, run);
    }
    if let Some(cmd) = delete {
        if let Some(list) = app.vault.as_mut().and_then(|v| v.data.history.get_mut(&host_id)) {
            list.retain(|e| e.cmd != cmd);
        }
        app.save_vault();
    }
    ui.separator();
    if saved {
        let mut rec = recording;
        if crate::ui::widgets::check(ui, &mut rec, "Record commands for this host").changed() {
            if let Some(h) = app.store.host_mut(&host_id) {
                h.history = rec;
            }
            app.save_store();
        }
    }
    ui.horizontal(|ui| {
        widgets::small(ui, "Stored encrypted in the keychain.");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled(!entries.is_empty() || !q.is_empty(), egui::Button::new("Clear…").small()).clicked() {
                app.dialog = Some(super::dialogs::Dialog::ClearHistory(Some(host_id.clone())));
            }
        });
    });
}

fn snippets(app: &mut App, ui: &mut egui::Ui, tab: usize) {
    let p = pal(ui);
    let list: Vec<crate::vault::Snippet> = app.vault_data().map(|d| d.snippets.clone()).unwrap_or_default();
    let mut run: Option<(String, bool, bool)> = None;
    egui::ScrollArea::vertical().max_height(ui.available_height() - 40.0).auto_shrink([false, false]).show(ui, |ui| {
        if list.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No snippets yet").font(semibold(14.0)));
                widgets::small(ui, "Save commands you use often, then run them with one click.");
            });
        }
        for s in &list {
            egui::Frame::new().fill(p.hover).corner_radius(8).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&s.name).font(semibold(13.5)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("All tabs").on_hover_text("Run in every connected tab").clicked() {
                            run = Some((s.body.clone(), true, true));
                        }
                        if ui.small_button(Icon::PLAY.with("Run")).on_hover_text("Run in this tab").clicked() {
                            run = Some((s.body.clone(), true, false));
                        }
                        if ui.small_button("Paste").on_hover_text("Type it without pressing Enter").clicked() {
                            run = Some((s.body.clone(), false, false));
                        }
                    });
                });
                let preview: String = s.body.lines().take(3).collect::<Vec<_>>().join("\n");
                ui.label(RichText::new(preview).monospace().size(12.0).color(p.muted));
            });
            ui.add_space(4.0);
        }
    });
    if let Some((body, enter, all)) = run {
        if all {
            for i in 0..app.tabs.len() {
                app.type_into(i, &body, enter);
            }
        } else {
            app.type_into(tab, &body, enter);
        }
    }
    if widgets::button(ui, &Icon::EDIT.with("Manage snippets…")).clicked() {
        app.page = super::app::Page::Snippets;
        app.active = None;
    }
}

fn files(app: &mut App, ui: &mut egui::Ui, tab: usize) {
    let p = pal(ui);
    let notify = app.notify.clone();
    let conn = app.tabs[tab].focused().and_then(|pn| pn.conn.clone());
    let live = app.tabs[tab].focused().is_some_and(|pn| pn.live());
    let needs_open = match &app.tabs[tab].sftp {
        None => true,
        Some(panel) => !panel.demo && panel.conn.as_ref().map(Arc::as_ptr) != conn.as_ref().map(Arc::as_ptr),
    };
    if needs_open {
        if app.demo {
            app.tabs[tab].sftp = Some(SftpPanel::demo());
        } else if let Some(c) = conn {
            let mut fresh = SftpPanel::open(c, notify.clone());
            // Switching between the panes of a split: transfers go on, and stay listed.
            fresh.transfers = app.tabs[tab].sftp.take().map(|old| old.transfers).unwrap_or_default();
            app.tabs[tab].sftp = Some(fresh);
        } else {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(if live { "Opening…" } else { "Not connected" }).font(semibold(14.0)));
                widgets::small(ui, "The file browser uses this tab's SSH connection.");
            });
            return;
        }
    }
    let mut toast = None;
    let Some(panel) = app.tabs[tab].sftp.as_mut() else { return };
    let mut download: Option<String> = None;
    if let Some(t) = panel.poll(&notify, &mut download) {
        toast = Some(t);
    }
    // Toolbar
    let mut go: Option<String> = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if widgets::icon_button(ui, Icon::UP, "Up one folder").clicked() {
            go = Some(sftp::parent(&panel.path));
        }
        if widgets::icon_button(ui, Icon::REFRESH, "Refresh").clicked() {
            go = Some(panel.path.clone());
        }
        if widgets::icon_button(ui, Icon::NEW_FOLDER, "New folder").clicked() {
            panel.new_folder = Some(String::new());
        }
        if widgets::icon_button(ui, Icon::UPLOAD, "Upload files…").clicked() && !panel.demo {
            if let Some(files) = rfd::FileDialog::new().set_title("Upload to the server").pick_files() {
                panel.upload(files, &notify);
            }
        }
        let r = ui.add(egui::TextEdit::singleline(&mut panel.path_edit).desired_width(f32::INFINITY).font(egui::FontId::monospace(12.5)).margin(vec2(6.0, 4.0)));
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            go = Some(panel.path_edit.clone());
        }
    });
    if let Some(g) = go {
        if !panel.demo {
            panel.list(g, &notify);
        }
    }
    if let Some(e) = &panel.error {
        widgets::note(ui, Icon::WARNING, p.danger, e);
    }
    if let Some(name) = &mut panel.new_folder {
        let mut done = None;
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(name).hint_text(widgets::hint_text(ui, "Folder name")).desired_width(180.0));
            r.request_focus();
            if ui.small_button("Create").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                done = Some(true);
            }
            if ui.small_button("Cancel").clicked() {
                done = Some(false);
            }
        });
        match done {
            Some(true) => {
                let n = name.trim().to_string();
                panel.new_folder = None;
                if sftp::safe_name(&n) {
                    let path = sftp::join(&panel.path, &n);
                    panel.op(&notify, format!("Created {n}"), move |s| Box::pin(async move { s.create_dir(path).await.map_err(|e| e.to_string()) }));
                }
            }
            Some(false) => panel.new_folder = None,
            None => {}
        }
    }
    if let Some((old, new)) = &mut panel.rename {
        let mut done = None;
        ui.horizontal(|ui| {
            ui.label("Rename to");
            let r = ui.add(egui::TextEdit::singleline(new).desired_width(160.0));
            if ui.small_button("OK").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                done = Some(true);
            }
            if ui.small_button("Cancel").clicked() {
                done = Some(false);
            }
        });
        match done {
            Some(true) => {
                let (from, to) = (sftp::join(&panel.path, old), new.trim().to_string());
                panel.rename = None;
                if sftp::safe_name(&to) {
                    let to_path = sftp::join(&panel.path, &to);
                    panel.op(&notify, format!("Renamed to {to}"), move |s| Box::pin(async move { s.rename(from, to_path).await.map_err(|e| e.to_string()) }));
                }
            }
            Some(false) => panel.rename = None,
            None => {}
        }
    }
    if let Some((name, dest, target)) = panel.confirm_download.clone() {
        ui.label(RichText::new(format!("{} already exists. Replace it?", target.display())).color(p.warn));
        ui.horizontal(|ui| {
            if ui.small_button("Replace").clicked() {
                panel.confirm_download = None;
                panel.download_now(&name, dest, &notify);
            }
            if ui.small_button("Cancel").clicked() {
                panel.confirm_download = None;
            }
        });
    }
    if let Some((files, clashes)) = panel.confirm_upload.clone() {
        let list = if clashes.len() > 3 { format!("{} and {} more", clashes[..3].join(", "), clashes.len() - 3) } else { clashes.join(", ") };
        ui.label(RichText::new(format!("Already on the server: {list}. Replace?")).color(p.warn));
        ui.horizontal(|ui| {
            if ui.small_button("Replace").clicked() {
                panel.confirm_upload = None;
                panel.upload_now(files.clone(), &notify);
            }
            if ui.small_button("Skip those").clicked() {
                panel.confirm_upload = None;
                let rest: Vec<PathBuf> = files.iter().filter(|f| f.file_name().is_none_or(|n| !clashes.contains(&n.to_string_lossy().to_string()))).cloned().collect();
                if !rest.is_empty() {
                    panel.upload_now(rest, &notify);
                }
            }
            if ui.small_button("Cancel").clicked() {
                panel.confirm_upload = None;
            }
        });
    }
    if let Some(name) = panel.confirm_delete.clone() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Delete {name}?")).color(p.danger));
            if ui.small_button("Delete").clicked() {
                let path = sftp::join(&panel.path, &name);
                panel.confirm_delete = None;
                panel.op(&notify, format!("Deleted {name}"), move |s| Box::pin(async move { sftp::remove(&s, &path, 0).await }));
            }
            if ui.small_button("Cancel").clicked() {
                panel.confirm_delete = None;
            }
        });
    }

    // Listing
    let transfers_h = if panel.transfers.is_empty() { 0.0 } else { 30.0 + 34.0 * panel.transfers.len().min(4) as f32 };
    let mut open_dir = None;
    let mut follow: Option<String> = None;
    egui::ScrollArea::vertical().max_height(ui.available_height() - transfers_h - 26.0).auto_shrink([false, false]).show(ui, |ui| {
        if panel.loading {
            ui.add(egui::Spinner::new().color(p.accent));
        }
        for e in panel.entries.clone() {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
            let sel = panel.selected.as_deref() == Some(e.name.as_str());
            if sel {
                ui.painter().rect_filled(rect, 5.0, p.selected);
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, 5.0, p.hover);
            }
            let icon = if e.is_dir { Icon::FOLDER } else if e.is_link { Icon::LINK } else { Icon::DOCUMENT };
            ui.painter().text(rect.left_center() + vec2(8.0, 0.0), egui::Align2::LEFT_CENTER, icon.glyph(), egui::FontId::proportional(15.0), if e.is_dir { p.warn } else { p.muted });
            let name_rect = egui::Rect::from_min_max(rect.min + vec2(28.0, 0.0), egui::pos2(rect.right() - 80.0, rect.bottom()));
            let g = ui.painter().layout_no_wrap(e.name.clone(), egui::FontId::proportional(13.0), p.text);
            ui.painter().with_clip_rect(name_rect).galley(egui::pos2(name_rect.left(), rect.center().y - g.size().y / 2.0), g, p.text);
            let size = if e.is_dir { String::new() } else { sftp::human_size(e.size) };
            ui.painter().text(rect.right_center() - vec2(8.0, 0.0), egui::Align2::RIGHT_CENTER, size, egui::FontId::proportional(11.5), p.faint);
            let resp = resp.on_hover_text(format!("{}  {}", sftp::perms_string(e.perms), e.name));
            if resp.clicked() {
                panel.selected = Some(e.name.clone());
            }
            if resp.double_clicked() {
                if e.is_dir {
                    open_dir = Some(sftp::join(&panel.path, &e.name));
                } else if e.is_link {
                    follow = Some(e.name.clone());
                } else {
                    download = Some(e.name.clone());
                }
            }
            resp.context_menu(|ui| {
                if e.is_dir && ui.button("Open").clicked() {
                    open_dir = Some(sftp::join(&panel.path, &e.name));
                    ui.close();
                }
                if ui.button("Download…").clicked() {
                    download = Some(e.name.clone());
                    ui.close();
                }
                if ui.button("Rename…").clicked() {
                    panel.rename = Some((e.name.clone(), e.name.clone()));
                    ui.close();
                }
                if ui.button("Copy path").clicked() {
                    ui.ctx().copy_text(sftp::join(&panel.path, &e.name));
                    ui.close();
                }
                ui.separator();
                if ui.button(RichText::new("Delete…").color(p.danger)).clicked() {
                    panel.confirm_delete = Some(e.name.clone());
                    ui.close();
                }
            });
        }
        if !panel.loading && panel.entries.is_empty() && panel.error.is_none() {
            widgets::small(ui, "This folder is empty.");
        }
    });
    if let Some(d) = open_dir {
        if !panel.demo {
            panel.list(d, &notify);
        }
    }
    if let Some(name) = follow {
        panel.follow(name, &notify);
    }
    if let Some(name) = download {
        if !panel.demo {
            if let Some(dir) = rfd::FileDialog::new().set_title("Download to this folder").pick_folder() {
                panel.download(&name, dir, &notify);
            }
        }
    }
    widgets::small(ui, "Drop files from Explorer on the window to upload them here.");
    // Transfers
    if !panel.transfers.is_empty() {
        ui.separator();
        let mut remove = None;
        for (i, t) in panel.transfers.iter().enumerate().rev().take(4) {
            ui.horizontal(|ui| {
                let res = t.result.lock().unwrap().clone();
                let label = match &res {
                    None => t.label.clone(),
                    Some(Ok(_)) => format!("{}  ✓", t.label),
                    Some(Err(e)) => format!("{}  — {e}", t.label),
                };
                ui.add_sized(vec2(ui.available_width() - 60.0, 18.0), egui::ProgressBar::new(t.progress.fraction()).text(RichText::new(label).size(11.5)).desired_height(18.0));
                if res.is_none() {
                    if ui.small_button("Stop").clicked() {
                        t.progress.cancel.store(true, Ordering::Relaxed);
                    }
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                } else if ui.small_button("×").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            panel.transfers.remove(i);
        }
    }
    if let Some(t) = toast {
        app.toast(ui.ctx(), t, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_clashes_are_found() {
        let e = |n: &str| Entry { name: n.into(), is_dir: false, is_link: false, size: 0, mtime: 0, perms: 0 };
        let entries = vec![e("app.conf"), e("data")];
        let files = vec![PathBuf::from("C:/x/app.conf"), PathBuf::from("C:/x/new.txt"), PathBuf::from("C:/y/data")];
        assert_eq!(upload_clashes(&files, &entries), ["app.conf", "data"]);
        assert!(upload_clashes(&[PathBuf::from("C:/x/new.txt")], &entries).is_empty());
    }
}
