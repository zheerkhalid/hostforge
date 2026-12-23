//! Compare two folders and make them equal: options, then a list of everything
//! that would be done. Nothing happens before the last button, and every line
//! can be left out.

use super::{App, FilesView, Work};
use crate::files::ops::{Progress, Tree};
use crate::files::path::Masks;
use crate::files::sync::{self, Action, Direction, Item, Options, Plan};
use crate::files::transfer::{Stamp, TaskHandle, TaskOut};
use crate::sftp::human_size;
use crate::ui::theme::{pal_ctx, Icon, Palette};
use crate::ui::{rtl, widgets};
use eframe::egui::{self, vec2, Align, Align2, FontId, Layout, Rect, RichText, Sense};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::Arc;

enum Stage {
    Options,
    Reading { task: TaskHandle, here: Receiver<Result<Tree, crate::files::error::FsError>>, progress: Arc<Progress>, local: Option<Tree>, remote: Option<Tree> },
    Preview,
}

pub struct Sync {
    pub local: String,
    pub remote: String,
    pub opt: Options,
    pub exclude: String,
    pub plan: Plan,
    stage: Stage,
    error: Option<String>,
    /// Only this kind is shown.
    only: Option<Action>,
    notes_open: bool,
}

impl Drop for Sync {
    fn drop(&mut self) {
        self.stop();
    }
}

fn stamp(s: Option<Stamp>, dir: bool) -> String {
    match s {
        None => "–".into(),
        Some(_) if dir => "folder".into(),
        Some(s) => format!("{}  {}", human_size(s.size), s.mtime.map(crate::files::time::show).unwrap_or_default()),
    }
}

/// A check box at a fixed place that does not push the rows apart.
fn tick(ui: &mut egui::Ui, r: Rect, on: &mut bool) -> egui::Response {
    let mut c = ui.new_child(egui::UiBuilder::new().id_salt(("tick", r.top() as i32)).max_rect(r));
    c.spacing_mut().interact_size = vec2(18.0, 18.0);
    widgets::square(&mut c);
    c.add(egui::Checkbox::without_text(on))
}

impl Sync {
    pub fn new(v: &FilesView) -> Sync {
        Sync {
            local: v.left.path.clone(),
            remote: v.right.path.clone(),
            opt: Options { times_kept: v.caps.set_mtime, ..Default::default() },
            exclude: String::new(),
            plan: Plan::default(),
            stage: Stage::Options,
            error: None,
            only: None,
            notes_open: false,
        }
    }

    /// For the demo: straight to the list.
    pub fn preview(mut self, plan: Plan) -> Sync {
        self.plan = plan;
        self.stage = Stage::Preview;
        self
    }

    fn stop(&self) {
        if let Stage::Reading { task, progress, .. } = &self.stage {
            task.progress.cancel.store(true, Ordering::Relaxed);
            progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn compare(&mut self, v: &FilesView, app: &mut App) {
        if app.demo {
            self.plan = super::demo::plan();
            self.stage = Stage::Preview;
            return;
        }
        self.error = None;
        // Unfinished transfers of HostForge are never part of a comparison.
        let masks = Masks::parse(&format!("{};*.hfpart;*.hfold", self.exclude));
        match app.files.engine.task(&v.site(), Work::Scan { root: self.remote.clone(), masks: masks.clone() }) {
            Ok(task) => {
                let progress = Arc::new(Progress::default());
                let (tx, here) = std::sync::mpsc::channel();
                let (p, root, notify) = (progress.clone(), PathBuf::from(&self.local), app.notify.clone());
                crate::ssh::runtime().spawn_blocking(move || {
                    let _ = tx.send(sync::scan_local(&root, &masks, &p));
                    notify();
                });
                self.stage = Stage::Reading { task, here, progress, local: None, remote: None };
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let Stage::Reading { task, here, local, remote, .. } = &mut self.stage else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
        let mut error = None;
        if let Ok(r) = here.try_recv() {
            match r {
                Ok(t) => *local = Some(t),
                Err(e) => error = Some(format!("{}: {}", self.local, e.message)),
            }
        }
        if remote.is_none() {
            match task.result.try_recv() {
                Ok(Ok(TaskOut::Tree(t))) => *remote = Some(t),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => error = Some(format!("{}: {}", self.remote, e.message)),
                Err(_) => {}
            }
        }
        if let (Some(l), Some(r), None) = (&local, &remote, &error) {
            self.plan = sync::plan(l, r, &self.opt);
            self.stage = Stage::Preview;
            self.only = None;
        } else if error.is_some() {
            self.stop();
            self.error = error;
            self.stage = Stage::Options;
        }
    }

    /// Returns false when the window should close.
    pub fn show(&mut self, v: &mut FilesView, app: &mut App, ctx: &egui::Context) -> bool {
        let p = pal_ctx(ctx);
        let (mut keep, mut compare, mut back, mut apply) = (true, false, false, false);
        let wide = matches!(self.stage, Stage::Preview);
        let w = if wide { (ctx.screen_rect().width() - 120.0).clamp(560.0, 980.0) } else { 560.0 };
        let esc = widgets::modal(ctx, "files-sync", w, |ui| {
            widgets::modal_title(ui, "Compare and synchronise");
            for (i, t) in [(Icon::PC, &self.local), (Icon::SERVER, &self.remote)] {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i.glyph()).size(13.0).color(p.muted));
                    rtl::label(ui, t, 13.0, p.text);
                });
            }
            ui.add_space(8.0);
            match &mut self.stage {
                Stage::Options => {
                    if let Some(e) = &self.error {
                        widgets::note(ui, Icon::WARNING, p.danger, e);
                        ui.add_space(6.0);
                    }
                    let o = &mut self.opt;
                    ui.radio_value(&mut o.direction, Direction::Upload, "Make the server like this PC (upload)");
                    ui.radio_value(&mut o.direction, Direction::Download, "Make this PC like the server (download)");
                    ui.radio_value(&mut o.direction, Direction::Both, "Both ways: the newer file goes to the other side");
                    ui.add_space(8.0);
                    widgets::section(ui, "A file is different when");
                    ui.horizontal(|ui| {
                        crate::ui::widgets::check(ui, &mut o.by_time, "its time differs");
                        ui.add_space(12.0);
                        crate::ui::widgets::check(ui, &mut o.by_size, "its size differs");
                    });
                    if o.by_time && !o.times_kept {
                        widgets::small(ui, "This server does not let HostForge set file times, so an uploaded file counts as equal when it is newer there.");
                    }
                    ui.add_space(8.0);
                    widgets::section(ui, "Leave out");
                    widgets::text_field(ui, &mut self.exclude, "For example: *.log; node_modules/; .git/", ui.available_width() - 20.0);
                    ui.add_space(8.0);
                    ui.add_enabled_ui(o.direction != Direction::Both, |ui| crate::ui::widgets::check(ui, &mut o.delete, if o.direction == Direction::Download { "Also delete files on this PC that are not on the server" } else { "Also delete files on the server that are not on this PC" }));
                    if o.direction == Direction::Both {
                        o.delete = false;
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        widgets::small(ui, "You will see a list first. Nothing is changed yet.");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let ready = !self.local.is_empty() && !self.remote.is_empty() && (o.by_time || o.by_size);
                            compare = widgets::primary_button(ui, "Compare", ready).clicked();
                            keep = !widgets::button(ui, "Cancel").clicked();
                        });
                    });
                }
                Stage::Reading { task, progress, local, remote, .. } => {
                    for (t, pr, done) in [("This PC", &**progress, local.is_some()), ("Server", &*task.progress, remote.is_some())] {
                        ui.horizontal(|ui| {
                            if done {
                                ui.label(RichText::new(Icon::CHECK.glyph()).color(p.ok));
                            } else {
                                ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                            }
                            ui.label(format!("{t}: {} items read", pr.count.load(Ordering::Relaxed)));
                        });
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| back = widgets::button(ui, "Stop").clicked());
                }
                Stage::Preview => self.list(ui, &p, &mut keep, &mut back, &mut apply),
            }
        });
        if compare {
            self.compare(v, app);
        }
        if back {
            self.stop();
            self.stage = Stage::Options;
        }
        if apply {
            self.apply(v, app, ctx);
            return false;
        }
        keep && !(esc && !matches!(self.stage, Stage::Reading { .. }))
    }

    fn list(&mut self, ui: &mut egui::Ui, p: &Palette, keep: &mut bool, back: &mut bool, apply: &mut bool) {
        let kinds = [(Action::Upload, "Upload", Icon::UPLOAD, p.accent), (Action::Download, "Download", Icon::DOWNLOAD, p.accent), (Action::DeleteRemote, "Delete on the server", Icon::DELETE, p.danger), (Action::DeleteLocal, "Delete on this PC", Icon::DELETE, p.danger)];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if widgets::chip(ui, &format!("All ({})", self.plan.items.len()), self.only.is_none(), None).clicked() {
                self.only = None;
            }
            for (a, t, _, c) in kinds {
                let n = self.plan.items.iter().filter(|i| i.action == a).count();
                if n > 0 && widgets::chip(ui, &format!("{t} ({n})"), self.only == Some(a), (c == p.danger).then_some(c)).clicked() {
                    self.only = if self.only == Some(a) { None } else { Some(a) };
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                widgets::small(ui, &format!("{} already equal", self.plan.equal));
            });
        });
        ui.add_space(4.0);
        let shown: Vec<usize> = (0..self.plan.items.len()).filter(|i| self.only.is_none_or(|o| self.plan.items[*i].action == o)).collect();
        let h = (ui.ctx().screen_rect().height() - 360.0).clamp(160.0, 460.0);
        let full = ui.available_width();
        // Name, this PC, server, reason
        let (c1, c2, c3) = (full * 0.44, full * 0.62, full * 0.80);
        let (head, _) = ui.allocate_exact_size(vec2(full, 22.0), Sense::hover());
        let mut all = !shown.is_empty() && shown.iter().all(|i| self.plan.items[*i].on);
        let r = Rect::from_min_size(head.min + vec2(6.0, 1.0), vec2(22.0, 20.0));
        if tick(ui, r, &mut all).on_hover_text("Tick or untick all shown lines").changed() {
            for i in &shown {
                self.plan.items[*i].on = all;
            }
        }
        for (x, t) in [(56.0, "Name"), (c1, "This PC"), (c2, "Server"), (c3, "Why")] {
            ui.painter().text(head.left_center() + vec2(x, 0.0), Align2::LEFT_CENTER, t, FontId::proportional(12.0), p.muted);
        }
        ui.painter().hline(head.x_range(), head.bottom(), egui::Stroke::new(1.0_f32, p.border));
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().max_height(h).min_scrolled_height(h).auto_shrink([false, false]).show_rows(ui, 26.0, shown.len(), |ui, range| {
                for n in range {
                    let it: &mut Item = &mut self.plan.items[shown[n]];
                    let (rect, resp) = ui.allocate_exact_size(vec2(full, 26.0), Sense::click());
                    if resp.hovered() {
                        ui.painter().rect_filled(rect, 5.0, p.hover.gamma_multiply(0.6));
                    }
                    if resp.clicked() {
                        it.on = !it.on;
                    }
                    tick(ui, Rect::from_min_size(rect.min + vec2(6.0, 3.0), vec2(22.0, 20.0)), &mut it.on);
                    let (_, _, ic, c) = kinds.iter().find(|k| k.0 == it.action).copied().unwrap_or(kinds[0]);
                    let q = ui.painter_at(rect);
                    let on = |c: egui::Color32| if it.on { c } else { c.gamma_multiply(0.45) };
                    let at = |x: f32| rect.left_center() + vec2(x, 0.0);
                    q.text(at(42.0), Align2::CENTER_CENTER, ic.glyph(), FontId::proportional(13.0), on(c));
                    let name = if matches!(it.action, Action::Download | Action::DeleteRemote) { &it.remote } else { &it.local };
                    let name = if it.dir { format!("{name}/") } else { name.clone() };
                    rtl::text(&q, at(56.0), c1 - 64.0, &name, 13.0, on(p.text));
                    rtl::text(&q, at(c1), c2 - c1 - 8.0, &stamp(it.here, it.dir), 12.0, on(p.muted));
                    rtl::text(&q, at(c2), c3 - c2 - 8.0, &stamp(it.there, it.dir), 12.0, on(p.muted));
                    rtl::text(&q, at(c3), full - c3 - 4.0, it.why, 12.0, on(p.muted));
                    resp.on_hover_text(name);
                }
            });
        });
        if self.plan.items.is_empty() {
            ui.label(RichText::new("Both folders are equal. There is nothing to do.").color(p.ok));
        }
        if !self.plan.notes.is_empty() {
            let t = format!("{} left out for safety {}", self.plan.notes.len(), if self.notes_open { "(hide)" } else { "(show)" });
            if ui.link(RichText::new(t).size(12.5)).clicked() {
                self.notes_open = !self.notes_open;
            }
            if self.notes_open {
                egui::ScrollArea::vertical().id_salt("notes").max_height(90.0).show(ui, |ui| {
                    for (a, b) in self.plan.notes.iter().take(500) {
                        rtl::label(ui, &format!("{a}: {b}"), 12.0, p.warn);
                    }
                });
            }
        }
        ui.add_space(10.0);
        let on: Vec<&Item> = self.plan.items.iter().filter(|i| i.on).collect();
        let del = on.iter().filter(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote)).count();
        let copy = on.len() - del;
        let bytes: u64 = on.iter().map(|i| i.size()).sum();
        ui.horizontal(|ui| {
            widgets::small(ui, &format!("{copy} to copy ({}), {del} to delete", human_size(bytes)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let go = !on.is_empty();
                *apply = if del > 0 { widgets::danger_button(ui, &format!("Copy {copy}, delete {del}"), go) } else { widgets::primary_button(ui, &format!("Copy {copy}"), go) }.clicked();
                *back = widgets::button(ui, "Back").clicked();
                *keep = !widgets::button(ui, "Cancel").clicked();
            });
        });
    }

    fn apply(&mut self, v: &mut FilesView, app: &mut App, ctx: &egui::Context) {
        if app.demo {
            app.toast(ctx, "Nothing is changed in the demo.", false);
            return;
        }
        let s = sync::steps(&self.plan, Path::new(&self.local), &self.remote);
        v.enqueue(app, ctx, s.jobs);
        if !s.delete_remote.is_empty() {
            v.work(app, ctx, "Deleting", Work::Remove(s.delete_remote));
        }
        if !s.delete_local.is_empty() {
            let list = s.delete_local;
            v.local_op(app.notify.clone(), move || {
                let o = sync::delete_local(&list);
                match o.failed.first() {
                    Some((p, why)) => Err(crate::files::error::FsError::new(crate::files::error::Kind::Other, format!("{} not deleted. {p}: {why}", o.failed.len()))),
                    None => Ok(None),
                }
            });
        }
    }
}
