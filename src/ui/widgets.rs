//! Small shared widgets in the Forge family style.

use super::theme::{pal, regular, semibold, Icon};
use eframe::egui::{self, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, Response, RichText, Sense, Stroke, Ui};

pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    Frame::new().fill(p.card).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    });
}

pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let p = pal(ui);
    ui.add_enabled(enabled, egui::Button::new(RichText::new(text).color(p.on_accent).font(semibold(14.0))).fill(p.accent).corner_radius(8))
}

pub fn danger_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let p = pal(ui);
    ui.add_enabled(enabled, egui::Button::new(RichText::new(text).color(Color32::WHITE).font(semibold(14.0))).fill(p.danger).corner_radius(8))
}

pub fn button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).corner_radius(8))
}

pub fn button_enabled(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    ui.add_enabled(enabled, egui::Button::new(text).corner_radius(8))
}

pub fn icon_button(ui: &mut Ui, icon: Icon, tooltip: &str) -> Response {
    let p = pal(ui);
    let text = if icon.glyph().is_empty() { tooltip.chars().next().map(String::from).unwrap_or_default() } else { icon.glyph().to_string() };
    ui.add(egui::Button::new(RichText::new(text).size(14.0).color(p.muted)).frame(false).min_size(vec2(28.0, 28.0))).on_hover_text(tooltip)
}

pub fn chip(ui: &mut Ui, label: &str, active: bool, color: Option<Color32>) -> Response {
    let p = pal(ui);
    let fill = if active { p.selected } else { p.hover };
    let stroke = if active { Stroke::new(1.0_f32, p.accent) } else { Stroke::NONE };
    let mut text = RichText::new(label).size(12.5);
    if let Some(c) = color {
        text = text.color(c);
    }
    ui.add(egui::Button::new(text).fill(fill).stroke(stroke).corner_radius(20).min_size(vec2(0.0, 24.0)))
}

pub fn tag(ui: &mut Ui, label: &str) {
    let p = pal(ui);
    Frame::new().fill(p.hover).corner_radius(10).inner_margin(Margin::symmetric(7, 1)).show(ui, |ui| {
        ui.label(RichText::new(label).size(11.5).color(p.muted));
    });
}

pub fn section(ui: &mut Ui, title: &str) {
    let p = pal(ui);
    ui.add_space(4.0);
    ui.label(RichText::new(title.to_uppercase()).font(semibold(11.5)).color(p.faint));
}

pub fn page_header(ui: &mut Ui, title: &str, subtitle: &str, actions: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new(title).font(semibold(24.0)));
            if !subtitle.is_empty() {
                ui.label(RichText::new(subtitle).color(p.muted));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), actions);
    });
    ui.add_space(8.0);
}

pub fn setting_row(ui: &mut Ui, title: &str, text: &str, control: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_max_width((ui.available_width() - 280.0).max(200.0));
            ui.label(RichText::new(title).font(semibold(14.0)));
            if !text.is_empty() {
                ui.label(RichText::new(text).size(12.5).color(p.muted));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), control);
    });
    ui.add_space(6.0);
}

pub fn empty_state(ui: &mut Ui, icon: Icon, title: &str, text: &str) {
    let p = pal(ui);
    ui.vertical_centered(|ui| {
        ui.add_space(40.0);
        if !icon.glyph().is_empty() {
            ui.label(RichText::new(icon.glyph()).size(40.0).color(p.accent));
        }
        ui.add_space(8.0);
        ui.label(RichText::new(title).font(semibold(18.0)));
        ui.label(RichText::new(text).color(p.muted));
        ui.add_space(12.0);
    });
}

pub fn note(ui: &mut Ui, icon: Icon, color: Color32, text: &str) {
    let p = pal(ui);
    Frame::new().fill(color.gamma_multiply(if p.dark { 0.14 } else { 0.10 })).stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.5))).corner_radius(10).inner_margin(Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            if !icon.glyph().is_empty() {
                ui.label(RichText::new(icon.glyph()).color(color));
            }
            ui.label(RichText::new(text).color(p.text));
        });
    });
}

/// A modal dialog. Returns true when it should close (Esc or click outside).
pub fn modal(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut Ui)) -> bool {
    let p = super::theme::pal_ctx(ctx);
    let r = egui::Modal::new(egui::Id::new(id))
        .frame(Frame::new().fill(p.card).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(14).inner_margin(Margin::same(20)))
        .show(ctx, |ui| {
            ui.set_width(width);
            add(ui)
        });
    r.should_close()
}

pub fn modal_title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(semibold(19.0)));
    ui.add_space(6.0);
}

pub fn para(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.label(RichText::new(text).color(p.muted));
}

pub fn mono(ui: &mut Ui, text: &str) -> Response {
    let p = pal(ui);
    Frame::new().fill(p.hover).corner_radius(8).inner_margin(Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(RichText::new(text).monospace().size(13.0)).wrap())
    })
    .inner
}

/// Placeholder text in the faint colour (the theme's text colour override would
/// otherwise make it look like a real value).
pub fn hint_text(ui: &Ui, text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(pal(ui).faint)
}

pub fn text_field(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    ui.add(egui::TextEdit::singleline(value).hint_text(hint_text(ui, hint)).desired_width(width).margin(vec2(8.0, 5.0)))
}

pub fn password_field(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    ui.add(egui::TextEdit::singleline(value).hint_text(hint_text(ui, hint)).password(true).desired_width(width).margin(vec2(8.0, 5.0)))
}

pub fn label_row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.add_sized(vec2(130.0, 26.0), egui::Label::new(RichText::new(label).color(p.muted)));
        add(ui);
    });
}

pub fn dot(ui: &mut Ui, color: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    ui.painter().circle_filled(r.center(), size / 2.0, color);
}

pub fn status_dot_color(state: u8, p: &super::theme::Palette) -> Color32 {
    match state {
        0 => p.warn,
        1 => p.ok,
        _ => p.faint,
    }
}

pub fn small(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.label(RichText::new(text).font(regular(12.0)).color(p.muted));
}

/// A square check box: a round one would look like one of several choices.
pub fn check<'a>(ui: &mut Ui, on: &'a mut bool, text: impl egui::IntoAtoms<'a>) -> Response {
    ui.scope(|ui| {
        square(ui);
        ui.checkbox(on, text)
    })
    .inner
}

pub fn square(ui: &mut Ui) {
    let w = &mut ui.visuals_mut().widgets;
    for v in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        v.corner_radius = 4.into();
    }
}
