//! Names in Arabic, Kurdish, Persian or Hebrew script. egui draws letters one
//! by one from left to right, which makes such names unreadable, so Windows
//! draws them (joined and in the right order) and the result is kept as a
//! small picture.

use eframe::egui::{self, Color32, Pos2, Rect};
use std::collections::HashMap;

/// Whether a text needs the help of Windows.
pub fn needed(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF))
}

#[derive(Clone, Default)]
struct Cache {
    items: HashMap<(String, u32), Option<egui::TextureHandle>>,
}

/// Draws `text` with its left edge at `pos` (vertically centred). Returns the width.
pub fn paint(painter: &egui::Painter, pos: Pos2, max: f32, text: &str, size: f32, color: Color32) -> f32 {
    let ctx = painter.ctx();
    let ppp = ctx.pixels_per_point();
    let px = (size * ppp * 1.33).round().max(8.0) as u32;
    let id = egui::Id::new("hostforge-rtl");
    let key = (text.to_string(), px);
    let known = ctx.data(|d| d.get_temp::<std::sync::Arc<std::sync::Mutex<Cache>>>(id));
    let cache = known.unwrap_or_else(|| {
        let c = std::sync::Arc::new(std::sync::Mutex::new(Cache::default()));
        ctx.data_mut(|d| d.insert_temp(id, c.clone()));
        c
    });
    let mut c = cache.lock().unwrap();
    if c.items.len() > 1500 {
        c.items.clear();
    }
    let tex = c.items.entry(key).or_insert_with(|| draw(text, px).map(|(w, h, a)| {
        let img = egui::ColorImage::new([w, h], a.into_iter().map(Color32::from_white_alpha).collect());
        ctx.load_texture("rtl", img, egui::TextureOptions::LINEAR)
    }));
    let Some(t) = tex else {
        let g = painter.layout_no_wrap(text.to_string(), egui::FontId::proportional(size), color);
        let w = g.size().x;
        painter.galley(pos - egui::vec2(0.0, g.size().y / 2.0), g, color);
        return w;
    };
    let s = t.size_vec2() / ppp;
    let w = s.x.min(max);
    let r = Rect::from_min_size(egui::pos2(pos.x, ((pos.y - s.y / 2.0) * ppp).round() / ppp), egui::vec2(w, s.y));
    // Too long: the beginning of the name (its right end) stays visible.
    let u0 = 1.0 - w / s.x;
    painter.image(t.id(), r, Rect::from_min_max(egui::pos2(u0, 0.0), egui::pos2(1.0, 1.0)), color);
    w
}

/// Size and coverage of the text, drawn by GDI in memory.
#[cfg(windows)]
fn draw(text: &str, px: u32) -> Option<(usize, usize, Vec<u8>)> {
    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::*;
    let mut t: Vec<u16> = text.chars().filter(|c| !c.is_control()).take(300).collect::<String>().encode_utf16().collect();
    if t.is_empty() {
        return None;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let font = CreateFontW(-((px as f32 / 1.33).round() as i32), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET.0 as u32, OUT_TT_PRECIS.0 as u32, CLIP_DEFAULT_PRECIS.0 as u32, ANTIALIASED_QUALITY.0 as u32, 0, w!("Segoe UI"));
        let old_font = SelectObject(dc, font);
        let mut r = RECT::default();
        DrawTextW(dc, &mut t, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        let (w, h) = ((r.right + 2).clamp(1, 4000), (r.bottom + 2).clamp(1, 200));
        let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let out = match CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let old = SelectObject(dc, bmp);
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0xFF_FFFF));
                r = RECT { left: 1, top: 1, right: w, bottom: h };
                DrawTextW(dc, &mut t, &mut r, DT_SINGLELINE | DT_NOPREFIX | DT_NOCLIP);
                let _ = GdiFlush();
                let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
                let a = px.chunks_exact(4).map(|c| ((c[1] as f32 / 255.0).powf(1.25) * 255.0) as u8).collect();
                SelectObject(dc, old);
                let _ = DeleteObject(bmp);
                Some((w as usize, h as usize, a))
            }
            _ => None,
        };
        SelectObject(dc, old_font);
        let _ = DeleteObject(font);
        let _ = DeleteDC(dc);
        out
    }
}
#[cfg(not(windows))]
fn draw(_: &str, _: u32) -> Option<(usize, usize, Vec<u8>)> {
    None
}

/// Text that may be in any script, cut off at `max`.
pub fn text(painter: &egui::Painter, pos: Pos2, max: f32, text: &str, size: f32, color: Color32) -> f32 {
    if max < 4.0 {
        return 0.0;
    }
    if needed(text) {
        return paint(painter, pos, max, text, size, color);
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), egui::FontId::proportional(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max);
    let g = painter.layout_job(job);
    let w = g.size().x;
    painter.galley(pos - egui::vec2(0.0, g.size().y / 2.0), g, color);
    w
}

/// A label for dialogs.
pub fn label(ui: &mut egui::Ui, s: &str, size: f32, color: Color32) -> egui::Response {
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w, size * 1.6), egui::Sense::hover());
    let used = text(&ui.painter_at(r), r.left_center(), w, s, size, color);
    if used >= w - 1.0 {
        return resp.on_hover_text(s);
    }
    resp
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_draws_joined_letters() {
        assert!(super::needed("سڵاو.txt") && !super::needed("plain ü.txt"));
        let (w, _, a) = super::draw("سڵاو", 40).unwrap();
        assert!(a.iter().any(|x| *x > 200));
        // Joined letters are narrower than the same letters kept apart.
        let (apart, _, _) = super::draw("س\u{200C}ڵ\u{200C}ا\u{200C}و", 40).unwrap();
        assert!(w < apart, "{w} {apart}");
    }
}
