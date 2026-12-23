//! Colours, fonts, icon glyphs and terminal colour schemes.

use crate::model::ThemeChoice;
use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Theme, ThemePreference, Visuals};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const VIOLET: Color32 = Color32::from_rgb(0x8b, 0x7c, 0xff);
pub const CORAL: Color32 = Color32::from_rgb(0xff, 0x5a, 0x4e);
pub const AMBER: Color32 = Color32::from_rgb(0xf2, 0xa9, 0x3b);
pub const GREEN: Color32 = Color32::from_rgb(0x22, 0xc5, 0x5e);

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub rail: Color32,
    pub card: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub danger: Color32,
    pub warn: Color32,
    pub ok: Color32,
    pub info: Color32,
}

static CONTRAST: std::sync::RwLock<Option<Palette>> = std::sync::RwLock::new(None);

/// Windows is set to a contrast theme.
#[cfg(windows)]
pub fn system_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    let mut h = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, h.cbSize, Some(&mut h as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    ok.is_ok() && h.dwFlags.contains(HCF_HIGHCONTRASTON)
}
#[cfg(not(windows))]
pub fn system_contrast() -> bool {
    false
}

/// Uses the colours of the Windows contrast theme (or a fixed black one when
/// Windows has none turned on).
pub fn set_contrast(on: bool) {
    #[cfg(windows)]
    let colour = |i: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX, other: Color32| {
        if !system_contrast() {
            return other;
        }
        let c = unsafe { windows::Win32::Graphics::Gdi::GetSysColor(i) };
        Color32::from_rgb(c as u8, (c >> 8) as u8, (c >> 16) as u8)
    };
    #[cfg(windows)]
    let p = {
        use windows::Win32::Graphics::Gdi::{COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT};
        let bg = colour(COLOR_WINDOW, Color32::BLACK);
        let text = colour(COLOR_WINDOWTEXT, Color32::WHITE);
        let accent = colour(COLOR_HIGHLIGHT, Color32::from_rgb(0x1a, 0xeb, 0xff));
        let dark = bg.intensity() < 0.5;
        let strong = |d: Color32, l: Color32| if dark { d } else { l };
        // Selected rows: a tint of the highlight colour that text stays readable on.
        let selected = bg.lerp_to_gamma(accent, 0.35);
        Palette {
            dark,
            bg,
            rail: bg,
            card: bg,
            hover: bg.lerp_to_gamma(text, 0.18),
            selected,
            border: text,
            text,
            muted: text,
            faint: colour(COLOR_GRAYTEXT, Color32::from_rgb(0xc8, 0xc8, 0xc8)),
            accent,
            on_accent: colour(COLOR_HIGHLIGHTTEXT, Color32::BLACK),
            danger: strong(Color32::from_rgb(0xff, 0x7a, 0x70), Color32::from_rgb(0xa8, 0, 0)),
            warn: strong(Color32::from_rgb(0xff, 0xff, 0x00), Color32::from_rgb(0x7a, 0x4a, 0)),
            ok: strong(Color32::from_rgb(0x3f, 0xf2, 0x3f), Color32::from_rgb(0, 0x64, 0)),
            info: accent,
        }
    };
    #[cfg(not(windows))]
    let p = palette(true);
    *CONTRAST.write().unwrap() = on.then_some(p);
}

pub fn contrast() -> bool {
    CONTRAST.read().unwrap().is_some()
}

pub fn palette(dark: bool) -> Palette {
    if let Some(p) = *CONTRAST.read().unwrap() {
        return p;
    }
    if dark {
        Palette {
            dark,
            bg: Color32::from_rgb(0x10, 0x12, 0x1a),
            rail: Color32::from_rgb(0x0b, 0x0c, 0x13),
            card: Color32::from_rgb(0x17, 0x1a, 0x25),
            hover: Color32::from_rgb(0x1e, 0x22, 0x30),
            selected: Color32::from_rgb(0x24, 0x22, 0x48),
            border: Color32::from_rgb(0x2a, 0x2e, 0x3d),
            text: Color32::from_rgb(0xe8, 0xea, 0xf2),
            muted: Color32::from_rgb(0x9b, 0xa1, 0xb5),
            faint: Color32::from_rgb(0x66, 0x6c, 0x80),
            accent: VIOLET,
            on_accent: Color32::from_rgb(0x0c, 0x0a, 0x24),
            danger: CORAL,
            warn: AMBER,
            ok: GREEN,
            info: Color32::from_rgb(0x38, 0xbd, 0xf8),
        }
    } else {
        Palette {
            dark,
            bg: Color32::from_rgb(0xf4, 0xf5, 0xf9),
            rail: Color32::from_rgb(0xff, 0xff, 0xff),
            card: Color32::from_rgb(0xff, 0xff, 0xff),
            hover: Color32::from_rgb(0xed, 0xee, 0xf5),
            selected: Color32::from_rgb(0xe6, 0xe2, 0xff),
            border: Color32::from_rgb(0xdb, 0xdd, 0xe8),
            text: Color32::from_rgb(0x16, 0x18, 0x24),
            muted: Color32::from_rgb(0x58, 0x5d, 0x72),
            faint: Color32::from_rgb(0x8e, 0x93, 0xa6),
            accent: Color32::from_rgb(0x5b, 0x45, 0xe8),
            on_accent: Color32::WHITE,
            danger: Color32::from_rgb(0xdc, 0x35, 0x2a),
            warn: Color32::from_rgb(0xb4, 0x6c, 0x06),
            ok: Color32::from_rgb(0x16, 0x8a, 0x44),
            info: Color32::from_rgb(0x07, 0x7f, 0xc0),
        }
    }
}

pub fn pal(ui: &egui::Ui) -> Palette {
    palette(ui.visuals().dark_mode)
}

pub fn pal_ctx(ctx: &egui::Context) -> Palette {
    palette(ctx.style().visuals.dark_mode)
}

fn visuals(dark: bool) -> Visuals {
    let p = palette(dark);
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = p.bg;
    v.window_fill = p.card;
    v.extreme_bg_color = if dark { Color32::from_rgb(0x0b, 0x0d, 0x14) } else { Color32::WHITE };
    if contrast() {
        v.extreme_bg_color = p.bg;
    }
    v.faint_bg_color = p.hover;
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.faint);
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = if dark { Color32::from_rgb(0x3b, 0x33, 0x8a) } else { Color32::from_rgb(0xd4, 0xcc, 0xff) };
    if contrast() {
        v.selection.bg_fill = p.selected;
    }
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.danger;
    let r = CornerRadius::same(6);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.muted);
    v.widgets.inactive.bg_fill = p.hover;
    v.widgets.inactive.weak_bg_fill = p.hover;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border.lerp_to_gamma(p.faint, 0.45));
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.hovered.bg_fill = p.border;
    v.widgets.hovered.weak_bg_fill = p.border;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.faint);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.active.bg_fill = p.border;
    v.widgets.active.weak_bg_fill = p.border;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.open.bg_fill = p.hover;
    v.widgets.open.weak_bg_fill = p.hover;
    v
}

static ICON_FONT: AtomicBool = AtomicBool::new(false);

/// Terminal font families that were found on this PC.
pub struct TermFonts {
    pub available: Vec<String>,
}

fn fonts_dir() -> std::path::PathBuf {
    std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into()).join("Fonts")
}

fn load_fonts(ctx: &egui::Context) -> TermFonts {
    let dir = fonts_dir();
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, files: &[&str]| -> bool {
        for f in files {
            if let Ok(bytes) = std::fs::read(dir.join(f)) {
                fonts.font_data.insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
                return true;
            }
        }
        false
    };
    // System fonts are read at run time, so the program stays small.
    let regular = add("ui", &["segoeui.ttf"]);
    let semibold = add("ui-semibold", &["seguisb.ttf"]);
    let icons = add("ui-icons", &["segmdl2.ttf", "SegoeIcons.ttf"]);
    let symbols = add("symbols", &["seguisym.ttf"]);
    let cascadia = add("Cascadia Mono", &["CascadiaMono.ttf", "CascadiaCode.ttf"]);
    let consolas = add("Consolas", &["consola.ttf"]);
    let consolas_bold = add("Consolas Bold", &["consolab.ttf"]);
    ICON_FONT.store(icons, Ordering::Relaxed);

    let defaults = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mono_defaults = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let mut body = Vec::new();
    if regular {
        body.push("ui".to_string());
    }
    if icons {
        body.push("ui-icons".to_string());
    }
    body.extend(defaults.iter().cloned());
    if symbols {
        body.push("symbols".into());
    }
    let mut strong = Vec::new();
    if semibold {
        strong.push("ui-semibold".to_string());
    }
    strong.extend(body.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, body.clone());
    fonts.families.insert(FontFamily::Name("semibold".into()), strong);

    // Terminal families: the chosen font first, then the built-in Hack (box drawing),
    // then Segoe UI (Arabic, Kurdish, Hebrew…) and Segoe UI Symbol.
    let mut fallback: Vec<String> = mono_defaults.clone();
    if regular {
        fallback.push("ui".into());
    }
    if symbols {
        fallback.push("symbols".into());
    }
    fallback.extend(defaults.iter().cloned());
    let mut available = Vec::new();
    let mut family = |name: &str, first: Option<&str>| {
        let mut list: Vec<String> = first.map(|f| vec![f.to_string()]).unwrap_or_default();
        list.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(format!("term:{name}").into()), list);
    };
    if cascadia {
        family("Cascadia Mono", Some("Cascadia Mono"));
        available.push("Cascadia Mono".to_string());
    }
    if consolas {
        family("Consolas", Some("Consolas"));
        available.push("Consolas".to_string());
        family("Consolas:bold", Some(if consolas_bold { "Consolas Bold" } else { "Consolas" }));
    }
    family("Hack", None);
    available.push("Hack".to_string());
    let mut mono = mono_defaults;
    if cascadia {
        mono.insert(0, "Cascadia Mono".into());
    }
    fonts.families.insert(FontFamily::Monospace, mono);
    ctx.set_fonts(fonts);
    TermFonts { available }
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// The font for terminal text; falls back to the built-in monospace font.
pub fn term_font(name: &str, size: f32, fonts: &TermFonts) -> FontId {
    let n = if fonts.available.iter().any(|f| f == name) { name } else { fonts.available.first().map(String::as_str).unwrap_or("Hack") };
    FontId::new(size, FontFamily::Name(format!("term:{n}").into()))
}

pub fn install(ctx: &egui::Context) -> TermFonts {
    let tf = load_fonts(ctx);
    ctx.set_visuals_of(Theme::Dark, visuals(true));
    ctx.set_visuals_of(Theme::Light, visuals(false));
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, semibold(22.0)),
            (TextStyle::Body, regular(14.0)),
            (TextStyle::Button, regular(14.0)),
            (TextStyle::Small, regular(12.0)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.scroll.bar_width = 10.0;
        style.spacing.scroll.floating = true;
        style.interaction.selectable_labels = false;
        style.visuals.indent_has_left_vline = false;
    });
    tf
}

pub fn apply_choice(ctx: &egui::Context, choice: ThemeChoice) {
    for (t, dark) in [(Theme::Dark, true), (Theme::Light, false)] {
        let mut v = visuals(dark);
        v.indent_has_left_vline = false;
        ctx.set_visuals_of(t, v);
    }
    if contrast() {
        ctx.set_theme(if palette(true).dark { ThemePreference::Dark } else { ThemePreference::Light });
        return;
    }
    ctx.set_theme(match choice {
        ThemeChoice::Dark => ThemePreference::Dark,
        ThemeChoice::Light => ThemePreference::Light,
        ThemeChoice::System => ThemePreference::System,
    });
}

/// Icon glyphs from the Windows icon font (Segoe MDL2 Assets / Segoe Fluent Icons).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Icon(pub &'static str);

#[allow(dead_code)]
impl Icon {
    pub const SEARCH: Icon = Icon("\u{E721}");
    pub const SETTINGS: Icon = Icon("\u{E713}");
    pub const DELETE: Icon = Icon("\u{E74D}");
    pub const REFRESH: Icon = Icon("\u{E72C}");
    pub const FOLDER: Icon = Icon("\u{F12B}");
    pub const HISTORY: Icon = Icon("\u{E81C}");
    pub const WARNING: Icon = Icon("\u{E7BA}");
    pub const INFO: Icon = Icon("\u{E946}");
    pub const SHIELD: Icon = Icon("\u{EA18}");
    pub const CHECK: Icon = Icon("\u{E73E}");
    pub const CLOSE: Icon = Icon("\u{E711}");
    pub const CHEVRON_RIGHT: Icon = Icon("\u{E76C}");
    pub const CHEVRON_UP: Icon = Icon("\u{E70E}");
    pub const BACK: Icon = Icon("\u{E72B}");
    pub const FORWARD: Icon = Icon("\u{E72A}");
    pub const STAR: Icon = Icon("\u{E734}");
    pub const STAR_ON: Icon = Icon("\u{E735}");
    pub const PAUSE: Icon = Icon("\u{E769}");
    pub const DRIVE: Icon = Icon("\u{EDA2}");
    pub const PC: Icon = Icon("\u{E7F4}");
    pub const SYNC: Icon = Icon("\u{E895}");
    pub const SPEED: Icon = Icon("\u{EC4A}");
    pub const PASTE: Icon = Icon("\u{E77F}");
    pub const CHEVRON_DOWN: Icon = Icon("\u{E70D}");
    pub const DOCUMENT: Icon = Icon("\u{E8A5}");
    pub const LINK: Icon = Icon("\u{E71B}");
    pub const GLOBE: Icon = Icon("\u{E774}");
    pub const COPY: Icon = Icon("\u{E8C8}");
    pub const PLAY: Icon = Icon("\u{E768}");
    pub const STOP: Icon = Icon("\u{E71A}");
    pub const ADD: Icon = Icon("\u{E710}");
    pub const EDIT: Icon = Icon("\u{E70F}");
    pub const SAVE: Icon = Icon("\u{E74E}");
    pub const LOCK: Icon = Icon("\u{E72E}");
    pub const UNLOCK: Icon = Icon("\u{E785}");
    pub const MORE: Icon = Icon("\u{E712}");
    pub const IMPORT: Icon = Icon("\u{E8B5}");
    pub const EXPORT: Icon = Icon("\u{EDE1}");
    pub const TAG: Icon = Icon("\u{E8EC}");
    pub const SERVER: Icon = Icon("\u{E839}");
    pub const UPLOAD: Icon = Icon("\u{E898}");
    pub const DOWNLOAD: Icon = Icon("\u{E896}");
    pub const CODE: Icon = Icon("\u{E943}");
    pub const TERMINAL: Icon = Icon("\u{E756}");
    pub const KEY: Icon = Icon("\u{E8D7}");
    pub const UP: Icon = Icon("\u{E74A}");
    pub const DOWN: Icon = Icon("\u{E74B}");
    pub const NEW_FOLDER: Icon = Icon("\u{E8F4}");
    pub const RENAME: Icon = Icon("\u{E8AC}");
    pub const SPLIT: Icon = Icon("\u{E8A9}");
    pub const SWITCH: Icon = Icon("\u{E8AB}");
    pub const PLUG: Icon = Icon("\u{E703}");
    pub const EYE: Icon = Icon("\u{E7B3}");
    pub const HIDE: Icon = Icon("\u{ED1A}");
    pub const SIDEBAR: Icon = Icon("\u{E8A0}");
    pub const NETWORK: Icon = Icon("\u{E968}");
    pub const RESTART: Icon = Icon("\u{E777}");
    pub const LIST: Icon = Icon("\u{EA37}");
    pub const FINGERPRINT: Icon = Icon("\u{E928}");

    pub fn glyph(self) -> &'static str {
        if ICON_FONT.load(Ordering::Relaxed) {
            self.0
        } else {
            ""
        }
    }

    pub fn with(self, text: &str) -> String {
        if ICON_FONT.load(Ordering::Relaxed) {
            format!("{}  {text}", self.0)
        } else {
            text.to_string()
        }
    }
}

/// A terminal colour scheme: 16 ANSI colours, foreground, background, cursor, selection.
#[derive(Clone, Copy)]
pub struct Scheme {
    pub name: &'static str,
    pub dark: bool,
    pub ansi: [Color32; 16],
    pub fg: Color32,
    pub bg: Color32,
    pub cursor: Color32,
    pub selection: Color32,
}

const fn c(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const SCHEMES: [Scheme; 4] = [
    Scheme {
        name: "Forge Night",
        dark: true,
        ansi: [
            c(0x1c1f2b), c(0xff6b6b), c(0x5fd38d), c(0xf5c451), c(0x6aa8ff), c(0xc792ea), c(0x4fd6d0), c(0xc8ccda),
            c(0x5c6378), c(0xff8f8f), c(0x8ff0b4), c(0xffe08a), c(0x9cc5ff), c(0xdcb6ff), c(0x8bf0ea), c(0xffffff),
        ],
        fg: c(0xdfe2ec),
        bg: c(0x0d0f16),
        cursor: c(0x8b7cff),
        selection: c(0x3b338a),
    },
    Scheme {
        name: "Forge Day",
        dark: false,
        ansi: [
            c(0x1f2330), c(0xc8312b), c(0x1d8a46), c(0x9a6a00), c(0x2457c5), c(0x8a3fb8), c(0x0f7f86), c(0xd5d8e2),
            c(0x5f6578), c(0xe0453d), c(0x23a456), c(0xb88000), c(0x3a6fe0), c(0xa654d6), c(0x13979f), c(0xffffff),
        ],
        fg: c(0x1d2130),
        bg: c(0xfbfbfd),
        cursor: c(0x5b45e8),
        selection: c(0xd4ccff),
    },
    Scheme {
        name: "Solarized Dark",
        dark: true,
        ansi: [
            c(0x073642), c(0xdc322f), c(0x859900), c(0xb58900), c(0x268bd2), c(0xd33682), c(0x2aa198), c(0xeee8d5),
            c(0x586e75), c(0xcb4b16), c(0x93a1a1), c(0x839496), c(0x657b83), c(0x6c71c4), c(0x93a1a1), c(0xfdf6e3),
        ],
        fg: c(0x93a1a1),
        bg: c(0x002b36),
        cursor: c(0x93a1a1),
        selection: c(0x174652),
    },
    Scheme {
        name: "Solarized Light",
        dark: false,
        ansi: [
            c(0x073642), c(0xdc322f), c(0x859900), c(0xb58900), c(0x268bd2), c(0xd33682), c(0x2aa198), c(0xeee8d5),
            c(0x586e75), c(0xcb4b16), c(0x93a1a1), c(0x839496), c(0x657b83), c(0x6c71c4), c(0x93a1a1), c(0xfdf6e3),
        ],
        fg: c(0x586e75),
        bg: c(0xfdf6e3),
        cursor: c(0x586e75),
        selection: c(0xe6dfc8),
    },
];

pub fn scheme(name: &str, dark_ui: bool) -> Scheme {
    if name == "auto" {
        return if dark_ui { SCHEMES[0] } else { SCHEMES[1] };
    }
    SCHEMES.iter().copied().find(|s| s.name == name).unwrap_or(SCHEMES[0])
}

/// The xterm 256-colour palette for indexes 16..255.
pub fn xterm256(i: u8) -> Color32 {
    match i {
        16..=231 => {
            let i = i - 16;
            let lv = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color32::from_rgb(lv(i / 36), lv((i / 6) % 6), lv(i % 6))
        }
        232..=255 => {
            let g = 8 + (i - 232) * 10;
            Color32::from_rgb(g, g, g)
        }
        _ => Color32::GRAY,
    }
}
