//! The HostForge window.

mod app;
mod demo;
mod dialogs;
mod files;
mod hosts;
mod pages;
mod rtl;
mod side;
pub mod terminal;
mod theme;
mod widgets;

pub use app::Options;
use eframe::egui;

pub const ICON_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icon-256.png"));

pub fn window_icon() -> egui::IconData {
    match image::load_from_memory(ICON_PNG) {
        Ok(img) => {
            let rgba = img.into_rgba8();
            let (width, height) = rgba.dimensions();
            egui::IconData { rgba: rgba.into_raw(), width, height }
        }
        Err(_) => egui::IconData::default(),
    }
}

pub(crate) fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::new("hostforge-logo");
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return t;
    }
    let img = image::load_from_memory(ICON_PNG).map(|i| i.into_rgba8()).unwrap_or_default();
    let (w, h) = img.dimensions();
    let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
    let t = ctx.load_texture("hostforge-logo", ci, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}

pub fn run(options: Options) -> Result<(), String> {
    let _lock = if options.demo {
        None
    } else {
        match crate::single::claim(&crate::paths::data_dir()) {
            crate::single::Start::First(l) => l,
            crate::single::Start::AlreadyRunning => {
                crate::single::ask_to_show(&crate::paths::data_dir());
                return Ok(());
            }
        }
    };
    let title = if options.demo { "HostForge (demo)" } else { "HostForge" };
    let mut viewport = egui::ViewportBuilder::default().with_title(title).with_inner_size([1360.0, 820.0]).with_min_inner_size([900.0, 560.0]).with_icon(window_icon()).with_drag_and_drop(true);
    if options.screenshot.is_some() {
        // Fully on screen: parts of a window outside the screen are not rendered, so
        // PrintWindow would get blank areas there.
        viewport = viewport.with_position([0.0, 0.0]);
    }
    let native = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Glow, persist_window: false, ..Default::default() };
    eframe::run_native(title, native, Box::new(move |cc| Ok(Box::new(app::App::new(cc, options))))).map_err(|e| e.to_string())
}
