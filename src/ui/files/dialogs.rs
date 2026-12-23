//! The questions and small windows of the Files view.

use super::list::item;
use super::{Act, App, FilesView, Work};
use crate::files::error::{FsError, Kind};
use crate::files::ops::Found;
use crate::files::path as rpath;
use crate::files::transfer::{NewJob, TaskHandle, TaskOut};
use crate::files::types::{perms_text, Entry};
use crate::sftp::human_size;
use crate::ui::theme::{pal, pal_ctx, Icon};
use crate::ui::{rtl, widgets};
use eframe::egui::{self, vec2, Align, FontId, Key, Layout, RichText, Sense, Ui};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

#[derive(Clone, Debug, PartialEq)]
pub enum NameFor {
    Folder,
    File,
    Rename(String),
}

pub struct Find {
    pub what: String,
    pub root: String,
    task: Option<TaskHandle>,
    pub found: Vec<Found>,
    pub state: String,
    selected: Option<usize>,
    focus: bool,
}

impl Find {
    pub fn new(root: String) -> Find {
        Find { what: String::new(), root, task: None, found: vec![], state: String::new(), selected: None, focus: true }
    }
}

pub enum Dialog {
    Name { what: NameFor, right: bool, text: String, error: Option<String>, focus: bool },
    Delete { right: bool, names: Vec<String>, folders: usize },
    Perms { paths: Vec<String>, name: String, mode: u32, octal: String, any_dir: bool, recursive: bool, dirs_x: bool },
    Props { entry: Entry, path: String, right: bool, target: Option<Box<Entry>>, size: Option<Size> },
    Find(Find),
    Failures { title: String, list: Vec<(String, String)> },
    Move { right: bool, names: Vec<String>, to: String },
    Sync(Box<super::sync::Sync>),
}

/// Counting what is in a folder, for Properties.
pub enum Size {
    Server(TaskHandle, Option<(u64, u64)>),
    Local(std::sync::Arc<crate::files::ops::Progress>, std::sync::Arc<std::sync::atomic::AtomicBool>, std::sync::Arc<std::sync::atomic::AtomicU64>),
}

impl Drop for Size {
    fn drop(&mut self) {
        if let Size::Local(p, ..) = self {
            p.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Dialog {
    pub fn name(what: NameFor, right: bool) -> Dialog {
        let text = if let NameFor::Rename(n) = &what { n.clone() } else { String::new() };
        Dialog::Name { what, right, text, error: None, focus: true }
    }
    pub fn perms(sel: &[Entry], folder: &str) -> Dialog {
        let mode = sel.iter().find_map(|e| e.perms).unwrap_or(0o644);
        Dialog::Perms {
            paths: sel.iter().map(|e| rpath::join(folder, &e.name)).collect(),
            name: if sel.len() == 1 { sel[0].name.clone() } else { format!("{} items", sel.len()) },
            mode,
            octal: format!("{mode:03o}"),
            any_dir: sel.iter().any(|e| e.is_dir()),
            recursive: false,
            dirs_x: true,
        }
    }
}

pub fn stat_arrived(v: &mut FilesView, p: &str, e: Option<Entry>) {
    if let Some(Dialog::Props { path, target, .. }) = &mut v.dialog {
        if path == p {
            *target = e.map(Box::new);
        }
    }
}

/// Results that arrive while a dialog is open.
pub fn poll(v: &mut FilesView, app: &mut App, ctx: &egui::Context) {
    match &mut v.dialog {
        Some(Dialog::Find(f)) => {
            if let Some(t) = &f.task {
                let new = std::mem::take(&mut *t.found.lock().unwrap());
                f.found.extend(new);
                let n = t.progress.count.load(Ordering::Relaxed);
                match t.result.try_recv() {
                    Ok(r) => {
                        f.found.extend(std::mem::take(&mut *t.found.lock().unwrap()));
                        f.state = match r {
                            Ok(TaskOut::Tree(tr)) => {
                                let skip = if tr.unread.is_empty() { String::new() } else { format!(" {} folders could not be read.", tr.unread.len()) };
                                format!("{} found among {n}.{skip}", f.found.len())
                            }
                            Ok(_) => String::new(),
                            Err(e) if e.kind == Kind::Cancelled => format!("Stopped. {} found among {n}.", f.found.len()),
                            Err(e) => e.message,
                        };
                        f.task = None;
                    }
                    Err(_) => {
                        f.state = format!("Searching… {} found among {n}", f.found.len());
                        ctx.request_repaint_after(std::time::Duration::from_millis(200));
                    }
                }
            }
        }
        Some(Dialog::Props { size: Some(Size::Server(t, done)), .. }) if done.is_none() => match t.result.try_recv() {
            Ok(Ok(_)) => *done = Some((t.progress.count.load(Ordering::Relaxed), t.progress.bytes.load(Ordering::Relaxed))),
            Ok(Err(e)) => {
                *done = Some((0, 0));
                app.toast(ctx, e.message, true);
            }
            Err(_) => ctx.request_repaint_after(std::time::Duration::from_millis(200)),
        },
        Some(Dialog::Sync(s)) => s.poll(ctx),
        _ => {}
    }
}

fn buttons(ui: &mut Ui, ok: &str, on: bool, danger: bool) -> (bool, bool) {
    ui.add_space(12.0);
    let mut r = (false, false);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        r.0 = if danger { widgets::danger_button(ui, ok, on) } else { widgets::primary_button(ui, ok, on) }.clicked();
        r.1 = widgets::button(ui, "Cancel").clicked();
    });
    r
}

/// The name of a value, left-aligned in a column of its own.
fn key(ui: &mut Ui, k: &str, c: egui::Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(110.0, 20.0), egui::Sense::hover());
    ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, k, egui::FontId::proportional(13.5), c);
}

fn check_name(n: &str, right: bool) -> Result<(), &'static str> {
    if n.is_empty() {
        return Err("");
    }
    if right {
        if !rpath::valid_remote_name(n) {
            return Err("A name cannot contain / and cannot be \".\" or \"..\".");
        }
    } else if !rpath::safe_name(n) {
        return Err("Windows does not allow this name (no \\ / : * ? \" < > | and no reserved names such as CON).");
    }
    Ok(())
}

pub fn show(v: &mut FilesView, app: &mut App, ctx: &egui::Context) {
    let Some(mut d) = v.dialog.take() else { return };
    let p = pal_ctx(ctx);
    let enter = ctx.input(|i| i.key_pressed(Key::Enter));
    let mut keep = true;
    match &mut d {
        Dialog::Name { what, right, text, error, focus } => {
            let (title, ok) = match what {
                NameFor::Folder => ("New folder", "Create"),
                NameFor::File => ("New file", "Create"),
                NameFor::Rename(_) => ("Rename", "Rename"),
            };
            let mut go = false;
            let esc = widgets::modal(ctx, "files-name", 440.0, |ui| {
                widgets::modal_title(ui, title);
                let r = widgets::text_field(ui, text, "Name", 420.0);
                if std::mem::take(focus) {
                    r.request_focus();
                    // The name without its ending is what one wants to change.
                    let stem = text.rfind('.').filter(|i| *i > 0).map_or(text.chars().count(), |i| text[..i].chars().count());
                    let mut s = egui::TextEdit::load_state(ctx, r.id).unwrap_or_default();
                    s.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(stem))));
                    s.store(ctx, r.id);
                }
                let check = check_name(text.trim_end_matches(' '), *right);
                let e = error.clone().or(check.err().filter(|e| !e.is_empty()).map(String::from));
                ui.label(RichText::new(e.unwrap_or_default()).size(12.5).color(p.danger));
                let (a, b) = buttons(ui, ok, check.is_ok(), false);
                go = (a || enter) && check.is_ok();
                keep = !b;
            });
            keep &= !esc;
            if go {
                keep = false;
                let n = text.trim_end_matches(' ').to_string();
                if app.demo {
                    app.toast(ctx, "Nothing is changed in the demo.", false);
                } else if *right {
                    let to = rpath::join(&v.right.path, &n);
                    let c = match what {
                        NameFor::Folder => super::Cmd::Mkdir(to),
                        NameFor::File => super::Cmd::NewFile(to),
                        NameFor::Rename(old) => super::Cmd::Rename(rpath::join(&v.right.path, old), to),
                    };
                    if let Some(b) = &v.browser {
                        b.send(c);
                    }
                } else {
                    let dir = PathBuf::from(&v.left.path);
                    let what = what.clone();
                    v.local_op(app.notify.clone(), move || {
                        use crate::files::local;
                        match what {
                            NameFor::Folder => local::create_dir(&dir.join(&n))?,
                            NameFor::File => local::create_file(&dir.join(&n))?,
                            NameFor::Rename(old) => local::rename(&dir.join(old), &dir.join(&n))?,
                        }
                        Ok(Some(n))
                    });
                }
                v.list(*right).want_focus = true;
            }
        }
        Dialog::Delete { right, names, folders } => {
            let mut go = false;
            let esc = widgets::modal(ctx, "files-delete", 480.0, |ui| {
                let what = if names.len() == 1 { "this item".to_string() } else { format!("{} items", names.len()) };
                widgets::modal_title(ui, &if *right { format!("Delete {what} from the server?") } else { format!("Move {what} to the Recycle Bin?") });
                for n in names.iter().take(6) {
                    rtl::label(ui, n, 13.5, p.text);
                }
                if names.len() > 6 {
                    widgets::para(ui, &format!("and {} more", names.len() - 6));
                }
                ui.add_space(4.0);
                if *right {
                    let f = match *folders {
                        0 => "",
                        1 => "The folder is deleted with everything in it. ",
                        _ => "The folders are deleted with everything in them. ",
                    };
                    widgets::para(ui, &format!("{f}There is no Recycle Bin on the server: this cannot be undone."));
                }
                let (a, b) = buttons(ui, if *right { "Delete" } else { "Move to Recycle Bin" }, true, *right);
                go = a || enter;
                keep = !b;
            });
            keep &= !esc;
            if go {
                keep = false;
                if app.demo {
                    app.toast(ctx, "Nothing is changed in the demo.", false);
                } else if *right {
                    let paths = names.iter().map(|n| rpath::join(&v.right.path, n)).collect();
                    v.work(app, ctx, "Deleting", Work::Delete(paths));
                } else {
                    let paths: Vec<PathBuf> = names.iter().map(|n| Path::new(&v.left.path).join(n)).collect();
                    v.local_op(app.notify.clone(), move || crate::files::local::recycle(&paths).map(|_| None));
                }
            }
            if !keep {
                v.list(*right).want_focus = true;
            }
        }
        Dialog::Move { right, names, to } => {
            let mut go = false;
            let esc = widgets::modal(ctx, "files-move", 460.0, |ui| {
                widgets::modal_title(ui, &if names.len() == 1 { "Move this item?".to_string() } else { format!("Move {} items?", names.len()) });
                for n in names.iter().take(5) {
                    rtl::label(ui, n, 13.5, p.text);
                }
                widgets::para(ui, "To the folder");
                rtl::label(ui, to, 13.5, p.text);
                let (a, b) = buttons(ui, "Move", true, false);
                go = a || enter;
                keep = !b;
            });
            keep &= !esc;
            if go {
                keep = false;
                if app.demo {
                    app.toast(ctx, "Nothing is changed in the demo.", false);
                } else if *right {
                    let paths = names.iter().map(|n| rpath::join(&v.right.path, n)).collect();
                    v.work(app, ctx, "Moving", Work::Move { paths, folder: to.clone() });
                } else {
                    let (from, to, names) = (PathBuf::from(&v.left.path), PathBuf::from(&*to), names.clone());
                    v.local_op(app.notify.clone(), move || {
                        for n in names {
                            crate::files::local::rename(&from.join(&n), &to.join(&n))?;
                        }
                        Ok(None)
                    });
                }
            }
        }
        Dialog::Perms { paths, name, mode, octal, any_dir, recursive, dirs_x } => {
            let mut go = false;
            let esc = widgets::modal(ctx, "files-perms", 440.0, |ui| {
                widgets::modal_title(ui, "Permissions");
                rtl::label(ui, name, 13.5, p.muted);
                ui.add_space(6.0);
                let before = *mode;
                egui::Grid::new("perms").num_columns(4).spacing([22.0, 6.0]).show(ui, |ui| {
                    ui.label("");
                    for t in ["Read", "Write", "Run / open"] {
                        ui.label(RichText::new(t).size(12.5).color(p.muted));
                    }
                    ui.end_row();
                    for (who, shift) in [("Owner", 6), ("Group", 3), ("Everyone else", 0)] {
                        ui.label(who);
                        for bit in [4, 2, 1] {
                            let mut on = *mode >> shift & bit != 0;
                            if crate::ui::widgets::check(ui, &mut on, "").changed() {
                                *mode ^= bit << shift;
                            }
                        }
                        ui.end_row();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Octal");
                    let r = widgets::text_field(ui, octal, "644", 64.0);
                    if r.changed() {
                        octal.retain(|c| ('0'..='7').contains(&c));
                        octal.truncate(4);
                        if let Ok(m) = u32::from_str_radix(octal, 8) {
                            *mode = m;
                        }
                    } else if before != *mode {
                        *octal = format!("{:03o}", *mode);
                    }
                    ui.label(RichText::new(perms_text(*mode)).monospace().color(p.muted));
                });
                if *any_dir {
                    ui.add_space(4.0);
                    crate::ui::widgets::check(ui, recursive, "Also for everything inside");
                    if *recursive {
                        crate::ui::widgets::check(ui, dirs_x, "Folders can still be opened (adds the \"open\" right for folders wherever \"read\" is set)");
                    }
                }
                let (a, b) = buttons(ui, "Apply", octal.len() >= 3, false);
                go = (a || enter) && octal.len() >= 3;
                keep = !b;
            });
            keep &= !esc;
            if go {
                keep = false;
                let dirs = if *recursive && *dirs_x { *mode | (*mode & 0o444) >> 2 } else { *mode };
                if app.demo {
                    app.toast(ctx, "Nothing is changed in the demo.", false);
                } else {
                    v.work(app, ctx, "Changing permissions", Work::Chmod { paths: paths.clone(), files: *mode, dirs, recursive: *recursive });
                }
            }
        }
        Dialog::Props { entry, path, right, target, size } => {
            let mut count = false;
            let esc = widgets::modal(ctx, "files-props", 480.0, |ui| {
                rtl::label(ui, &entry.name, 18.0, p.text);
                ui.add_space(4.0);
                let row = |ui: &mut Ui, k: &str, t: &str| {
                    ui.horizontal(|ui| {
                        key(ui, k, p.muted);
                        rtl::label(ui, t, 13.5, p.text);
                    });
                };
                let kind = if entry.is_dir() { "Folder" } else if entry.is_link() { "Link" } else if entry.kind == crate::files::FileKind::Other { "Special file" } else { "File" };
                row(ui, "Kind", kind);
                row(ui, "Path", path);
                if let Some(l) = &entry.link {
                    row(ui, "Leads to", l);
                }
                if let Some(t) = target {
                    row(ui, "Target size", &if t.is_dir() { "a folder".to_string() } else { exact(t.size) });
                }
                if !entry.opens() {
                    row(ui, "Size", &exact(entry.size));
                }
                if let Some(t) = entry.mtime {
                    row(ui, "Modified", &crate::files::time::show(t));
                }
                if let Some(m) = entry.perms {
                    row(ui, "Permissions", &format!("{}  ({m:03o})", perms_text(m)));
                }
                if !entry.owner.is_empty() || !entry.group.is_empty() {
                    row(ui, "Owner, group", &format!("{}, {}", entry.owner, entry.group));
                }
                if entry.opens() {
                    match size {
                        None => {
                            ui.horizontal(|ui| {
                                key(ui, "Contents", p.muted);
                                count = widgets::button(ui, "Count…").clicked();
                            });
                        }
                        Some(s) => {
                            let (n, b, busy) = match s {
                                Size::Server(_, Some((n, b))) => (*n, *b, false),
                                Size::Server(t, None) => (t.progress.count.load(Ordering::Relaxed), t.progress.bytes.load(Ordering::Relaxed), true),
                                Size::Local(pr, done, bytes) => (pr.count.load(Ordering::Relaxed), bytes.load(Ordering::Relaxed), !done.load(Ordering::Relaxed)),
                            };
                            row(ui, "Contents", &format!("{n} items, {}{}", exact(b), if busy { " …" } else { "" }));
                            if busy {
                                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                            }
                        }
                    }
                }
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    keep = !widgets::primary_button(ui, "Close", true).clicked();
                    if widgets::button(ui, "Copy path").clicked() {
                        ctx.copy_text(path.clone());
                    }
                });
            });
            keep &= !esc && !enter;
            if count && !app.demo {
                *size = if *right {
                    app.files.engine.task(&v.site(), Work::Scan { root: path.clone(), masks: Default::default() }).ok().map(|t| Size::Server(t, None))
                } else {
                    let (pr, done, bytes) = <(std::sync::Arc<crate::files::ops::Progress>, std::sync::Arc<std::sync::atomic::AtomicBool>, std::sync::Arc<std::sync::atomic::AtomicU64>)>::default();
                    let (a, b, c, root) = (pr.clone(), done.clone(), bytes.clone(), PathBuf::from(&*path));
                    crate::ssh::runtime().spawn_blocking(move || {
                        if let Ok(t) = crate::files::sync::scan_local(&root, &Default::default(), &a) {
                            c.store(t.items.iter().map(|i| i.entry.size).sum(), Ordering::Relaxed);
                        }
                        b.store(true, Ordering::Relaxed);
                    });
                    Some(Size::Local(pr, done, bytes))
                };
            }
            if !keep {
                v.list(*right).want_focus = true;
            }
        }
        Dialog::Failures { title, list } => {
            let esc = widgets::modal(ctx, "files-failures", 620.0, |ui| {
                widgets::modal_title(ui, title);
                widgets::para(ui, "These could not be changed:");
                egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show_rows(ui, 40.0, list.len(), |ui, r| {
                    for (path, why) in &list[r] {
                        ui.scope(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            rtl::label(ui, path, 13.0, p.text);
                            rtl::label(ui, why, 12.0, p.danger);
                        });
                    }
                });
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    keep = !widgets::primary_button(ui, "Close", true).clicked();
                    if widgets::button(ui, "Copy the list").clicked() {
                        ctx.copy_text(list.iter().map(|(a, b)| format!("{a}\t{b}")).collect::<Vec<_>>().join("\r\n"));
                    }
                });
            });
            keep &= !esc;
        }
        Dialog::Find(f) => keep = find(v, app, ctx, f, enter),
        Dialog::Sync(s) => keep = s.show(v, app, ctx),
    }
    if keep && v.dialog.is_none() {
        v.dialog = Some(d);
    }
}

fn exact(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 1024 {
        format!("{out} bytes")
    } else {
        format!("{} ({out} bytes)", human_size(n))
    }
}

fn find(v: &mut FilesView, app: &mut App, ctx: &egui::Context, f: &mut Find, enter: bool) -> bool {
    let p = pal_ctx(ctx);
    let (mut keep, mut start, mut act) = (true, false, None);
    let esc = widgets::modal(ctx, "files-find", 660.0, |ui| {
        widgets::modal_title(ui, "Find on the server");
        ui.horizontal(|ui| {
            let r = widgets::text_field(ui, &mut f.what, "Part of a name, or a pattern such as *.log", 460.0);
            if std::mem::take(&mut f.focus) {
                r.request_focus();
            }
            if f.task.is_some() {
                if widgets::button(ui, "Stop").clicked() {
                    if let Some(t) = &f.task {
                        t.progress.cancel.store(true, Ordering::Relaxed);
                    }
                }
            } else {
                start = widgets::primary_button(ui, &Icon::SEARCH.with("Find"), !f.what.trim().is_empty()).clicked() || (enter && !f.what.trim().is_empty());
            }
        });
        ui.horizontal(|ui| {
            widgets::small(ui, "In");
            rtl::label(ui, &f.root, 12.5, p.muted);
        });
        egui::ScrollArea::vertical().max_height(340.0).min_scrolled_height(340.0).auto_shrink([false, false]).show_rows(ui, 24.0, f.found.len(), |ui, range| {
            for i in range {
                let x = &f.found[i];
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                let on = f.selected == Some(i);
                if on || resp.hovered() {
                    ui.painter().rect_filled(r, 5.0, if on { p.selected } else { p.hover });
                }
                let q = ui.painter_at(r);
                super::list::paint_icon(&q, r.left_center() + vec2(14.0, 0.0), &x.entry, &p, false);
                rtl::text(&q, r.left_center() + vec2(28.0, 0.0), r.width() - 130.0, &x.rel, 13.0, p.text);
                if !x.entry.opens() {
                    q.text(r.right_center() - vec2(10.0, 0.0), egui::Align2::RIGHT_CENTER, human_size(x.entry.size), FontId::proportional(12.0), p.muted);
                }
                if resp.clicked() || resp.secondary_clicked() {
                    f.selected = Some(i);
                }
                if resp.double_clicked() {
                    act = Some((i, Act::Go));
                }
                resp.context_menu(|ui| {
                    for (ic, t, a) in [(Icon::FOLDER, "Show in its folder", Act::Go), (Icon::DOWNLOAD, "Download", Act::Transfer), (Icon::COPY, "Copy path", Act::CopyPath)] {
                        if item(ui, ic, t, "", true) {
                            act = Some((i, a));
                        }
                    }
                });
            }
        });
        ui.label(RichText::new(&f.state).size(12.5).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            keep = !widgets::button(ui, "Close").clicked();
            if let Some(i) = f.selected {
                if widgets::button(ui, "Show in its folder").clicked() {
                    act = Some((i, Act::Go));
                }
                if widgets::button(ui, "Download").clicked() {
                    act = Some((i, Act::Transfer));
                }
            }
        });
    });
    keep &= !esc;
    if start && !app.demo {
        f.found.clear();
        f.selected = None;
        match app.files.engine.task(&v.site(), Work::Find { root: f.root.clone(), what: f.what.clone() }) {
            Ok(t) => f.task = Some(t),
            Err(e) => f.state = e,
        }
    }
    if let Some((i, a)) = act {
        let x = &f.found[i];
        let full = x.rel.split('/').fold(f.root.clone(), |d, n| rpath::join(&d, n));
        match a {
            Act::Go => {
                v.right.select_after = Some(rpath::name_of(&full).to_string());
                v.go(true, &rpath::parent(&full));
                v.right.want_focus = true;
                return false;
            }
            Act::CopyPath => ctx.copy_text(full),
            _ => match rpath::local_child(Path::new(&v.left.path), rpath::name_of(&full)) {
                Some(local) => v.enqueue(app, ctx, vec![NewJob { up: false, local, remote: full, folder: x.entry.opens(), size: x.entry.size, ..Default::default() }]),
                None => app.toast(ctx, FsError::new(Kind::Other, "Windows does not allow this name.").message, true),
            },
        }
    }
    keep
}

/// Used by the queue as well: one side of "which file is this?".
pub fn side(ui: &mut Ui, title: &str, path: &str, e: Option<&Entry>, note: &str) {
    let p = pal(ui);
    egui::Frame::new().fill(p.hover).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(12.0).color(p.muted));
            if !note.is_empty() {
                ui.label(RichText::new(note).size(12.0).color(p.accent));
            }
        });
        rtl::label(ui, path, 13.0, p.text);
        match e {
            Some(e) => {
                let t = e.mtime.map(crate::files::time::show).unwrap_or_else(|| "time unknown".into());
                ui.label(RichText::new(format!("{}   ·   {t}", exact(e.size))).size(13.0).color(p.text));
            }
            None => {
                ui.label(RichText::new("not there any more").size(13.0).color(p.muted));
            }
        }
    });
}
