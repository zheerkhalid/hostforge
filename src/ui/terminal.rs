//! The terminal widget: draws a `vt100` screen cell by cell, turns keys and
//! mouse events into the bytes a real xterm would send, and handles selection,
//! copy, paste and scrollback.

use super::theme::{xterm256, Scheme};
use crate::history::LineTracker;
use crate::term::{Match, Term};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Event, FontId, Key, Modifiers, PointerButton, Pos2, Rect, Sense, Stroke, Ui};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cell {
    pub row: u16,
    pub col: u16,
}

#[derive(Default)]
pub struct TermView {
    sel: Option<(Cell, Cell)>,
    dragging: bool,
    mouse_down: Option<u8>,
    last_motion: Option<Cell>,
    wheel: f32,
    pub tracker: LineTracker,
    scroll_seen: usize,
}

pub struct TermCfg<'a> {
    pub font: FontId,
    pub scheme: &'a Scheme,
    pub copy_on_select: bool,
    pub right_click_paste: bool,
    pub cursor_blink: bool,
    /// Record commands for the history panel.
    pub record: bool,
    /// Accept keyboard input (false while disconnected: keys are dropped).
    pub live: bool,
    /// Search results to mark, by line (see `Term::find`).
    pub found: &'a [Match],
    pub found_current: Option<Match>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    Reconnect,
    SplitRight,
    Find,
    Duplicate,
    ClearScrollback,
    Close,
}

#[derive(Default)]
pub struct TermOutput {
    pub send: Vec<u8>,
    pub resized: Option<(u16, u16)>,
    pub recorded: Vec<String>,
    pub focused: bool,
    pub clicked: bool,
    pub menu: Option<MenuAction>,
    /// A multi-line paste waiting for confirmation.
    pub confirm_paste: Option<String>,
    pub copied: bool,
}

/// Modifier parameter for xterm's `CSI 1;m X` keys.
fn modparam(m: &Modifiers) -> u8 {
    1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8
}

/// The bytes an xterm sends for a key (text keys come through `Event::Text`).
pub fn key_bytes(key: Key, m: &Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    let mp = modparam(m);
    let csi_letter = |c: char| -> Vec<u8> {
        if mp > 1 {
            format!("\x1b[1;{mp}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if mp > 1 {
            format!("\x1b[{n};{mp}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let ss3 = |c: char| -> Vec<u8> {
        if mp > 1 {
            format!("\x1b[1;{mp}{c}").into_bytes()
        } else {
            format!("\x1bO{c}").into_bytes()
        }
    };
    let alt = |b: &[u8]| -> Vec<u8> {
        if m.alt {
            let mut v = vec![0x1b];
            v.extend_from_slice(b);
            v
        } else {
            b.to_vec()
        }
    };
    Some(match key {
        Key::ArrowUp => csi_letter('A'),
        Key::ArrowDown => csi_letter('B'),
        Key::ArrowRight => csi_letter('C'),
        Key::ArrowLeft => csi_letter('D'),
        Key::Home => csi_letter('H'),
        Key::End => csi_letter('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => ss3('P'),
        Key::F2 => ss3('Q'),
        Key::F3 => ss3('R'),
        Key::F4 => ss3('S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        Key::Enter => alt(b"\r"),
        Key::Backspace if m.ctrl => alt(b"\x08"),
        Key::Backspace => alt(b"\x7f"),
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => b"\x1b".to_vec(),
        Key::Space if m.ctrl => vec![0],
        Key::OpenBracket if m.ctrl && !m.alt => vec![0x1b],
        Key::Backslash if m.ctrl && !m.alt => vec![0x1c],
        Key::CloseBracket if m.ctrl && !m.alt => vec![0x1d],
        Key::Slash | Key::Minus if m.ctrl && !m.alt => vec![0x1f],
        k if m.ctrl && !m.alt => {
            let name = k.name();
            let c = name.chars().next()?;
            if name.len() == 1 && c.is_ascii_alphabetic() {
                vec![(c.to_ascii_uppercase() as u8) - b'A' + 1]
            } else {
                return None;
            }
        }
        k if m.alt && !m.ctrl => {
            let name = k.name();
            let c = name.chars().next()?;
            if name.len() == 1 && c.is_ascii_alphanumeric() {
                let c = if m.shift { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() };
                vec![0x1b, c as u8]
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

/// Encodes a mouse report. `button`: 0 left, 1 middle, 2 right, 3 release (legacy), 64/65 wheel; +32 motion.
pub fn mouse_bytes(enc: vt100::MouseProtocolEncoding, button: u8, cell: Cell, release: bool, m: &Modifiers) -> Vec<u8> {
    let mods = (m.shift as u8) * 4 + (m.alt as u8) * 8 + (m.ctrl as u8) * 16;
    let (x, y) = (cell.col as u32 + 1, cell.row as u32 + 1);
    match enc {
        vt100::MouseProtocolEncoding::Sgr => format!("\x1b[<{};{};{}{}", button + mods, x, y, if release { 'm' } else { 'M' }).into_bytes(),
        _ => {
            let b = if release { 3 } else { button } + mods;
            let enc = |v: u32| -> u8 { (32 + v.min(223)) as u8 };
            vec![0x1b, b'[', b'M', 32 + b, enc(x), enc(y)]
        }
    }
}

fn normalized(sel: (Cell, Cell)) -> (Cell, Cell) {
    if sel.0 <= sel.1 {
        sel
    } else {
        (sel.1, sel.0)
    }
}

fn is_word(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_alphanumeric() || "-_.~/@:%+=#".contains(c))
}

fn cell_color(c: vt100::Color, fg: bool, bold: bool, s: &Scheme) -> Color32 {
    match c {
        vt100::Color::Default => {
            if fg {
                s.fg
            } else {
                s.bg
            }
        }
        vt100::Color::Idx(i) if i < 8 && bold && fg => s.ansi[i as usize + 8],
        vt100::Color::Idx(i) if i < 16 => s.ansi[i as usize],
        vt100::Color::Idx(i) => xterm256(i),
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

/// Prepares a paste: newlines become CR, and bracketed paste wraps it if the app asked.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let t = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // Never let pasted text end bracketed mode early: drop every ESC, so no
        // "end of paste" marker can survive (nor be re-formed after removing one).
        let t: String = t.chars().filter(|&c| c != '\x1b').collect();
        format!("\x1b[200~{t}\x1b[201~").into_bytes()
    } else {
        t.into_bytes()
    }
}

/// Paste text for a preview: CR becomes a line break, other control characters `^X`.
pub fn visible_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\r' | '\n' => out.push('\n'),
            '\t' => out.push('\t'),
            c if (c as u32) < 0x20 => {
                out.push('^');
                out.push((c as u8 + 0x40) as char);
            }
            c if c.is_control() => out.push('�'),
            c => out.push(c),
        }
    }
    out
}

/// Whether a paste must be confirmed before it is sent. Without bracketed
/// paste, a line break (CR or LF) runs a command at once, and other control
/// characters (Ctrl+C, ESC sequences…) act as keys, so such pastes are shown first.
pub fn paste_needs_confirm(text: &str, bracketed: bool) -> bool {
    !bracketed && text.chars().any(|c| c.is_control() && c != '\t')
}

impl TermView {
    pub fn selection_text(&self, term: &Term) -> Option<String> {
        let (a, b) = normalized(self.sel?);
        let t = term.screen().contents_between(a.row, a.col, b.row, b.col.saturating_add(1));
        (!t.is_empty()).then_some(t)
    }

    pub fn clear_selection(&mut self) {
        self.sel = None;
    }

    pub fn select_all(&mut self, term: &Term) {
        let (rows, cols) = term.size();
        self.sel = Some((Cell { row: 0, col: 0 }, Cell { row: rows.saturating_sub(1), col: cols.saturating_sub(1) }));
    }

    fn input_bytes(&mut self, out: &mut TermOutput, term: &mut Term, bytes: Vec<u8>, record: bool) {
        if bytes.is_empty() {
            return;
        }
        if term.scroll_offset() > 0 {
            term.scroll_to(0);
        }
        if record && bytes == b"\r" {
            if let Some(cmd) = self.tracker.enter(term) {
                out.recorded.push(cmd);
            }
        }
        out.send.extend(bytes);
    }

    /// Draws the terminal into all the space left in `ui` and handles its input.
    pub fn show(&mut self, ui: &mut Ui, term: &Arc<Mutex<Term>>, cfg: &TermCfg, id: egui::Id, want_focus: bool) -> TermOutput {
        let mut out = TermOutput::default();
        let avail = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        let resp = resp.on_hover_cursor(CursorIcon::Text);
        let id = resp.id.with(id);
        let _ = id;
        if want_focus || resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        if resp.clicked() || resp.secondary_clicked() {
            out.clicked = true;
        }
        let focused = resp.has_focus();
        out.focused = focused;
        if focused {
            ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
        }

        let (cw, ch) = ui.fonts(|f| (f.glyph_width(&cfg.font, 'M'), f.row_height(&cfg.font)));
        let (cw, ch) = (cw.max(1.0), ch.max(1.0));
        let pad = 6.0;
        let inner = rect.shrink(pad);
        let cols = ((inner.width() / cw).floor() as u16).max(2);
        let rows = ((inner.height() / ch).floor() as u16).max(1);
        let to_cell = |p: Pos2| -> Cell {
            let c = ((p.x - inner.left()) / cw).floor().clamp(0.0, (cols - 1) as f32) as u16;
            let r = ((p.y - inner.top()) / ch).floor().clamp(0.0, (rows - 1) as f32) as u16;
            Cell { row: r, col: c }
        };

        let mut t = term.lock().unwrap();
        if t.size() != (rows, cols) {
            t.resize(rows, cols);
            out.resized = Some((cols, rows));
            self.sel = None;
        }
        let screen_mode = t.screen().mouse_protocol_mode();
        let enc = t.screen().mouse_protocol_encoding();
        let app_cursor = t.screen().application_cursor();
        let alt_screen = t.screen().alternate_screen();
        let bracketed = t.screen().bracketed_paste();

        // ---- Input -------------------------------------------------------
        for cmd in self.tracker.arrived(&t) {
            if cfg.record {
                out.recorded.push(cmd);
            }
        }
        if self.tracker.is_waiting() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        let events = ui.input(|i| i.events.clone());
        let mods_now = ui.input(|i| i.modifiers);
        let hovered = resp.hovered() || resp.dragged();
        let report_mouse = screen_mode != vt100::MouseProtocolMode::None && !mods_now.shift;
        for ev in &events {
            match ev {
                Event::MouseWheel { unit, delta, modifiers } if hovered => {
                    let lines = match unit {
                        egui::MouseWheelUnit::Line => delta.y,
                        egui::MouseWheelUnit::Point => delta.y / ch,
                        egui::MouseWheelUnit::Page => delta.y * rows as f32,
                    };
                    self.wheel += lines;
                    let steps = self.wheel.trunc() as i32;
                    self.wheel -= steps as f32;
                    if steps == 0 {
                        continue;
                    }
                    let pos = ui.input(|i| i.pointer.hover_pos()).unwrap_or(inner.center());
                    if report_mouse {
                        let b = if steps > 0 { 64 } else { 65 };
                        for _ in 0..steps.unsigned_abs().min(10) {
                            out.send.extend(mouse_bytes(enc, b, to_cell(pos), false, modifiers));
                        }
                    } else if alt_screen && !modifiers.shift {
                        // Full-screen apps without mouse support: arrows, like most terminals.
                        let k = if steps > 0 { Key::ArrowUp } else { Key::ArrowDown };
                        for _ in 0..(steps.unsigned_abs() * 3).min(30) {
                            out.send.extend(key_bytes(k, &Modifiers::NONE, app_cursor).unwrap_or_default());
                        }
                    } else {
                        let cur = t.scroll_offset() as i64;
                        let max = t.screen().scrollback_len() as i64;
                        let new = (cur + steps as i64 * 3).clamp(0, max);
                        t.scroll_to(new as usize);
                    }
                }
                Event::PointerButton { pos, button, pressed, modifiers } if report_mouse && (rect.contains(*pos) || self.mouse_down.is_some()) => {
                    let b = match button {
                        PointerButton::Primary => 0,
                        PointerButton::Middle => 1,
                        PointerButton::Secondary => 2,
                        _ => continue,
                    };
                    if *pressed {
                        self.mouse_down = Some(b);
                        out.send.extend(mouse_bytes(enc, b, to_cell(*pos), false, modifiers));
                    } else {
                        self.mouse_down = None;
                        if screen_mode != vt100::MouseProtocolMode::Press {
                            out.send.extend(mouse_bytes(enc, b, to_cell(*pos), true, modifiers));
                        }
                    }
                }
                Event::PointerMoved(pos) if report_mouse && rect.contains(*pos) => {
                    let c = to_cell(*pos);
                    let send = match screen_mode {
                        vt100::MouseProtocolMode::AnyMotion => true,
                        vt100::MouseProtocolMode::ButtonMotion => self.mouse_down.is_some(),
                        _ => false,
                    };
                    if send && self.last_motion != Some(c) {
                        self.last_motion = Some(c);
                        let b = self.mouse_down.unwrap_or(3) + 32;
                        out.send.extend(mouse_bytes(enc, b, c, false, &mods_now));
                    }
                }
                _ => {}
            }
            if !focused || !cfg.live {
                continue;
            }
            if matches!(ev, Event::Text(_) | Event::Ime(_) | Event::Paste(_)) {
                self.tracker.begin(&t);
            }
            match ev {
                Event::Text(s) => {
                    if mods_now.alt && !mods_now.ctrl {
                        continue; // sent as ESC + key below
                    }
                    self.tracker.text(s);
                    let b = s.as_bytes().to_vec();
                    self.input_bytes(&mut out, &mut t, b, cfg.record);
                }
                Event::Ime(egui::ImeEvent::Commit(s)) => {
                    self.tracker.text(s);
                    let b = s.as_bytes().to_vec();
                    self.input_bytes(&mut out, &mut t, b, cfg.record);
                }
                Event::Copy => {
                    if let Some(text) = self.selection_text(&t) {
                        ui.ctx().copy_text(text);
                        self.sel = None;
                        out.copied = true;
                    } else {
                        self.tracker.clear();
                        self.input_bytes(&mut out, &mut t, vec![0x03], false);
                    }
                }
                Event::Cut => {
                    if mods_now.shift {
                        self.input_bytes(&mut out, &mut t, b"\x1b[3~".to_vec(), false);
                    } else {
                        self.input_bytes(&mut out, &mut t, vec![0x18], false);
                    }
                }
                Event::Paste(text) => {
                    if paste_needs_confirm(text, bracketed) {
                        out.confirm_paste = Some(text.clone());
                    } else {
                        self.tracker.paste(text);
                        let b = paste_bytes(text, bracketed);
                        self.input_bytes(&mut out, &mut t, b, false);
                    }
                }
                Event::Key { key, pressed: true, modifiers, .. } => {
                    // App shortcuts (Ctrl+Shift+…) are handled by the window.
                    if modifiers.ctrl && modifiers.shift && !matches!(key, Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight | Key::Home | Key::End) {
                        continue;
                    }
                    if modifiers.ctrl && matches!(key, Key::Tab) {
                        continue;
                    }
                    if modifiers.shift && matches!(key, Key::PageUp | Key::PageDown) {
                        let cur = t.scroll_offset() as i64;
                        let page = rows as i64 - 1;
                        let new = if *key == Key::PageUp { cur + page } else { cur - page };
                        let max = t.screen().scrollback_len() as i64;
                        t.scroll_to(new.clamp(0, max) as usize);
                        continue;
                    }
                    let Some(bytes) = key_bytes(*key, modifiers, app_cursor) else { continue };
                    match key {
                        Key::Backspace => self.tracker.backspace(),
                        Key::Enter => {}
                        Key::C | Key::U if modifiers.ctrl => self.tracker.clear(),
                        _ => self.tracker.edited(),
                    }
                    self.input_bytes(&mut out, &mut t, bytes, cfg.record);
                }
                _ => {}
            }
        }

        // ---- Selection ---------------------------------------------------
        if !report_mouse {
            if resp.drag_started_by(PointerButton::Primary) {
                if let Some(p) = resp.interact_pointer_pos() {
                    let c = to_cell(p);
                    self.sel = Some((c, c));
                    self.dragging = true;
                }
            }
            if self.dragging {
                if let (Some(p), Some(s)) = (ui.input(|i| i.pointer.latest_pos()), self.sel.as_mut()) {
                    s.1 = to_cell(p);
                }
            }
            if resp.drag_stopped() && self.dragging {
                self.dragging = false;
                if let Some((a, b)) = self.sel {
                    if a == b {
                        self.sel = None;
                    } else if cfg.copy_on_select {
                        if let Some(text) = self.selection_text(&t) {
                            ui.ctx().copy_text(text);
                            out.copied = true;
                        }
                    }
                }
            }
            if resp.clicked_by(PointerButton::Primary) && !resp.double_clicked() && !resp.triple_clicked() {
                self.sel = None;
            }
            if resp.double_clicked() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let c = to_cell(p);
                    let s = t.screen();
                    let word = |col: u16| s.cell(c.row, col).map(|x| is_word(x.contents())).unwrap_or(false);
                    if word(c.col) {
                        let mut a = c.col;
                        while a > 0 && word(a - 1) {
                            a -= 1;
                        }
                        let mut b = c.col;
                        while b + 1 < cols && word(b + 1) {
                            b += 1;
                        }
                        self.sel = Some((Cell { row: c.row, col: a }, Cell { row: c.row, col: b }));
                    }
                }
            }
            if resp.triple_clicked() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let c = to_cell(p);
                    self.sel = Some((Cell { row: c.row, col: 0 }, Cell { row: c.row, col: cols - 1 }));
                }
            }
            if (resp.double_clicked() || resp.triple_clicked()) && cfg.copy_on_select {
                if let Some(text) = self.selection_text(&t) {
                    ui.ctx().copy_text(text);
                    out.copied = true;
                }
            }
        }
        if self.scroll_seen != t.scroll_offset() {
            self.scroll_seen = t.scroll_offset();
            self.sel = None;
        }

        // Right click: paste (PuTTY style) or a menu.
        if cfg.right_click_paste && !report_mouse && resp.secondary_clicked() {
            if let Some(sel) = self.selection_text(&t) {
                ui.ctx().copy_text(sel);
                self.sel = None;
                out.copied = true;
            } else if let Some(text) = crate::clip::get_text() {
                if paste_needs_confirm(&text, bracketed) {
                    out.confirm_paste = Some(text);
                } else if cfg.live {
                    self.tracker.begin(&t);
                    self.tracker.paste(&text);
                    let b = paste_bytes(&text, bracketed);
                    self.input_bytes(&mut out, &mut t, b, false);
                }
            }
        }

        // ---- Drawing -----------------------------------------------------
        let s = cfg.scheme;
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, s.bg);
        let screen = t.screen();
        let sel = self.sel.map(normalized);
        let selected = |r: u16, c: u16| sel.is_some_and(|(a, b)| (Cell { row: r, col: c }) >= a && (Cell { row: r, col: c }) <= b);
        let font = &cfg.font;
        for r in 0..rows {
            let y = inner.top() + r as f32 * ch;
            let mut run = String::new();
            let mut run_x = 0.0;
            let mut run_style: Option<(Color32, bool)> = None;
            let flush = |run: &mut String, run_x: f32, style: Option<(Color32, bool)>| {
                if run.trim().is_empty() {
                    run.clear();
                    return;
                }
                if let Some((fg, bold)) = style {
                    painter.text(pos2(run_x, y), Align2::LEFT_TOP, run.as_str(), font.clone(), fg);
                    if bold {
                        painter.text(pos2(run_x + 0.6, y), Align2::LEFT_TOP, run.as_str(), font.clone(), fg);
                    }
                }
                run.clear();
            };
            let line = t.line_of_row(r);
            let from = cfg.found.partition_point(|m| m.line < line);
            let on_line = &cfg.found[from..from + cfg.found[from..].partition_point(|m| m.line == line)];
            let mut c = 0u16;
            while c < cols {
                let Some(cell) = screen.cell(r, c) else { break };
                if cell.is_wide_continuation() {
                    c += 1;
                    continue;
                }
                let width = if cell.is_wide() { 2 } else { 1 };
                let x = inner.left() + c as f32 * cw;
                let bold = cell.bold();
                let mut fg = cell_color(cell.fgcolor(), true, bold, s);
                let mut bg = cell_color(cell.bgcolor(), false, false, s);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if cell.dim() {
                    fg = fg.gamma_multiply(0.65);
                }
                if let Some(m) = on_line.iter().find(|m| (m.from..=m.to).contains(&c)) {
                    bg = if cfg.found_current == Some(*m) { Color32::from_rgb(0xff, 0x9a, 0x2e) } else { Color32::from_rgb(0xf5, 0xdc, 0x6b) };
                    fg = Color32::BLACK;
                }
                if selected(r, c) {
                    bg = s.selection;
                }
                if bg != s.bg {
                    painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(cw * width as f32 + 0.5, ch + 0.5)), 0.0, bg);
                }
                let text = cell.contents();
                let simple = width == 1 && (text.is_empty() || (text.len() == 1 && text.is_ascii()));
                if simple {
                    let ch_ = if text.is_empty() { " " } else { text };
                    if run_style != Some((fg, bold)) && !(ch_ == " " && run_style.is_some()) {
                        flush(&mut run, run_x, run_style);
                        run_style = Some((fg, bold));
                        run_x = x;
                    }
                    if run.is_empty() {
                        run_x = x;
                    }
                    run.push_str(ch_);
                } else {
                    flush(&mut run, run_x, run_style);
                    run_style = None;
                    let center = pos2(x + cw * width as f32 / 2.0, y + ch / 2.0);
                    painter.text(center, Align2::CENTER_CENTER, text, font.clone(), fg);
                }
                if cell.underline() {
                    painter.line_segment([pos2(x, y + ch - 1.5), pos2(x + cw * width as f32, y + ch - 1.5)], Stroke::new(1.0_f32, fg));
                }
                c += width;
            }
            flush(&mut run, run_x, run_style);
        }

        // Cursor
        let (cr, cc) = screen.cursor_position();
        if !screen.hide_cursor() && t.scroll_offset() == 0 && cr < rows && cc < cols {
            let x = inner.left() + cc as f32 * cw;
            let y = inner.top() + cr as f32 * ch;
            let wide = screen.cell(cr, cc).is_some_and(|c| c.is_wide());
            let r = Rect::from_min_size(pos2(x, y), vec2(cw * if wide { 2.0 } else { 1.0 }, ch));
            let time = ui.input(|i| i.time);
            let on = !cfg.cursor_blink || !focused || (time * 1000.0 / 530.0) as i64 % 2 == 0;
            if focused && cfg.cursor_blink {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(530));
            }
            if !focused {
                painter.rect_stroke(r.shrink(0.5), 0.0, Stroke::new(1.0_f32, s.cursor), egui::StrokeKind::Inside);
            } else if on {
                painter.rect_filled(r, 0.0, s.cursor);
                if let Some(cell) = screen.cell(cr, cc) {
                    let text = cell.contents();
                    if !text.is_empty() && text != " " {
                        painter.text(r.center(), Align2::CENTER_CENTER, text, font.clone(), s.bg);
                    }
                }
            }
            if focused {
                ui.ctx().output_mut(|o| o.ime = Some(egui::output::IMEOutput { rect, cursor_rect: r }));
            }
        }

        // Scrollback position
        let off = t.scroll_offset();
        if off > 0 {
            let total = screen.scrollback_len().max(1) as f32;
            let bar_h = (rect.height() * rows as f32 / (rows as f32 + total)).max(24.0);
            let frac = off as f32 / total;
            let y = rect.bottom() - bar_h - (rect.height() - bar_h) * frac;
            painter.rect_filled(Rect::from_min_size(pos2(rect.right() - 6.0, y), vec2(4.0, bar_h)), 2.0, s.fg.gamma_multiply(0.35));
            let label = format!("{off} lines up · Shift+PgDn or type to return");
            let g = painter.layout_no_wrap(label, egui::FontId::proportional(12.0), s.bg);
            let br = Rect::from_min_size(pos2(rect.right() - g.size().x - 26.0, rect.top() + 8.0), g.size() + vec2(14.0, 6.0));
            painter.rect_filled(br, 6.0, s.fg.gamma_multiply(0.85));
            painter.galley(br.min + vec2(7.0, 3.0), g, s.bg);
        }
        drop(t);

        if !cfg.right_click_paste || report_mouse {
            let has_sel = self.sel.is_some();
            resp.context_menu(|ui| {
                ui.set_min_width(200.0);
                if ui.add_enabled(has_sel, egui::Button::new("Copy").shortcut_text("Ctrl+C")).clicked() {
                    if let Some(text) = self.selection_text(&term.lock().unwrap()) {
                        ui.ctx().copy_text(text);
                        out.copied = true;
                    }
                    ui.close();
                }
                if ui.add_enabled(cfg.live, egui::Button::new("Paste").shortcut_text("Ctrl+V")).clicked() {
                    if let Some(text) = crate::clip::get_text() {
                        if paste_needs_confirm(&text, bracketed) {
                            out.confirm_paste = Some(text);
                        } else {
                            self.tracker.begin(&term.lock().unwrap());
                            self.tracker.paste(&text);
                            out.send.extend(paste_bytes(&text, bracketed));
                        }
                    }
                    ui.close();
                }
                if ui.button("Select all").clicked() {
                    self.select_all(&term.lock().unwrap());
                    ui.close();
                }
                if ui.add(egui::Button::new("Find…").shortcut_text("Ctrl+Shift+F")).clicked() {
                    out.menu = Some(MenuAction::Find);
                    ui.close();
                }
                if ui.button("Clear scrollback").clicked() {
                    out.menu = Some(MenuAction::ClearScrollback);
                    ui.close();
                }
                ui.separator();
                if ui.button("Split right").clicked() {
                    out.menu = Some(MenuAction::SplitRight);
                    ui.close();
                }
                if ui.button("Duplicate tab").clicked() {
                    out.menu = Some(MenuAction::Duplicate);
                    ui.close();
                }
                if ui.button("Reconnect").clicked() {
                    out.menu = Some(MenuAction::Reconnect);
                    ui.close();
                }
                ui.separator();
                if ui.button("Close").clicked() {
                    out.menu = Some(MenuAction::Close);
                    ui.close();
                }
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let none = Modifiers::NONE;
        assert_eq!(key_bytes(Key::ArrowUp, &none, false).unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(Key::ArrowUp, &none, true).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(Key::ArrowLeft, &Modifiers::CTRL, false).unwrap(), b"\x1b[1;5D");
        assert_eq!(key_bytes(Key::C, &Modifiers::CTRL, false).unwrap(), vec![3]);
        assert_eq!(key_bytes(Key::D, &Modifiers::CTRL, false).unwrap(), vec![4]);
        assert_eq!(key_bytes(Key::Enter, &none, false).unwrap(), b"\r");
        assert_eq!(key_bytes(Key::Backspace, &none, false).unwrap(), b"\x7f");
        assert_eq!(key_bytes(Key::F5, &none, false).unwrap(), b"\x1b[15~");
        assert_eq!(key_bytes(Key::F1, &none, false).unwrap(), b"\x1bOP");
        assert_eq!(key_bytes(Key::Delete, &none, false).unwrap(), b"\x1b[3~");
        assert_eq!(key_bytes(Key::Tab, &Modifiers::SHIFT, false).unwrap(), b"\x1b[Z");
        assert_eq!(key_bytes(Key::B, &Modifiers::ALT, false).unwrap(), b"\x1bb");
        assert_eq!(key_bytes(Key::A, &none, false), None, "letters come as text");
    }

    #[test]
    fn mouse() {
        let c = Cell { row: 4, col: 9 };
        assert_eq!(mouse_bytes(vt100::MouseProtocolEncoding::Sgr, 0, c, false, &Modifiers::NONE), b"\x1b[<0;10;5M");
        assert_eq!(mouse_bytes(vt100::MouseProtocolEncoding::Sgr, 0, c, true, &Modifiers::NONE), b"\x1b[<0;10;5m");
        assert_eq!(mouse_bytes(vt100::MouseProtocolEncoding::Default, 0, c, false, &Modifiers::NONE), vec![0x1b, b'[', b'M', 32, 42, 37]);
    }

    #[test]
    fn paste() {
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~x[201~y\x1b[201~");
        // A nested end marker must not be re-formed by removing the inner one.
        let b = paste_bytes("\x1b[20\x1b[201~1~rm -rf ~\r", true);
        let inner = &b[6..b.len() - 6];
        assert!(!inner.contains(&0x1b), "no ESC inside a bracketed paste: {b:?}");
    }

    #[test]
    fn pastes_that_would_run_or_act_as_keys_are_confirmed() {
        assert!(paste_needs_confirm("a\nb", false));
        assert!(paste_needs_confirm("rm -rf /tmp/x\r", false), "a lone CR runs the line too");
        assert!(paste_needs_confirm("ls\x03", false));
        assert!(paste_needs_confirm("\x1b[201~", false));
        assert!(!paste_needs_confirm("git status", false));
        assert!(!paste_needs_confirm("a\tb", false));
        assert!(!paste_needs_confirm("a\nb", true), "bracketed paste does not run lines");
        assert_eq!(visible_controls("a\rb\x03\x1b[A"), "a\nb^C^[[A");
    }
}
