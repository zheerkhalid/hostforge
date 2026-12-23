//! One side of the Files view: path bar, column headers and the rows. Only the
//! rows that can be seen are drawn, so very large folders scroll smoothly.

use crate::files::types::{perms_text, Entry};
use crate::sftp::human_size;
use crate::ui::rtl;
use crate::ui::theme::{pal, semibold, Icon, Palette};
use crate::ui::widgets;
use eframe::egui::{self, vec2, Align2, Color32, FontId, Key, Rect, RichText, Sense, Ui};
use std::cmp::Ordering;
use std::sync::Arc;

pub const ROW: f32 = 25.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Name,
    Size,
    Modified,
    Perms,
    Owner,
}

impl Col {
    fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Size => "Size",
            Col::Modified => "Modified",
            Col::Perms => "Permissions",
            Col::Owner => "Owner",
        }
    }
}

pub struct List {
    pub local: bool,
    pub path: String,
    pub entries: Arc<Vec<Entry>>,
    /// Indexes into `entries`: what is shown, in order.
    pub order: Vec<u32>,
    pub sort: (Col, bool),
    widths: [(Col, f32); 4],
    pub filter: String,
    pub filter_open: bool,
    focus_filter: bool,
    selected: Vec<bool>,
    /// Entry index of the row the keyboard is on.
    pub cursor: Option<u32>,
    anchor: Option<u32>,
    pub back: Vec<String>,
    pub forward: Vec<String>,
    /// The folder being read, and since when.
    pub loading: Option<(String, f64)>,
    pub error: Option<String>,
    typed: (String, f64),
    pub select_after: Option<String>,
    scroll_to: bool,
    pub path_edit: Option<String>,
    focus_path: bool,
    pub hidden: bool,
    pub want_focus: bool,
    pub loaded: bool,
    /// Where rows were drawn, for drops: (rect of all rows, first row's top).
    pub area: Rect,
    top: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Go,
    Open,
    Back,
    Forward,
    Up,
    Refresh,
    Stop,
    Transfer,
    TransferAs,
    Edit,
    EditText,
    Rename,
    Delete,
    NewFolder,
    NewFile,
    Perms,
    Props,
    CopyPath,
    CopyUrl,
    Copy,
    Paste,
    SwitchPane,
    Find,
    Drag,
    ShowInExplorer,
    TogglePath,
}

#[derive(Default)]
pub struct Out {
    pub acts: Vec<Act>,
    pub go: Option<String>,
    pub focused: bool,
}

impl Out {
    fn go(&mut self, p: String) {
        self.go = Some(p);
    }
}

/// Compares names the way people count: `file 9` before `file 10`.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.char_indices().peekable(), b.char_indices().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some((i, c)), Some((j, d))) => {
                if c.is_ascii_digit() && d.is_ascii_digit() {
                    let run = |s: &str, at: usize| s[at..].bytes().take_while(u8::is_ascii_digit).count();
                    let (n, m) = (run(a, i), run(b, j));
                    let (p, q) = (a[i..i + n].trim_start_matches('0'), b[j..j + m].trim_start_matches('0'));
                    let o = p.len().cmp(&q.len()).then_with(|| p.cmp(q)).then_with(|| n.cmp(&m));
                    if o != Ordering::Equal {
                        return o;
                    }
                    for _ in 0..n {
                        x.next();
                        y.next();
                    }
                } else {
                    if c != d {
                        return c.cmp(&d);
                    }
                    x.next();
                    y.next();
                }
            }
        }
    }
}

/// A filled folder, or a sheet of paper: told apart at a glance.
pub fn paint_icon(painter: &egui::Painter, c: egui::Pos2, e: &Entry, p: &Palette, dim: bool) {
    let color = if e.opens() { p.accent } else { p.muted };
    let color = if dim { color.gamma_multiply(0.65) } else { color };
    if e.opens() {
        painter.rect_filled(Rect::from_min_max(c + vec2(-7.5, -5.5), c + vec2(-0.5, 0.0)), 1.5, color.gamma_multiply(0.75));
        painter.rect_filled(Rect::from_min_max(c + vec2(-7.5, -3.5), c + vec2(7.5, 5.5)), 2.0, color);
    } else {
        painter.text(c, Align2::CENTER_CENTER, if e.is_link() { Icon::LINK } else { Icon::DOCUMENT }.glyph(), FontId::proportional(14.0), color);
    }
}

impl List {
    pub fn new(local: bool) -> List {
        List {
            local,
            path: String::new(),
            entries: Default::default(),
            order: vec![],
            sort: (Col::Name, true),
            widths: [(Col::Size, 84.0), (Col::Modified, 128.0), (Col::Perms, 96.0), (Col::Owner, 90.0)],
            filter: String::new(),
            filter_open: false,
            focus_filter: false,
            selected: vec![],
            cursor: None,
            anchor: None,
            back: vec![],
            forward: vec![],
            loading: None,
            error: None,
            typed: Default::default(),
            select_after: None,
            scroll_to: false,
            path_edit: None,
            focus_path: false,
            hidden: false,
            want_focus: false,
            loaded: false,
            area: Rect::NOTHING,
            top: 0.0,
        }
    }

    // ---- Contents ----------------------------------------------------------

    /// Shows a folder that was read. Going somewhere else is remembered for "back".
    pub fn set(&mut self, path: String, entries: Vec<Entry>, now: f64) {
        let same = self.path == path;
        let keep: std::collections::HashSet<String> = if same { self.picked().into_iter().map(|e| e.name.clone()).collect() } else { Default::default() };
        let cursor = if same { self.cursor.and_then(|c| self.entries.get(c as usize)).map(|e| e.name.clone()) } else { None };
        let came_from = std::mem::replace(&mut self.path, path);
        self.entries = Arc::new(entries);
        self.loading = None;
        self.error = None;
        self.loaded = true;
        if !same {
            self.filter.clear();
            self.filter_open = false;
            self.anchor = None;
        }
        self.selected = self.entries.iter().map(|e| keep.contains(&e.name)).collect();
        // After "up", the folder we came from is selected.
        let from = (!same && !came_from.is_empty()).then(|| if self.local { std::path::Path::new(&came_from).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { crate::files::path::name_of(&came_from).to_string() });
        let from = from.filter(|_| self.parent_of(&came_from).as_deref() == Some(&self.path));
        // What was just made or renamed is selected, once the server lists it.
        let made = self.select_after.take_if(|n| !same || self.entries.iter().any(|e| e.name == *n));
        let chosen = made.is_some() || !same;
        if made.is_some() {
            self.selected.iter_mut().for_each(|s| *s = false);
        }
        let want = made.or(cursor).or(from);
        self.cursor = want.and_then(|n| self.entries.iter().position(|e| e.name == n)).map(|i| i as u32);
        if let (Some(c), false) = (self.cursor, !chosen) {
            self.selected[c as usize] = true;
        }
        self.scroll_to = self.cursor.is_some();
        self.arrange();
        let _ = now;
    }

    pub fn parent_of(&self, p: &str) -> Option<String> {
        if self.local {
            std::path::Path::new(p).parent().map(|x| x.to_string_lossy().into_owned())
        } else {
            (p != "/" && !p.is_empty()).then(|| crate::files::path::parent(p))
        }
    }

    /// Sorts and filters again.
    pub fn arrange(&mut self) {
        let f = self.filter.trim().to_lowercase();
        let wild = f.contains(['*', '?']);
        let low: Vec<String> = self.entries.iter().map(|e| e.name.to_lowercase()).collect();
        let e = &self.entries;
        let mut o: Vec<u32> = (0..e.len() as u32)
            .filter(|&i| {
                let i = i as usize;
                (self.hidden || !e[i].hidden) && (f.is_empty() || if wild { crate::files::path::glob(&f, &low[i]) } else { low[i].contains(&f) })
            })
            .collect();
        let (col, up) = self.sort;
        o.sort_by(|&a, &b| {
            let (a, b) = (a as usize, b as usize);
            let (x, y) = (&e[a], &e[b]);
            let name = || natural(&low[a], &low[b]).then_with(|| x.name.cmp(&y.name));
            let by = match col {
                Col::Name => Ordering::Equal,
                Col::Size => x.size.cmp(&y.size),
                Col::Modified => x.mtime.cmp(&y.mtime),
                Col::Perms => x.perms.cmp(&y.perms),
                Col::Owner => x.owner.cmp(&y.owner),
            };
            let by = if up { by } else { by.reverse() };
            // Folders always come first.
            y.opens().cmp(&x.opens()).then(by).then_with(|| if col == Col::Name && !up { name().reverse() } else { name() })
        });
        self.order = o;
        // What cannot be seen is not selected: "delete" must not surprise.
        let mut shown = vec![false; e.len()];
        for i in &self.order {
            shown[*i as usize] = true;
        }
        for (s, v) in self.selected.iter_mut().zip(&shown) {
            *s &= v;
        }
        if self.cursor.is_some_and(|c| !shown[c as usize]) {
            self.cursor = None;
        }
    }

    /// The selected entries, in the order shown.
    pub fn picked(&self) -> Vec<&Entry> {
        self.order.iter().filter(|i| self.selected.get(**i as usize) == Some(&true)).map(|i| &self.entries[*i as usize]).collect()
    }

    pub fn full(&self, name: &str) -> String {
        if self.local {
            std::path::Path::new(&self.path).join(name).to_string_lossy().into_owned()
        } else {
            crate::files::path::join(&self.path, name)
        }
    }

    pub fn select_names(&mut self, names: &[&str]) {
        for (s, e) in self.selected.iter_mut().zip(self.entries.iter()) {
            *s = names.contains(&e.name.as_str());
        }
        self.cursor = self.entries.iter().position(|e| names.contains(&e.name.as_str())).map(|i| i as u32);
        self.anchor = self.cursor;
    }

    fn only(&mut self, i: u32) {
        self.selected.iter_mut().for_each(|s| *s = false);
        self.selected[i as usize] = true;
        self.cursor = Some(i);
        self.anchor = Some(i);
    }

    fn range_to(&mut self, i: u32, add: bool) {
        let at = |x: u32| self.order.iter().position(|o| *o == x);
        let (Some(a), Some(b)) = (at(self.anchor.or(self.cursor).unwrap_or(i)), at(i)) else { return };
        if !add {
            self.selected.iter_mut().for_each(|s| *s = false);
        }
        for o in &self.order[a.min(b)..=a.max(b)] {
            self.selected[*o as usize] = true;
        }
        self.anchor = Some(self.order[a]);
        self.cursor = Some(i);
    }

    fn click(&mut self, i: u32, m: egui::Modifiers) {
        if m.shift {
            self.range_to(i, m.ctrl);
        } else if m.ctrl {
            self.selected[i as usize] ^= true;
            self.cursor = Some(i);
            self.anchor = Some(i);
        } else {
            self.only(i);
        }
    }

    /// The entry index under a point, if there is a row.
    pub fn row_at(&self, p: egui::Pos2) -> Option<u32> {
        if !self.area.contains(p) {
            return None;
        }
        let n = ((p.y - self.top) / ROW).floor();
        (n >= 0.0).then(|| self.order.get(n as usize).copied()).flatten()
    }

    // ---- Keyboard ------------------------------------------------------------

    fn keys(&mut self, ui: &Ui, out: &mut Out) {
        // Before the first drawing the area has no size.
        let page = (self.area.height() / ROW - 1.0).clamp(1.0, 1000.0) as i64;
        let now = ui.input(|i| i.time);
        let events = ui.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::Key { key: Key::V, pressed: false, modifiers, .. } if modifiers.ctrl && !modifiers.alt => out.acts.push(Act::Paste),
                egui::Event::Copy => out.acts.push(Act::Copy),
                egui::Event::Key { key, pressed: true, modifiers: m, .. } => {
                    let mv = |s: &mut List, by: i64| {
                        if s.order.is_empty() {
                            return;
                        }
                        let last = s.order.len() as i64 - 1;
                        let at = s.cursor.and_then(|c| s.order.iter().position(|o| *o == c)).map(|x| x as i64);
                        let to = match at {
                            Some(a) => a.saturating_add(by).clamp(0, last),
                            None if by > 1 => last,
                            None => 0,
                        };
                        let i = s.order[to as usize];
                        if m.shift {
                            s.range_to(i, false);
                        } else if m.ctrl {
                            s.cursor = Some(i);
                        } else {
                            s.only(i);
                        }
                        s.scroll_to = true;
                    };
                    match key {
                        Key::ArrowUp if m.alt => out.acts.push(Act::Up),
                        Key::ArrowLeft if m.alt => out.acts.push(Act::Back),
                        Key::ArrowRight if m.alt => out.acts.push(Act::Forward),
                        Key::ArrowUp => mv(self, -1),
                        Key::ArrowDown => mv(self, 1),
                        Key::PageUp => mv(self, -page),
                        Key::PageDown => mv(self, page),
                        Key::Home => mv(self, i64::MIN / 2),
                        Key::End => mv(self, i64::MAX / 2),
                        Key::Enter if m.alt => out.acts.push(Act::Props),
                        Key::Enter if m.ctrl => out.acts.push(Act::Transfer),
                        Key::Enter => out.acts.push(Act::Open),
                        Key::Backspace => out.acts.push(Act::Up),
                        Key::Tab if !m.ctrl => out.acts.push(Act::SwitchPane),
                        Key::Delete => out.acts.push(Act::Delete),
                        Key::F2 => out.acts.push(Act::Rename),
                        Key::F3 => out.acts.push(Act::Find),
                        Key::F4 => out.acts.push(Act::Edit),
                        Key::F5 => out.acts.push(Act::Refresh),
                        Key::F6 => out.acts.push(Act::Transfer),
                        Key::F7 => out.acts.push(Act::NewFolder),
                        Key::Escape if self.loading.is_some() => out.acts.push(Act::Stop),
                        Key::Escape if self.filter_open => {
                            self.filter.clear();
                            self.filter_open = false;
                            self.arrange();
                        }
                        Key::A if m.ctrl && !m.shift => {
                            for o in &self.order {
                                self.selected[*o as usize] = true;
                            }
                        }
                        Key::F if m.ctrl && !m.shift => {
                            self.filter_open = true;
                            self.focus_filter = true;
                        }
                        Key::L if m.ctrl && !m.shift => out.acts.push(Act::TogglePath),
                        Key::H if m.ctrl && !m.shift => {
                            self.hidden = !self.hidden;
                            self.arrange();
                        }
                        Key::Space if m.ctrl => {
                            if let Some(c) = self.cursor {
                                self.selected[c as usize] ^= true;
                            }
                        }
                        _ => {}
                    }
                }
                egui::Event::Text(t) if !ui.input(|i| i.modifiers.ctrl || i.modifiers.alt) => self.jump(&t, now),
                _ => {}
            }
        }
    }

    /// Typing goes to the next name that starts like that.
    fn jump(&mut self, t: &str, now: f64) {
        if now - self.typed.1 > 1.0 {
            self.typed.0.clear();
        }
        self.typed.0.push_str(&t.to_lowercase());
        self.typed.1 = now;
        let n = self.order.len();
        if n == 0 || self.typed.0.trim().is_empty() {
            return;
        }
        let q = self.typed.0.clone();
        // The same letter again and again goes through all names with it.
        let first = q.chars().next().unwrap_or(' ');
        let (q, step) = if q.chars().count() > 1 && q.chars().all(|c| c == first) { (first.to_string(), 1) } else { (q.clone(), (q.chars().count() == 1) as usize) };
        let at = self.cursor.and_then(|c| self.order.iter().position(|o| *o == c)).map_or(0, |p| p + step);
        if let Some(i) = (0..n).map(|k| self.order[(at + k) % n]).find(|i| self.entries[*i as usize].name.to_lowercase().starts_with(&q)) {
            self.only(i);
            self.scroll_to = true;
        }
    }

    // ---- Drawing -----------------------------------------------------------------

    /// Path segments: (label, full path).
    fn crumbs(&self) -> Vec<(String, String)> {
        if self.local {
            let p = std::path::Path::new(&self.path);
            let mut v: Vec<(String, String)> = p.ancestors().map(|a| (a.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| a.to_string_lossy().trim_end_matches('\\').to_string()), a.to_string_lossy().into_owned())).filter(|x| !x.0.is_empty()).collect();
            v.reverse();
            v
        } else {
            let mut v = vec![("/".to_string(), "/".to_string())];
            let mut at = "/".to_string();
            for part in self.path.split('/').filter(|x| !x.is_empty()) {
                at = crate::files::path::join(&at, part);
                v.push((part.to_string(), at.clone()));
            }
            v
        }
    }

    pub fn path_bar(&mut self, ui: &mut Ui, out: &mut Out, places: impl FnOnce(&mut Ui, &mut Out)) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            places(ui, out);
            for (ic, tip, act, on) in [(Icon::BACK, "Back (Alt+Left)", Act::Back, !self.back.is_empty()), (Icon::FORWARD, "Forward (Alt+Right)", Act::Forward, !self.forward.is_empty()), (Icon::UP, "Up one folder (Backspace)", Act::Up, self.parent_of(&self.path).is_some())] {
                if ui.add_enabled_ui(on, |ui| widgets::icon_button(ui, ic, tip)).inner.clicked() {
                    out.acts.push(act);
                }
            }
            let right = 30.0;
            let w = (ui.available_width() - right).max(60.0);
            if let Some(mut t) = self.path_edit.take() {
                let r = ui.add(egui::TextEdit::singleline(&mut t).desired_width(w - 16.0).margin(vec2(8.0, 5.0)));
                if std::mem::take(&mut self.focus_path) {
                    r.request_focus();
                    if let Some(mut s) = egui::TextEdit::load_state(ui.ctx(), r.id) {
                        s.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(t.chars().count()))));
                        s.store(ui.ctx(), r.id);
                    }
                }
                let esc = ui.input(|i| i.key_pressed(Key::Escape));
                if r.lost_focus() {
                    self.want_focus = true;
                    if ui.input(|i| i.key_pressed(Key::Enter)) && !t.trim().is_empty() {
                        out.go(t.trim().trim_matches('"').to_string());
                    }
                } else if !esc {
                    self.path_edit = Some(t);
                }
            } else {
                self.breadcrumb(ui, &p, w, out);
            }
            if self.loading.is_some() {
                if widgets::icon_button(ui, Icon::CLOSE, "Stop (Esc)").clicked() {
                    out.acts.push(Act::Stop);
                }
            } else if widgets::icon_button(ui, Icon::REFRESH, "Refresh (F5)").clicked() {
                out.acts.push(Act::Refresh);
            }
        });
        if self.filter_open {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let r = widgets::text_field(ui, &mut self.filter, "Show only names with… (* and ? work)", (ui.available_width() - 48.0).max(80.0));
                if std::mem::take(&mut self.focus_filter) {
                    r.request_focus();
                }
                if r.changed() {
                    self.arrange();
                }
                let (esc, enter) = ui.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));
                let off = widgets::icon_button(ui, Icon::CLOSE, "Show everything (Esc)").clicked() || (r.lost_focus() && esc);
                if off {
                    self.filter.clear();
                    self.filter_open = false;
                    self.arrange();
                }
                if off || (r.lost_focus() && enter) {
                    self.want_focus = true;
                }
            });
        }
    }

    pub fn edit_path(&mut self) {
        self.path_edit = Some(self.path.clone());
        self.focus_path = true;
    }

    fn breadcrumb(&mut self, ui: &mut Ui, p: &Palette, w: f32, out: &mut Out) {
        let (rect, back) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
        ui.painter().rect(rect, 7.0, ui.visuals().extreme_bg_color, egui::Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
        let painter = ui.painter_at(rect.shrink(2.0));
        let crumbs = self.crumbs();
        let width = |s: &str| if rtl::needed(s) { s.chars().count() as f32 * 8.0 + 14.0 } else { painter.layout_no_wrap(s.to_string(), FontId::proportional(13.0), p.text).size().x + 14.0 };
        let ws: Vec<f32> = crumbs.iter().map(|c| width(&c.0).min(180.0)).collect();
        // The end of the path matters most.
        let mut from = crumbs.len();
        let mut sum = 26.0;
        while from > 0 && sum + ws[from - 1] + 12.0 < rect.width() {
            sum += ws[from - 1] + 12.0;
            from -= 1;
        }
        from = from.min(crumbs.len().saturating_sub(1));
        let mut x = rect.left() + 5.0;
        if from > 0 {
            painter.text(egui::pos2(x + 4.0, rect.center().y), Align2::LEFT_CENTER, "…", FontId::proportional(13.0), p.faint);
            x += 16.0;
        }
        let mut hit = false;
        for i in from..crumbs.len() {
            let r = Rect::from_min_size(egui::pos2(x, rect.top() + 3.0), vec2(ws[i], 24.0));
            let resp = ui.interact(r, back.id.with(i), Sense::click());
            if resp.hovered() {
                painter.rect_filled(r, 5.0, p.hover);
            }
            let last = i + 1 == crumbs.len();
            rtl::text(&painter, egui::pos2(x + 7.0, r.center().y), ws[i] - 10.0, &crumbs[i].0, 13.0, if last { p.text } else { p.muted });
            if resp.clicked() {
                hit = true;
                out.go(crumbs[i].1.clone());
            }
            x += ws[i];
            if !last {
                painter.text(egui::pos2(x + 6.0, r.center().y), Align2::CENTER_CENTER, Icon::CHEVRON_RIGHT.glyph(), FontId::proportional(8.0), p.faint);
                x += 12.0;
            }
        }
        if back.on_hover_text("Click to type a path (Ctrl+L)").clicked() && !hit {
            self.edit_path();
        }
    }

    /// The columns that fit, with their widths; the name takes the rest.
    fn columns(&self, w: f32) -> Vec<(Col, f32)> {
        let mut c: Vec<(Col, f32)> = self.widths.iter().filter(|c| !(self.local && matches!(c.0, Col::Perms | Col::Owner))).copied().collect();
        while !c.is_empty() && w - c.iter().map(|x| x.1).sum::<f32>() < 150.0 {
            c.pop();
        }
        c.insert(0, (Col::Name, w - c.iter().map(|x| x.1).sum::<f32>()));
        c
    }

    fn header(&mut self, ui: &mut Ui, p: &Palette) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let cols = self.columns(rect.width());
        let painter = ui.painter_at(rect);
        let mut x = rect.left();
        for (i, (c, w)) in cols.iter().enumerate() {
            let r = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(*w, rect.height()));
            let resp = ui.interact(r, ui.id().with(("col", i, self.local)), Sense::click());
            if resp.hovered() {
                painter.rect_filled(r.shrink(1.0), 5.0, p.hover);
            }
            let on = self.sort.0 == *c;
            let color = if on { p.text } else { p.muted };
            let (a, at) = if *c == Col::Size { (Align2::RIGHT_CENTER, r.right_center() - vec2(12.0, 0.0)) } else { (Align2::LEFT_CENTER, r.left_center() + vec2(8.0, 0.0)) };
            let t = painter.with_clip_rect(r).text(at, a, c.title(), semibold(12.0), color);
            if on {
                let g = if self.sort.1 { Icon::CHEVRON_UP } else { Icon::CHEVRON_DOWN };
                let ax = if *c == Col::Size { t.left() - 10.0 } else { t.right() + 10.0 };
                painter.text(egui::pos2(ax, r.center().y), Align2::CENTER_CENTER, g.glyph(), FontId::proportional(8.0), p.accent);
            }
            if resp.clicked() {
                // Newest and largest first is what one looks for.
                self.sort = if on { (*c, !self.sort.1) } else { (*c, !matches!(c, Col::Size | Col::Modified)) };
                self.arrange();
            }
            if i > 0 {
                let h = Rect::from_center_size(egui::pos2(x, rect.center().y), vec2(8.0, rect.height()));
                let d = ui.interact(h, ui.id().with(("grip", i, self.local)), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                painter.vline(x, rect.y_range().shrink(6.0), egui::Stroke::new(1.0_f32, if d.hovered() || d.dragged() { p.accent } else { p.border }));
                if d.dragged() {
                    if let Some(k) = self.widths.iter_mut().find(|k| k.0 == *c) {
                        k.1 = (k.1 - d.drag_delta().x).clamp(56.0, 320.0);
                    }
                }
            }
            x += w;
        }
        painter.hline(rect.x_range(), rect.bottom(), egui::Stroke::new(1.0_f32, p.border));
    }

    /// Headers and rows. `drop`: where something is that could be dropped here.
    pub fn rows(&mut self, ui: &mut Ui, id: egui::Id, active: bool, drop: Option<egui::Pos2>, blocked: bool, out: &mut Out, menu: impl Fn(&mut Ui, &List, &mut Out)) {
        let p = pal(ui);
        self.header(ui, &p);
        let full = ui.available_rect_before_wrap();
        // The pane itself takes the keyboard.
        let bg = ui.interact(full, id, Sense::click());
        if !blocked && std::mem::take(&mut self.want_focus) {
            bg.request_focus();
        }
        if bg.clicked() {
            bg.request_focus();
            if !ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) {
                self.selected.iter_mut().for_each(|s| *s = false);
            }
        }
        if bg.secondary_clicked() {
            bg.request_focus();
        }
        out.focused = bg.has_focus();
        if blocked {
            // A dialog is open: its Enter and Delete are not for the files.
            out.focused = false;
        } else if bg.has_focus() {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
            self.keys(ui, out);
        }
        bg.context_menu(|ui| menu(ui, self, out));

        self.area = full;
        let mut area = egui::ScrollArea::vertical().id_salt(("rows", self.local)).auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to) {
            if let Some(n) = self.cursor.and_then(|c| self.order.iter().position(|o| *o == c)) {
                let sid = ui.make_persistent_id(("rows", self.local));
                let at = egui::scroll_area::State::load(ui.ctx(), sid).map_or(0.0, |s| s.offset.y);
                let y = n as f32 * ROW;
                if y < at {
                    area = area.vertical_scroll_offset(y);
                } else if y + ROW > at + full.height() {
                    area = area.vertical_scroll_offset(y + ROW - full.height());
                }
            }
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let cols = self.columns(full.width());
        area.show_rows(ui, ROW, self.order.len(), |ui, range| {
            for n in range {
                let i = self.order[n];
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click_and_drag());
                self.top = rect.top() - n as f32 * ROW;
                let (sel, cur) = (self.selected[i as usize], self.cursor == Some(i));
                let e = &self.entries[i as usize];
                let target = drop.is_some_and(|h| rect.contains(h) && full.contains(h)) && e.opens();
                let painter = ui.painter_at(rect);
                let r = rect.shrink2(vec2(2.0, 0.5));
                if target {
                    painter.rect(r, 5.0, p.selected, egui::Stroke::new(1.5_f32, p.accent), egui::StrokeKind::Inside);
                } else if sel {
                    painter.rect_filled(r, 5.0, if active { p.selected } else { p.selected.gamma_multiply(0.6) });
                } else if resp.hovered() {
                    painter.rect_filled(r, 5.0, p.hover.gamma_multiply(0.6));
                }
                if cur && out.focused {
                    painter.rect_stroke(r, 5.0, egui::Stroke::new(1.0_f32, p.accent.gamma_multiply(0.7)), egui::StrokeKind::Inside);
                }
                draw_row(&painter, rect, &cols, e, &p);
                if resp.clicked() || (resp.secondary_clicked() && !sel) || (resp.drag_started() && !sel) {
                    let m = if resp.clicked() { ui.input(|i| i.modifiers) } else { Default::default() };
                    self.click(i, m);
                    ui.memory_mut(|m| m.request_focus(id));
                }
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    out.acts.push(Act::Drag);
                }
                if resp.double_clicked() {
                    self.only(i);
                    out.acts.push(Act::Open);
                }
                resp.context_menu(|ui| menu(ui, self, out));
            }
        });
        // Messages in place of rows.
        if self.order.is_empty() {
            let text = match (&self.error, self.loaded, &self.loading) {
                (Some(e), ..) => e.clone(),
                (_, _, Some(_)) | (_, false, _) => String::new(),
                _ if !self.filter.is_empty() => "No name matches the filter.".into(),
                _ if self.entries.is_empty() => "This folder is empty.".into(),
                _ => "Only hidden files here. Ctrl+H shows them.".into(),
            };
            let g = ui.painter().layout(text, FontId::proportional(14.0), if self.error.is_some() { p.danger } else { p.faint }, (full.width() - 40.0).max(60.0));
            ui.painter().galley(egui::pos2(full.center().x - g.size().x / 2.0, full.top() + 40.0), g, p.faint);
        }
        if let Some((_, since)) = &self.loading {
            let now = ui.input(|i| i.time);
            // Quick answers need no spinner.
            if now - since > 0.25 {
                egui::Spinner::new().size(22.0).color(p.accent).paint_at(ui, Rect::from_center_size(egui::pos2(full.center().x, full.top() + 90.0), vec2(22.0, 22.0)));
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }

    /// `3 of 120 selected, 1.2 MB`.
    pub fn count_text(&self) -> String {
        let sel = self.picked();
        if sel.is_empty() {
            let hidden = self.entries.len() - self.order.len();
            let extra = if hidden > 0 { format!(", {hidden} not shown") } else { String::new() };
            return format!("{} items{extra}", self.order.len());
        }
        let size: u64 = sel.iter().map(|e| e.size).sum();
        let dirs = sel.iter().any(|e| e.opens());
        format!("{} selected{}", sel.len(), if dirs && size == 0 { String::new() } else { format!(", {}", human_size(size)) })
    }
}

fn draw_row(painter: &egui::Painter, rect: Rect, cols: &[(Col, f32)], e: &Entry, p: &Palette) {
    let mut x = rect.left();
    let y = rect.center().y;
    let dim = e.hidden;
    let fade = |c: Color32| if dim { c.gamma_multiply(0.65) } else { c };
    for (c, w) in cols {
        let small = |s: &str, color| rtl::text(painter, egui::pos2(x + 8.0, y), w - 12.0, s, 12.5, color);
        match c {
            Col::Name => {
                paint_icon(painter, egui::pos2(x + 17.0, y), e, p, dim);
                if e.is_link() && e.to_dir {
                    painter.text(egui::pos2(x + 24.0, y + 5.0), Align2::CENTER_CENTER, Icon::LINK.glyph(), FontId::proportional(8.0), p.text);
                }
                rtl::text(painter, egui::pos2(x + 32.0, y), w - 38.0, &e.name, 13.5, fade(p.text));
            }
            Col::Size => {
                if !e.opens() {
                    painter.text(egui::pos2(x + w - 12.0, y), Align2::RIGHT_CENTER, human_size(e.size), FontId::proportional(12.5), fade(p.muted));
                }
            }
            Col::Modified => {
                if let Some(t) = e.mtime {
                    let s = crate::files::time::show(t);
                    small(if e.mtime_step >= 86_400 { s.split(' ').next().unwrap_or(&s) } else { &s }, fade(p.muted));
                }
            }
            Col::Perms => {
                if let Some(m) = e.perms {
                    painter.text(egui::pos2(x + 8.0, y), Align2::LEFT_CENTER, perms_text(m), FontId::monospace(11.5), fade(p.muted));
                }
            }
            Col::Owner => {
                small(&e.owner, fade(p.muted));
            }
        }
        x += w;
    }
}

/// A menu line with its key on the right. Returns true when chosen.
pub fn item(ui: &mut Ui, icon: Icon, text: &str, key: &str, on: bool) -> bool {
    let p = pal(ui);
    let r = ui.add_enabled(on, egui::Button::new(RichText::new(icon.with(text)).size(13.5)).shortcut_text(RichText::new(key).size(12.0).color(p.faint)));
    if r.clicked() {
        ui.close();
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, dir: bool, size: u64) -> Entry {
        Entry { name: name.into(), kind: if dir { crate::files::types::FileKind::Dir } else { crate::files::types::FileKind::File }, size, hidden: name.starts_with('.'), ..Default::default() }
    }
    fn names(l: &List) -> Vec<&str> {
        l.order.iter().map(|i| l.entries[*i as usize].name.as_str()).collect()
    }

    #[test]
    fn sorting_filtering_selecting() {
        let mut l = List::new(false);
        l.set("/a".into(), vec![e("file 10", false, 5), e("File 9", false, 50), e("zdir", true, 0), e(".git", true, 0), e("b", false, 1)], 0.0);
        assert_eq!(names(&l), ["zdir", "b", "File 9", "file 10"]);
        l.sort = (Col::Size, false);
        l.arrange();
        assert_eq!(names(&l), ["zdir", "File 9", "file 10", "b"]);
        l.sort = (Col::Name, true);
        l.arrange();
        let at = |l: &List, n: &str| l.entries.iter().position(|e| e.name == n).unwrap() as u32;
        l.click(at(&l, "b"), Default::default());
        l.click(at(&l, "file 10"), egui::Modifiers::SHIFT);
        assert_eq!(l.picked().len(), 3);
        l.click(at(&l, "File 9"), egui::Modifiers::CTRL);
        assert_eq!(l.picked().iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["b", "file 10"]);
        // A filter takes hidden rows out of the selection.
        l.filter = "file".into();
        l.arrange();
        assert_eq!(l.picked().len(), 1);
        l.filter = "*9".into();
        l.arrange();
        assert_eq!((names(&l), l.picked().len()), (vec!["File 9"], 0));
        // The same folder again keeps what is selected, by name.
        l.filter.clear();
        l.arrange();
        l.select_names(&["b"]);
        l.set("/a".into(), vec![e("aa", false, 1), e("b", false, 2)], 0.0);
        assert_eq!(l.picked()[0].name, "b");
        // Going up selects where we came from.
        l.set("/".into(), vec![e("x", true, 0), e("a", true, 0)], 0.0);
        assert_eq!(l.picked()[0].name, "a");
        l.jump("x", 1.0);
        assert_eq!(l.picked()[0].name, "x");
    }

    #[test]
    fn natural_order_and_speed() {
        assert_eq!(natural("a2", "a10"), Ordering::Less);
        assert_eq!(natural("a010", "a10"), Ordering::Greater);
        assert_eq!(natural("a", "ab"), Ordering::Less);
        assert_eq!(natural("ڕ1", "ڕ2"), Ordering::Less);
        let mut l = List::new(false);
        l.set("/".into(), (0..50_000).map(|i| e(&format!("file {}", (i * 7919) % 50_000), false, i)).collect(), 0.0);
        let t = std::time::Instant::now();
        l.arrange();
        eprintln!("sorted 50,000 in {:?}", t.elapsed());
        assert!(t.elapsed().as_millis() < 2000);
    }

    #[test]
    fn crumbs_of_both_sides() {
        let mut l = List::new(true);
        l.path = r"C:\Users\me".into();
        assert_eq!(l.crumbs(), [("C:".to_string(), r"C:\".to_string()), ("Users".into(), r"C:\Users".into()), ("me".into(), r"C:\Users\me".into())]);
        assert_eq!(l.parent_of(r"C:\"), None);
        let mut l = List::new(false);
        l.path = "/srv/www".into();
        assert_eq!(l.crumbs()[2], ("www".to_string(), "/srv/www".to_string()));
    }
}
