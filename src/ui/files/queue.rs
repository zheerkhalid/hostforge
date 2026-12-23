//! Transfers below the two panes: running and waiting ones, failed ones with
//! their reason, finished ones, and the log. Also the question what to do with
//! a file that exists already.

use super::{App, Bottom, FilesView};
use crate::files::log::Dir;
use crate::files::transfer::{Ask, Finished, Row, RowState, Rule, Summary};
use crate::sftp::human_size;
use crate::ui::theme::{pal, pal_ctx, Icon, Palette};
use crate::ui::{rtl, widgets};
use eframe::egui::{self, vec2, Align, Align2, FontId, Layout, Rect, RichText, Sense, Ui};

const ROW: f32 = 28.0;

fn summary(app: &App) -> Summary {
    match &app.files.demo_queue {
        Some(d) => d.summary(),
        None => app.files.engine.summary(),
    }
}

fn rows(app: &App, b: Bottom, r: std::ops::Range<usize>) -> Vec<Row> {
    if let Some(d) = &app.files.demo_queue {
        return d.rows(b, r);
    }
    let e = &app.files.engine;
    match b {
        Bottom::Queue => e.queue_rows(r.start, r.end),
        Bottom::Failed => e.failed_rows(r.start, r.end),
        _ => e.done_rows(r.start, r.end),
    }
}

pub fn asks(app: &App) -> bool {
    app.files.demo_queue.as_ref().map_or_else(|| app.files.engine.first_ask().is_some(), |d| d.ask.is_some())
}

/// (open transfers, failed ones)
pub fn counts(app: &App) -> (usize, usize) {
    let s = summary(app);
    (s.active + s.waiting + s.paused + s.asking + s.no_site, s.failed)
}

pub fn duration(s: u64) -> String {
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min {:02} s", s / 60, s % 60),
        _ => format!("{} h {:02} min", s / 3600, s / 60 % 60),
    }
}

fn speed(v: f64) -> String {
    format!("{}/s", human_size(v as u64))
}

pub fn short(app: &App) -> Option<String> {
    let s = summary(app);
    if s.active == 0 {
        return None;
    }
    let mut t = vec![format!("{} transfer{}", s.active, if s.active == 1 { "" } else { "s" })];
    if s.down > 1.0 {
        t.push(format!("↓ {}", speed(s.down)));
    }
    if s.up > 1.0 {
        t.push(format!("↑ {}", speed(s.up)));
    }
    if let Some(e) = s.eta() {
        t.push(format!("{} left", duration(e)));
    }
    Some(t.join("  ·  "))
}

pub fn bottom(v: &mut FilesView, app: &mut App, ui: &mut Ui) {
    let p = pal(ui);
    let Some(cur) = v.bottom else { return };
    let s = summary(app);
    let open = s.active + s.waiting + s.paused + s.asking + s.no_site;
    egui::Frame::new().fill(p.card).stroke(egui::Stroke::new(1.0_f32, p.border)).corner_radius(10).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_height(ui.available_height());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (b, t, n) in [(Bottom::Queue, "Transfers", open), (Bottom::Failed, "Failed", s.failed), (Bottom::Done, "Finished", s.done), (Bottom::Log, "Log", 0)] {
                let label = if n > 0 { format!("{t} ({n})") } else { t.to_string() };
                if widgets::chip(ui, &label, cur == b, (b == Bottom::Failed && n > 0).then_some(p.danger)).clicked() {
                    v.bottom = Some(b);
                    v.queue_sel.clear();
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if widgets::icon_button(ui, Icon::CLOSE, "Hide").clicked() {
                    v.bottom = None;
                }
                let e = app.files.engine.clone();
                let sel: Vec<u64> = v.queue_sel.iter().copied().collect();
                match cur {
                    Bottom::Queue => {
                        if widgets::icon_button(ui, Icon::STOP, if sel.is_empty() { "Cancel everything" } else { "Cancel the selected" }).clicked() {
                            if sel.is_empty() {
                                e.cancel_all();
                            } else {
                                e.cancel(&sel);
                            }
                        }
                        if s.all_paused {
                            if widgets::icon_button(ui, Icon::PLAY, "Go on").clicked() {
                                e.pause_all(false);
                            }
                        } else if widgets::icon_button(ui, Icon::PAUSE, "Pause everything").clicked() {
                            e.pause_all(true);
                        }
                        limits(app, ui);
                        if s.up + s.down > 1.0 {
                            let eta = s.eta().map(|t| format!("  ·  {} left", duration(t))).unwrap_or_default();
                            let mut t = Vec::new();
                            if s.down > 1.0 {
                                t.push(format!("↓ {}", speed(s.down)));
                            }
                            if s.up > 1.0 {
                                t.push(format!("↑ {}", speed(s.up)));
                            }
                            ui.add_space(6.0);
                            ui.label(RichText::new(format!("{}{eta}", t.join("  "))).size(12.5).color(p.muted));
                        } else if s.all_paused {
                            ui.label(RichText::new("Paused").size(12.5).color(p.warn));
                        }
                    }
                    Bottom::Failed => {
                        if widgets::icon_button(ui, Icon::DELETE, "Clear the list").clicked() {
                            e.clear_failed();
                        }
                        if s.failed > 0 && widgets::button(ui, &Icon::RESTART.with(if sel.is_empty() { "Try all again" } else { "Try again" })).clicked() {
                            e.retry(&sel);
                            v.queue_sel.clear();
                            v.bottom = Some(Bottom::Queue);
                        }
                    }
                    Bottom::Done => {
                        if widgets::icon_button(ui, Icon::DELETE, "Clear the list").clicked() {
                            e.clear_done();
                        }
                    }
                    Bottom::Log => {
                        if let Some(c) = &v.conn {
                            if widgets::icon_button(ui, Icon::DELETE, "Clear the log").clicked() {
                                c.log.clear();
                            }
                            if widgets::icon_button(ui, Icon::COPY, "Copy the log (passwords are never in it)").clicked() {
                                ui.ctx().copy_text(c.log.text());
                            }
                        }
                    }
                }
            });
        });
        for x in &s.sites {
            let name = app.store.host(&x.id).map(|h| h.display_name()).unwrap_or_else(|| v.host.display_name());
            match (&x.stopped, x.retry_in) {
                (Some(why), _) => {
                    ui.horizontal(|ui| {
                        if widgets::button(ui, "Try again").clicked() {
                            app.files.engine.retry_site(&x.id);
                        }
                        rtl::label(ui, &format!("{name}: stopped. {why}"), 12.5, p.danger);
                    });
                }
                (None, Some(t)) => {
                    ui.label(RichText::new(format!("{name}: no connection. Trying again in {t} s.")).size(12.5).color(p.warn));
                }
                _ => {}
            }
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        if cur == Bottom::Log {
            log(v, ui, &p);
            return;
        }
        let n = match cur {
            Bottom::Queue => open,
            Bottom::Failed => s.failed,
            _ => s.done,
        };
        if n == 0 {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(match cur {
                    Bottom::Queue => "Nothing to transfer. Select files and press Upload or Download, or drag them.",
                    Bottom::Failed => "Nothing failed.",
                    _ => "Nothing finished yet.",
                }).color(p.faint));
            });
            return;
        }
        egui::ScrollArea::vertical().id_salt(("queue", cur as u8)).auto_shrink([false, false]).show_rows(ui, ROW, n, |ui, r| {
            for x in rows(app, cur, r) {
                row(v, app, ui, &p, &x, cur);
            }
        });
    });
}

fn row(v: &mut FilesView, app: &mut App, ui: &mut Ui, p: &Palette, x: &Row, cur: Bottom) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let id = x.job.id;
    let sel = v.queue_sel.contains(&id);
    if sel || resp.hovered() {
        ui.painter().rect_filled(rect.shrink(1.0), 6.0, if sel { p.selected } else { p.hover.gamma_multiply(0.6) });
    }
    if resp.clicked() || (resp.secondary_clicked() && !sel) {
        if !ui.input(|i| i.modifiers.ctrl) {
            v.queue_sel.clear();
        }
        if !v.queue_sel.remove(&id) || resp.secondary_clicked() {
            v.queue_sel.insert(id);
        }
    }
    let q = ui.painter_at(rect);
    let y = rect.center().y;
    let up = x.job.up;
    q.text(egui::pos2(rect.left() + 14.0, y), Align2::CENTER_CENTER, if up { Icon::UPLOAD } else { Icon::DOWNLOAD }.glyph(), FontId::proportional(13.0), p.accent);
    let right = 330.0_f32.min(rect.width() * 0.5);
    let nw = (rect.width() - right - 30.0).max(40.0);
    let name = if x.job.folder { format!("{} (folder)", x.job.name()) } else { x.job.name() };
    let used = rtl::text(&q, egui::pos2(rect.left() + 28.0, y), nw * 0.55, &name, 13.0, p.text);
    let to = if up { x.job.remote.clone() } else { x.job.local.display().to_string() };
    rtl::text(&q, egui::pos2(rect.left() + 38.0 + used, y), nw - used - 14.0, &to, 12.0, p.faint);
    let area = Rect::from_min_max(egui::pos2(rect.right() - right, rect.top()), rect.max);
    let small = |t: &str, c| {
        rtl::text(&q, egui::pos2(area.left(), y), area.width() - 8.0, t, 12.5, c);
    };
    match x.state {
        RowState::Active => {
            let f = if x.job.size > 0 { (x.done as f32 / x.job.size as f32).clamp(0.0, 1.0) } else { 0.0 };
            let bar = Rect::from_min_size(egui::pos2(area.left(), y - 3.0), vec2(110.0, 6.0));
            q.rect_filled(bar, 3.0, p.border);
            q.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * f, 6.0)), 3.0, p.accent);
            let t = if x.job.size == 0 {
                "starting…".to_string()
            } else {
                let left = if x.speed > 1.0 { format!("  ·  {}", duration((x.job.size.saturating_sub(x.done) as f64 / x.speed).ceil() as u64)) } else { String::new() };
                format!("{:.0} %  of {}{left}", f * 100.0, human_size(x.job.size))
            };
            q.text(egui::pos2(bar.right() + 10.0, y), Align2::LEFT_CENTER, t, FontId::proportional(12.5), p.muted);
        }
        RowState::Asking => small("Already exists: waiting for your answer", p.warn),
        RowState::Waiting => small(&if x.job.folder { "Waiting".into() } else { format!("Waiting  ·  {}", human_size(x.job.size)) }, p.muted),
        RowState::Paused => small("Paused", p.warn),
        RowState::NoSite => small("Waits until you open this host's files", p.muted),
        RowState::Retry(s) => small(&format!("Again in {s} s. {}", x.note.as_deref().unwrap_or("")), p.warn),
        RowState::Failed => small(x.note.as_deref().unwrap_or("Failed"), p.danger),
        RowState::Done => small(&format!("Done  ·  {}", human_size(x.job.size)), p.ok),
        RowState::Skipped => small(&format!("Left out. {}", x.note.as_deref().unwrap_or("")), p.muted),
    }
    let resp = match &x.note {
        Some(n) => resp.on_hover_text(format!("{}\n{n}", if up { &x.job.remote } else { &to })),
        None => resp,
    };
    resp.context_menu(|ui| {
        ui.set_min_width(200.0);
        let e = app.files.engine.clone();
        let ids: Vec<u64> = v.queue_sel.iter().copied().collect();
        let item = super::list::item;
        match cur {
            Bottom::Queue => {
                if x.state == RowState::Paused && item(ui, Icon::PLAY, "Go on", "", true) {
                    e.pause(&ids, false);
                }
                if x.state != RowState::Paused && item(ui, Icon::PAUSE, "Pause", "", true) {
                    e.pause(&ids, true);
                }
                let w = !matches!(x.state, RowState::Active | RowState::Asking);
                for (ic, t, by) in [(Icon::UP, "First", i64::MIN), (Icon::UP, "Earlier", -1), (Icon::DOWN, "Later", 1), (Icon::DOWN, "Last", i64::MAX)] {
                    if item(ui, ic, t, "", w) {
                        e.shift(&ids, by);
                    }
                }
                ui.separator();
                if item(ui, Icon::STOP, "Cancel", "", true) {
                    e.cancel(&ids);
                }
            }
            Bottom::Failed => {
                if item(ui, Icon::RESTART, "Try again", "", true) {
                    e.retry(&ids);
                }
                if item(ui, Icon::DELETE, "Remove from the list", "", true) {
                    e.cancel(&ids);
                }
            }
            _ => {}
        }
        if item(ui, Icon::COPY, "Copy the details", "", true) {
            ui.ctx().copy_text(format!("{}\r\n{}\r\n{}", x.job.local.display(), x.job.remote, x.note.as_deref().unwrap_or("")));
        }
    });
}

fn limits(app: &mut App, ui: &mut Ui) {
    let p = pal(ui);
    let s = &app.settings;
    let on = s.limit_up > 0 || s.limit_down > 0;
    let r = ui.menu_button(RichText::new(Icon::SPEED.glyph()).size(14.0).color(if on { p.accent } else { p.muted }), |ui| {
        ui.set_min_width(250.0);
        let mut changed = false;
        ui.label(RichText::new("Speed limit (0 = none)").size(12.5).color(p.muted));
        for (t, v) in [("Upload", &mut app.settings.limit_up), ("Download", &mut app.settings.limit_down)] {
            ui.horizontal(|ui| {
                ui.add_sized(vec2(80.0, 24.0), egui::Label::new(t));
                changed |= ui.add(egui::DragValue::new(v).range(0..=1_000_000).speed(16).suffix(" KB/s")).changed();
            });
        }
        if changed {
            app.apply_limits();
            app.save_settings();
        }
    });
    r.response.on_hover_text("Limit the speed");
}

fn log(v: &mut FilesView, ui: &mut Ui, p: &Palette) {
    let Some(l) = v.conn.as_ref().map(|c| c.log.clone()).or_else(super::demo::log) else { return };
    let n = l.len();
    ui.add_space(4.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::both().id_salt("log").auto_shrink([false, false]).stick_to_bottom(v.log_follow).show_rows(ui, 18.0, n, |ui, r| {
        for x in l.slice(r.start, r.end) {
            let c = match x.dir {
                Dir::Error => p.danger,
                Dir::Sent => p.accent,
                Dir::Received => p.text,
                Dir::Note => p.muted,
            };
            ui.add(egui::Label::new(RichText::new(crate::files::log::line_text(&x)).monospace().size(12.0).color(c)).extend());
        }
    });
}

pub fn finished(app: &mut App, ctx: &egui::Context, f: Finished) {
    let mut t = match f.ok {
        0 => "No files were transferred".to_string(),
        1 => format!("Transfer finished: 1 file, {}", human_size(f.bytes)),
        n => format!("Transfers finished: {n} files, {}", human_size(f.bytes)),
    };
    if f.skipped > 0 {
        t += &format!(", {} left out", f.skipped);
    }
    if f.failed > 0 {
        t += &format!(", {} FAILED (see Transfers)", f.failed);
    }
    app.toast(ctx, t, f.failed > 0);
    // Flashes the button in the taskbar when the window is in the background.
    if !ctx.input(|i| i.focused) {
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
    }
}

/// The question about a file that exists already.
pub fn conflict(app: &mut App, ctx: &egui::Context) {
    let ask: Option<Ask> = match &app.files.demo_queue {
        Some(d) => d.ask.clone(),
        None => app.files.engine.first_ask(),
    };
    let Some(a) = ask else { return };
    let p = pal_ctx(ctx);
    let mut answer: Option<Option<Rule>> = None;
    let (s, t) = (&a.source, &a.target);
    let newer = match (s.mtime, t.mtime) {
        (Some(x), Some(y)) if (x - y).abs() > s.mtime_step.max(t.mtime_step).max(2) as i64 => (x - y).signum(),
        _ => 0,
    };
    let gone = t.name.is_empty() && t.size == 0 && t.mtime.is_none() && a.why.is_some();
    widgets::modal(ctx, "files-conflict", 560.0, |ui| {
        widgets::modal_title(ui, if a.why.is_some() { "The file changed" } else { "This file already exists" });
        if let Some(w) = &a.why {
            widgets::note(ui, Icon::WARNING, p.warn, w);
            ui.add_space(4.0);
        }
        rtl::label(ui, &a.job.name(), 15.0, p.text);
        ui.add_space(4.0);
        let (here, there) = (a.job.local.display().to_string(), a.job.remote.clone());
        let (from, to) = if a.job.up { (&here, &there) } else { (&there, &here) };
        let (ft, tt) = if a.job.up { ("On this PC (new)", "On the server (will be replaced)") } else { ("On the server (new)", "On this PC (will be replaced)") };
        super::dialogs::side(ui, ft, from, Some(s), if newer > 0 { "newer" } else { "" });
        ui.add_space(6.0);
        super::dialogs::side(ui, tt, to, (!gone).then_some(t), if newer < 0 { "newer" } else { "" });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            for (r, on) in [(Rule::IfNewer, newer != 0), (Rule::IfSizeDiffers, true), (Rule::Resume, t.size < s.size && t.size > 0 && a.why.is_none()), (Rule::Rename, true)] {
                if a.job.edit.is_some() && r != Rule::Rename {
                    continue;
                }
                let tip = match r {
                    Rule::IfNewer => "Replace it only if the new file is newer",
                    Rule::IfSizeDiffers => "Replace it only if the sizes differ",
                    Rule::Resume => "The existing file is the beginning of the new one: add the rest",
                    _ => "Save the new file under another name, such as \"name (2)\"",
                };
                if widgets::button_enabled(ui, r.label(), on || app.files.for_all).on_hover_text(tip).clicked() {
                    answer = Some(Some(r));
                }
            }
        });
        ui.add_space(6.0);
        if a.job.edit.is_none() {
            crate::ui::widgets::check(ui, &mut app.files.for_all, "Do this for all files of this transfer");
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if widgets::button(ui, "Cancel the transfer").clicked() {
                answer = Some(None);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary_button(ui, "Overwrite", true).clicked() {
                    answer = Some(Some(Rule::Overwrite));
                }
                if widgets::button(ui, "Skip").clicked() {
                    answer = Some(Some(Rule::Skip));
                }
            });
        });
    });
    if let Some(r) = answer {
        if app.files.demo_queue.is_some() {
            if let Some(d) = &mut app.files.demo_queue {
                d.ask = None;
            }
            return;
        }
        let all = app.files.for_all && a.job.edit.is_none();
        app.files.engine.answer(a.job.id, r, all);
        app.files.for_all = false;
    }
}
