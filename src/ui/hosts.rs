//! The Hosts page (cards grouped by group, search, tags, quick connect,
//! import) and the host editor.

use super::app::App;
use super::dialogs::Dialog;
use super::theme::{pal, semibold, Icon};
use super::widgets;
use crate::model::{AuthMethod, Host, Protocol, LABELS};
use eframe::egui::{self, vec2, Align, Color32, Layout, RichText, Sense, Stroke};
use zeroize::Zeroizing;

fn label_color(c: Option<u8>) -> Option<Color32> {
    c.map(|i| {
        let [r, g, b] = LABELS[i as usize % LABELS.len()].1;
        Color32::from_rgb(r, g, b)
    })
}

/// `user@host:port` or `ftp://…` typed into the search box, for quick connect.
fn quick_target(s: &str) -> Option<Host> {
    let s = s.trim();
    if let Some((scheme, rest)) = s.split_once("://") {
        let protocol = match scheme.to_ascii_lowercase().as_str() {
            "ssh" | "sftp" => Protocol::Ssh,
            "ftp" => Protocol::Ftp,
            "ftpes" => Protocol::FtpsExplicit,
            "ftps" => Protocol::FtpsImplicit,
            _ => return None,
        };
        let (at, dir) = rest.split_once('/').map_or((rest, String::new()), |(a, d)| (a, format!("/{d}")));
        // A password in an address would end up in the tab's name: it is asked for instead.
        let (user, host) = at.rsplit_once('@').unwrap_or(("", at));
        let user = user.split(':').next().unwrap_or("");
        let unescape = |s: &str| {
            let b = s.as_bytes();
            let mut out = Vec::new();
            let mut i = 0;
            while i < b.len() {
                match (b[i], s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())) {
                    (b'%', Some(v)) => {
                        out.push(v);
                        i += 3;
                    }
                    (c, _) => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            String::from_utf8_lossy(&out).into_owned()
        };
        let user = unescape(user);
        let dir = unescape(&dir);
        let (_, address, port) = crate::import::parse_destination(host);
        if address.is_empty() || address.contains(char::is_whitespace) {
            return None;
        }
        let given = host.rsplit_once(':').is_some_and(|(h, p)| p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']')));
        let mut h = Host { name: address.clone(), address, username: user, port: if given { port } else { protocol.default_port() }, protocol, ..Default::default() };
        h.files.anonymous = protocol.files_only() && h.username.is_empty();
        h.files.remote_dir = if dir == "/" { String::new() } else { dir };
        return Some(h);
    }
    let s = s.strip_prefix("ssh ").map(str::trim).unwrap_or(s);
    if s.is_empty() || s.contains(char::is_whitespace) || !(s.contains('@') || s.contains('.') || s.contains(':')) {
        return None;
    }
    let (user, host, port) = crate::import::parse_destination(s);
    if host.is_empty() {
        return None;
    }
    Some(Host { name: s.to_string(), address: host, username: user, port, ..Default::default() })
}

pub fn page(app: &mut App, ui: &mut egui::Ui) {
    let p = pal(ui);
    let mut import_ssh = false;
    let mut import_putty = false;
    let mut import_sites = false;
    widgets::page_header(ui, "Hosts", "Double-click a host to connect. Right-click it for its files.", |ui| {
        if widgets::primary_button(ui, &Icon::ADD.with("New host"), true).clicked() {
            app.editor = Some(Editor::new(app.tag_filter.clone()));
        }
        ui.menu_button(Icon::IMPORT.with("Import"), |ui| {
            ui.set_min_width(240.0);
            if ui.button("From an OpenSSH config file…").clicked() {
                import_ssh = true;
                ui.close();
            }
            if ui.button("From PuTTY saved sessions").clicked() {
                import_putty = true;
                ui.close();
            }
            if ui.button("From another file-transfer program (.xml, .ini)…").clicked() {
                import_sites = true;
                ui.close();
            }
            ui.separator();
            if ui.button("Restore an encrypted backup…").clicked() {
                app.dialog = Some(Dialog::BackupImport { path: None, password: Zeroizing::new(String::new()), error: None });
                ui.close();
            }
        });
    });
    if import_ssh {
        import_ssh_config(app);
    }
    if import_putty {
        import_from_putty(app);
    }
    if import_sites {
        choose_sites(app);
    }

    // Search and tag filter.
    ui.horizontal(|ui| {
        let r = ui.add(egui::TextEdit::singleline(&mut app.search).hint_text(widgets::hint_text(ui, "Search hosts, or type user@host or ftp://host to connect")).desired_width(420.0).margin(vec2(10.0, 7.0)));
        if app.focus_search {
            r.request_focus();
            app.focus_search = false;
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let matches: Vec<String> = app.store.hosts.iter().filter(|h| h.matches(&app.search)).map(|h| h.id.clone()).collect();
            if matches.len() == 1 {
                app.connect_id(&matches[0]);
                app.search.clear();
            } else if matches.is_empty() {
                if let Some(h) = quick_target(&app.search) {
                    app.connect(&h);
                    app.search.clear();
                }
            }
        }
        let tags = app.store.all_tags();
        for t in tags.iter().take(10) {
            let active = app.tag_filter.as_deref() == Some(t.as_str());
            if widgets::chip(ui, &format!("#{t}"), active, None).clicked() {
                app.tag_filter = if active { None } else { Some(t.clone()) };
            }
        }
    });
    ui.add_space(10.0);

    let q = app.search.clone();
    let tag = app.tag_filter.clone();
    let visible: Vec<Host> = app.store.hosts.iter().filter(|h| h.matches(&q) && tag.as_ref().is_none_or(|t| h.tags.contains(t))).cloned().collect();

    if app.store.hosts.is_empty() && quick_target(&q).is_none() {
        widgets::empty_state(ui, Icon::SERVER, "No hosts yet", "Add your first server, or import them from an OpenSSH config file or PuTTY.");
        ui.vertical_centered(|ui| {
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - 420.0).max(0.0) / 2.0);
                if widgets::primary_button(ui, &Icon::ADD.with("New host"), true).clicked() {
                    app.editor = Some(Editor::new(None));
                }
                if widgets::button(ui, "Import from ~/.ssh/config").clicked() {
                    import_ssh_config(app);
                }
                if widgets::button(ui, "Import from PuTTY").clicked() {
                    import_from_putty(app);
                }
            });
        });
        return;
    }

    if visible.is_empty() {
        if let Some(h) = quick_target(&q) {
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(Icon::TERMINAL.glyph()).size(20.0).color(p.accent));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(format!("Connect to {}", h.target())).font(semibold(15.0)));
                        widgets::small(ui, "Not saved. You will be asked for the password.");
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, "Save as host…").clicked() {
                            let mut e = Editor::new(None);
                            e.host = Host { name: h.address.clone(), ..h.clone() };
                            app.editor = Some(e);
                        }
                        if widgets::primary_button(ui, "Connect", true).clicked() {
                            app.connect(&h);
                            app.search.clear();
                        }
                    });
                });
            });
        } else {
            widgets::empty_state(ui, Icon::SEARCH, "No matching hosts", "Try another word, or clear the tag filter.");
        }
        return;
    }

    let mut action: Option<(String, &'static str)> = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        // Recently used, when not searching.
        if q.is_empty() && tag.is_none() {
            let mut recent: Vec<&Host> = visible.iter().filter(|h| h.last_used > 0).collect();
            recent.sort_by_key(|h| std::cmp::Reverse(h.last_used));
            recent.truncate(4);
            if recent.len() >= 2 && visible.len() > 6 {
                widgets::section(ui, "Recent");
                grid(app, ui, &recent.into_iter().cloned().collect::<Vec<_>>(), &mut action, "recent");
                ui.add_space(10.0);
            }
        }
        let mut groups = app.store.all_groups();
        groups.push(String::new());
        for g in groups {
            let hosts: Vec<Host> = visible.iter().filter(|h| h.group == g).cloned().collect();
            if hosts.is_empty() {
                continue;
            }
            let title = if g.is_empty() { "Ungrouped".to_string() } else { g.clone() };
            let collapsed = app.collapsed.contains(&g);
            let r = ui.horizontal(|ui| {
                let arrow = if collapsed { Icon::CHEVRON_RIGHT } else { Icon::CHEVRON_DOWN };
                ui.label(RichText::new(arrow.glyph()).size(10.0).color(p.faint));
                ui.label(RichText::new(title.to_uppercase()).font(semibold(12.0)).color(p.faint));
                ui.label(RichText::new(format!("{}", hosts.len())).size(12.0).color(p.faint));
            });
            if r.response.interact(Sense::click()).clicked() {
                if collapsed {
                    app.collapsed.remove(&g);
                } else {
                    app.collapsed.insert(g.clone());
                }
            }
            if !collapsed {
                grid(app, ui, &hosts, &mut action, &g);
            }
            ui.add_space(10.0);
        }
    });

    if let Some((id, what)) = action {
        let Some(h) = app.store.host(&id).cloned() else { return };
        match what {
            "connect" => app.connect(&h),
            "sftp" => app.open_files(&h),
            "both" => {
                app.connect(&h);
                if let Some(t) = app.active.and_then(|a| app.tabs.get_mut(a)) {
                    t.want_files = true;
                }
            }
            "split" => {
                if let Some(a) = app.tabs.iter().rposition(|t| t.panes.len() == 1) {
                    app.split(a, Some(h));
                    app.active = Some(a);
                } else {
                    app.connect(&h);
                }
            }
            "edit" => app.editor = Some(Editor::edit(h)),
            "duplicate" => {
                let mut copy = h.clone();
                copy.id = crate::model::new_id();
                copy.name = format!("{} (copy)", h.display_name());
                copy.last_used = 0;
                app.editor = Some(Editor { is_new: true, ..Editor::edit(copy) });
            }
            "copy" => {
                ui.ctx().copy_text(h.target());
                app.toast(ui.ctx(), "Address copied", false);
            }
            "delete" => app.dialog = Some(Dialog::DeleteHost(h.id.clone())),
            _ => {}
        }
    }
}

fn grid(app: &App, ui: &mut egui::Ui, hosts: &[Host], action: &mut Option<(String, &'static str)>, salt: &str) {
    let p = pal(ui);
    let card_w = 272.0;
    let gap = 12.0;
    let cols = (((ui.available_width() + gap) / (card_w + gap)).floor() as usize).max(1);
    let w = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
    for row in hosts.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for h in row {
                let (rect, resp) = ui.allocate_exact_size(vec2(w, 78.0), Sense::click());
                let resp = resp.on_hover_text(if app.settings.privacy { "Double-click to connect".to_string() } else { format!("{}\nDouble-click to connect", h.target()) });
                let painter = ui.painter_at(rect);
                let hovered = resp.hovered();
                painter.rect(rect, 12.0, if hovered { p.hover } else { p.card }, Stroke::new(1.0_f32, if hovered { p.accent.gamma_multiply(0.6) } else { p.border }), egui::StrokeKind::Inside);
                let color = label_color(h.color).unwrap_or(p.accent);
                // Avatar
                let av = egui::Rect::from_min_size(rect.left_top() + vec2(14.0, 17.0), vec2(44.0, 44.0));
                painter.rect_filled(av, 11.0, color.gamma_multiply(if p.dark { 0.22 } else { 0.16 }));
                let initial = h.display_name().chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
                painter.text(av.center(), egui::Align2::CENTER_CENTER, initial, semibold(19.0), color);
                let tx = av.right() + 12.0;
                let maxw = rect.right() - tx - 12.0;
                let name = painter.layout(h.display_name(), semibold(15.0), p.text, maxw);
                painter.galley(egui::pos2(tx, rect.top() + 14.0), name, p.text);
                if h.protocol.files_only() {
                    // Plain FTP is marked wherever the host appears.
                    let plain = h.protocol == Protocol::Ftp;
                    let g = painter.layout_no_wrap(if plain { "FTP, not encrypted" } else { "FTPS" }.to_string(), egui::FontId::proportional(11.0), if plain { p.warn } else { p.muted });
                    painter.galley(egui::pos2(rect.right() - g.size().x - 24.0, rect.top() + 8.0), g, p.muted);
                }
                let sub = if app.settings.privacy {
                    "••••••".to_string()
                } else {
                    h.target()
                };
                let auth = match h.auth {
                    _ if h.protocol.files_only() => "",
                    AuthMethod::Password => "",
                    AuthMethod::Key => " · key",
                    AuthMethod::Agent => " · agent",
                };
                let jump = if h.jump.is_some() && !h.protocol.files_only() { " · via jump" } else { "" };
                let sub_g = painter.layout_no_wrap(format!("{sub}{auth}{jump}"), egui::FontId::proportional(12.5), p.muted);
                painter.with_clip_rect(egui::Rect::from_min_max(egui::pos2(tx, rect.top()), egui::pos2(rect.right() - 10.0, rect.bottom()))).galley(egui::pos2(tx, rect.top() + 35.0), sub_g, p.muted);
                let mut x = tx;
                for t in h.tags.iter().take(3) {
                    let g = painter.layout_no_wrap(t.clone(), egui::FontId::proportional(11.0), p.muted);
                    let tw = g.size().x + 12.0;
                    if x + tw > rect.right() - 10.0 {
                        break;
                    }
                    let tr = egui::Rect::from_min_size(egui::pos2(x, rect.top() + 54.0), vec2(tw, 16.0));
                    painter.rect_filled(tr, 8.0, p.hover.lerp_to_gamma(p.border, 0.5));
                    painter.galley(tr.min + vec2(6.0, 1.0), g, p.muted);
                    x += tw + 5.0;
                }
                let live = app.tabs.iter().flat_map(|t| t.panes.iter()).any(|pn| pn.host.id == h.id && pn.live()) || app.tabs.iter().filter_map(|t| t.files.as_ref()).any(|f| f.host.id == h.id && f.link == super::files::Link::Ready);
                if live {
                    painter.circle_filled(egui::pos2(rect.right() - 14.0, rect.top() + 14.0), 4.5, p.ok);
                }
                if resp.double_clicked() {
                    *action = Some((h.id.clone(), "connect"));
                }
                resp.context_menu(|ui| {
                    ui.set_min_width(190.0);
                    for (label, act) in [("Connect", "connect"), ("Connect in split view", "split"), ("Open files", "sftp"), ("Terminal and files side by side", "both")] {
                        if h.protocol.files_only() && act != "sftp" {
                            continue;
                        }
                        if ui.button(label).clicked() {
                            *action = Some((h.id.clone(), act));
                            ui.close();
                        }
                    }
                    ui.separator();
                    for (label, act) in [("Edit…", "edit"), ("Duplicate…", "duplicate"), ("Copy user@address", "copy")] {
                        if ui.button(label).clicked() {
                            *action = Some((h.id.clone(), act));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button(RichText::new("Delete…").color(p.danger)).clicked() {
                        *action = Some((h.id.clone(), "delete"));
                        ui.close();
                    }
                });
                let _ = salt;
            }
        });
        ui.add_space(gap - 8.0);
    }
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

fn import_ssh_config(app: &mut App) {
    if app.demo {
        app.dialog = Some(Dialog::Info("Import is turned off in the demo.".into()));
        return;
    }
    let mut dlg = rfd::FileDialog::new().set_title("Choose an OpenSSH config file");
    if let Some(home) = crate::paths::home_dir() {
        dlg = dlg.set_directory(home.join(".ssh")).set_file_name("config");
    }
    let Some(path) = dlg.pick_file() else { return };
    // Lossy: a comment saved in an old code page must not stop the import.
    match std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()) {
        Ok(text) => {
            let home = crate::paths::home_dir();
            let list = crate::import::parse_ssh_config(&text, home.as_deref());
            if list.is_empty() {
                app.dialog = Some(Dialog::Info("No hosts were found in that file. Only `Host` entries without wildcards are imported.".into()));
            } else {
                app.dialog = Some(Dialog::ImportReview { source: "OpenSSH config".into(), checked: vec![true; list.len()], items: list });
            }
        }
        Err(e) => app.dialog = Some(Dialog::Info(format!("Could not read the file: {e}"))),
    }
}

fn import_from_putty(app: &mut App) {
    if app.demo {
        app.dialog = Some(Dialog::Info("Import is turned off in the demo.".into()));
        return;
    }
    match crate::import::read_putty_registry() {
        Ok(sessions) => {
            let list = crate::import::parse_putty(&sessions);
            if list.is_empty() {
                app.dialog = Some(Dialog::Info("PuTTY has no saved SSH sessions for this Windows user.".into()));
            } else {
                app.dialog = Some(Dialog::ImportReview { source: "PuTTY".into(), checked: vec![true; list.len()], items: list });
            }
        }
        Err(e) => app.dialog = Some(Dialog::Info(e)),
    }
}

fn choose_sites(app: &mut App) {
    if app.demo {
        app.dialog = Some(Dialog::Info("Import is turned off in the demo.".into()));
        return;
    }
    let Some(path) = rfd::FileDialog::new().set_title("Choose an exported site list").add_filter("Site lists", &["xml", "ini"]).add_filter("All files", &["*"]).pick_file() else { return };
    app.dialog = Some(match crate::files::sites::read(&path) {
        Ok(s) => Dialog::SitesReview { checked: vec![true; s.sites.len()], sites: s.sites, skipped: s.skipped, passwords: false },
        Err(e) => Dialog::Info(e),
    });
}

/// Adds the ticked sites. Those already saved are left as they are.
pub fn add_sites(app: &mut App, sites: &[crate::files::sites::Site], checked: &[bool], passwords: bool) -> String {
    let (mut new, mut known) = (0, 0);
    for (s, _) in sites.iter().zip(checked).filter(|x| *x.1) {
        if app.store.hosts.iter().any(|h| s.is_host(h)) {
            known += 1;
            continue;
        }
        let mut h = Host { name: s.name.clone(), group: s.group.clone(), address: s.address.clone(), port: s.port, username: s.username.clone(), protocol: s.protocol, ..Default::default() };
        h.files.anonymous = s.anonymous;
        h.files.remote_dir = s.remote_dir.clone();
        h.files.local_dir = s.local_dir.clone();
        if let (true, Some(pw), Some(v)) = (passwords, &s.password, &mut app.vault) {
            v.data.passwords.insert(h.id.clone(), pw.to_string());
        }
        if !h.group.is_empty() && !app.store.groups.contains(&h.group) {
            app.store.groups.push(h.group.clone());
        }
        app.store.hosts.push(h);
        new += 1;
    }
    app.store.hosts.sort_by_key(|h| h.display_name().to_lowercase());
    app.save_store();
    if passwords {
        app.save_vault();
    }
    format!("{new} site(s) added{}", if known > 0 { format!(", {known} already saved") } else { String::new() })
}

// ---------------------------------------------------------------------------
// Editor
// ---------------------------------------------------------------------------

pub struct Editor {
    pub host: Host,
    pub is_new: bool,
    pub password: Zeroizing<String>,
    pub password_touched: bool,
    pub forget_password: bool,
    pub tags_text: String,
    pub error: Option<String>,
}

impl Editor {
    pub fn new(tag: Option<String>) -> Editor {
        let tags_text = tag.clone().unwrap_or_default();
        let host = Host { tags: tag.into_iter().collect(), ..Default::default() };
        Editor { host, is_new: true, password: Zeroizing::new(String::new()), password_touched: false, forget_password: false, tags_text, error: None }
    }
    pub fn edit(host: Host) -> Editor {
        let tags_text = host.tags.join(", ");
        Editor { host, is_new: false, password: Zeroizing::new(String::new()), password_touched: false, forget_password: false, tags_text, error: None }
    }
}

pub fn editor(app: &mut App, ctx: &egui::Context) {
    let Some(mut ed) = app.editor.take() else { return };
    let p = super::theme::pal_ctx(ctx);
    let has_saved_pw = app.vault_data().is_some_and(|d| d.passwords.contains_key(&ed.host.id));
    let keys: Vec<(String, String)> = app.vault_data().map(|d| d.keys.iter().map(|k| (k.id.clone(), format!("{}  ({})", k.name, k.algorithm))).collect()).unwrap_or_default();
    let others: Vec<(String, String)> = app.store.hosts.iter().filter(|h| h.id != ed.host.id && !h.protocol.files_only()).map(|h| (h.id.clone(), h.display_name())).collect();
    let groups = app.store.all_groups();
    let mut close = false;
    let mut save = false;
    let mut save_connect = false;
    let mut delete = false;
    let esc = widgets::modal(ctx, "host-editor", 560.0, |ui| {
        widgets::modal_title(ui, if ed.is_new { "New host" } else { "Edit host" });
        egui::ScrollArea::vertical().max_height(ctx.screen_rect().height() - 220.0).show(ui, |ui| {
            let h = &mut ed.host;
            widgets::section(ui, "Server");
            widgets::label_row(ui, "Protocol", |ui| {
                let was = h.protocol;
                egui::ComboBox::from_id_salt("protocol").selected_text(h.protocol.label()).width(300.0).show_ui(ui, |ui| {
                    for x in Protocol::ALL {
                        ui.selectable_value(&mut h.protocol, x, x.label());
                    }
                });
                if h.protocol != was && h.port == was.default_port() {
                    h.port = h.protocol.default_port();
                }
            });
            if h.protocol == Protocol::Ftp {
                widgets::note(ui, Icon::WARNING, p.warn, "Plain FTP is not encrypted: anyone on the way can read the password and the files. Choose FTPS or SFTP if the server offers it.");
            }
            let ftp = h.protocol.files_only();
            widgets::label_row(ui, "Name", |ui| {
                widgets::text_field(ui, &mut h.name, "web-01", 360.0);
            });
            widgets::label_row(ui, "Address", |ui| {
                widgets::text_field(ui, &mut h.address, "example.com or 203.0.113.10", 260.0);
                ui.label("Port");
                ui.add(egui::DragValue::new(&mut h.port).range(1..=65535));
            });
            widgets::label_row(ui, "Username", |ui| {
                widgets::text_field(ui, &mut h.username, "root", 360.0);
            });
            ui.add_space(4.0);
            widgets::section(ui, "Sign-in");
            if ftp {
                widgets::label_row(ui, "", |ui| {
                    crate::ui::widgets::check(ui, &mut h.files.anonymous, "Anonymous (no user name or password)");
                });
                h.auth = AuthMethod::Password;
            } else {
                widgets::label_row(ui, "Method", |ui| {
                for m in [AuthMethod::Password, AuthMethod::Key, AuthMethod::Agent] {
                    let label = match m {
                        AuthMethod::Password => "Password",
                        AuthMethod::Key => "Key",
                        AuthMethod::Agent => "SSH agent",
                    };
                    ui.radio_value(&mut h.auth, m, label);
                }
            });
            }
            match h.auth {
                AuthMethod::Password if ftp && h.files.anonymous => {}
                AuthMethod::Password => {
                    widgets::label_row(ui, "Password", |ui| {
                        let hint = if has_saved_pw && !ed.forget_password { "saved in the keychain (type to change)" } else { "leave empty to be asked each time" };
                        if widgets::password_field(ui, &mut ed.password, hint, 300.0).changed() {
                            ed.password_touched = true;
                            ed.forget_password = false;
                        }
                        if has_saved_pw && ui.small_button("Forget").on_hover_text("Remove the saved password").clicked() {
                            ed.forget_password = true;
                            ed.password = Zeroizing::new(String::new());
                        }
                    });
                }
                AuthMethod::Key => {
                    widgets::label_row(ui, "Key", |ui| {
                        let current = h.key_id.as_ref().and_then(|id| keys.iter().find(|(k, _)| k == id)).map(|(_, n)| n.clone()).unwrap_or_else(|| "Choose a key…".into());
                        egui::ComboBox::from_id_salt("key").selected_text(current).width(300.0).show_ui(ui, |ui| {
                            for (id, name) in &keys {
                                ui.selectable_value(&mut h.key_id, Some(id.clone()), name);
                            }
                        });
                    });
                    if keys.is_empty() {
                        widgets::note(ui, Icon::INFO, p.info, "The keychain has no keys yet. Generate or import one on the Keychain page, then pick it here.");
                    }
                }
                AuthMethod::Agent => {
                    widgets::note(ui, Icon::INFO, p.info, "Uses the keys held by Pageant or the Windows \"OpenSSH Authentication Agent\" service. HostForge never sees the private keys.");
                }
            }
            ui.add_space(4.0);
            widgets::section(ui, "Organise");
            widgets::label_row(ui, "Group", |ui| {
                widgets::text_field(ui, &mut h.group, "Production", 220.0);
                egui::ComboBox::from_id_salt("groups").selected_text("Pick").width(100.0).show_ui(ui, |ui| {
                    for g in &groups {
                        if ui.selectable_label(h.group == *g, g).clicked() {
                            h.group = g.clone();
                        }
                    }
                });
            });
            widgets::label_row(ui, "Tags", |ui| {
                widgets::text_field(ui, &mut ed.tags_text, "prod, web (comma separated)", 360.0);
            });
            widgets::label_row(ui, "Colour", |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                ui.painter().circle_stroke(r.center(), 9.0, Stroke::new(if h.color.is_none() { 2.0_f32 } else { 1.0 }, if h.color.is_none() { p.text } else { p.faint }));
                if resp.on_hover_text("No colour").clicked() {
                    h.color = None;
                }
                for (i, (name, rgb)) in LABELS.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                    ui.painter().circle_filled(r.center(), 9.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                    if h.color == Some(i as u8) {
                        ui.painter().circle_stroke(r.center(), 11.0, Stroke::new(2.0_f32, p.text));
                    }
                    if resp.on_hover_text(*name).clicked() {
                        h.color = Some(i as u8);
                    }
                }
            });
            ui.add_space(4.0);
            widgets::section(ui, "Files");
            widgets::label_row(ui, "Server folder", |ui| {
                widgets::text_field(ui, &mut h.files.remote_dir, "empty: where you were last time", 360.0);
            });
            widgets::label_row(ui, "Folder on this PC", |ui| {
                widgets::text_field(ui, &mut h.files.local_dir, "empty: where you were last time", 270.0);
                if widgets::button(ui, "Choose…").clicked() && !app.demo {
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        h.files.local_dir = d.display().to_string();
                    }
                }
            });
            widgets::label_row(ui, "Transfers at once", |ui| {
                ui.add(egui::DragValue::new(&mut h.files.transfers).range(0..=16));
                widgets::small(ui, "0 uses the number from Settings");
            });
            if ftp {
                widgets::label_row(ui, "File names", |ui| {
                    let cur = crate::files::encoding::CHOICES.iter().find(|c| c.0 == h.files.encoding).map_or("Automatic", |c| c.1);
                    egui::ComboBox::from_id_salt("encoding").selected_text(cur).width(300.0).show_ui(ui, |ui| {
                        for (id, name) in crate::files::encoding::CHOICES {
                            ui.selectable_value(&mut h.files.encoding, id.to_string(), name);
                        }
                    });
                });
                widgets::label_row(ui, "Data connection", |ui| {
                    crate::ui::widgets::check(ui, &mut h.files.active, "Active mode (only if the normal, passive mode fails)");
                });
            }
            ui.add_space(4.0);
            widgets::section(ui, "Advanced");
            if !ftp {
            widgets::label_row(ui, "Jump host", |ui| {
                let current = h.jump.as_ref().and_then(|id| others.iter().find(|(k, _)| k == id)).map(|(_, n)| n.clone()).unwrap_or_else(|| "None (connect directly)".into());
                egui::ComboBox::from_id_salt("jump").selected_text(current).width(300.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut h.jump, None, "None (connect directly)");
                    for (id, name) in &others {
                        ui.selectable_value(&mut h.jump, Some(id.clone()), name);
                    }
                });
            });
            }
            widgets::label_row(ui, "Keep-alive", |ui| {
                ui.add(egui::DragValue::new(&mut h.keepalive).range(0..=3600).suffix(" s"));
                widgets::small(ui, "0 turns it off");
            });
            if !ftp {
            widgets::label_row(ui, "History", |ui| {
                crate::ui::widgets::check(ui, &mut h.history, "Record the commands typed in this host's tabs");
            });
            widgets::label_row(ui, "Startup command", |ui| {
                widgets::text_field(ui, &mut h.startup_command, "e.g. cd /var/www && ls", 360.0);
            });
            }
            widgets::label_row(ui, "Notes", |ui| {
                ui.add(egui::TextEdit::multiline(&mut h.notes).desired_rows(2).desired_width(360.0));
            });
        });
        if let Some(e) = &ed.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if !ed.is_new && widgets::danger_button(ui, "Delete", true).clicked() {
                delete = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary_button(ui, "Save and connect", true).clicked() {
                    save_connect = true;
                }
                if widgets::button(ui, "Save").clicked() {
                    save = true;
                }
                if widgets::button(ui, "Cancel").clicked() {
                    close = true;
                }
            });
        });
    });
    if esc || close {
        return;
    }
    if delete {
        app.dialog = Some(Dialog::DeleteHost(ed.host.id.clone()));
        return;
    }
    if save || save_connect {
        let h = &mut ed.host;
        h.address = h.address.trim().to_string();
        h.username = h.username.trim().to_string();
        h.group = h.group.trim().to_string();
        h.tags = ed.tags_text.split(',').map(|t| t.trim().trim_start_matches('#').to_string()).filter(|t| !t.is_empty()).collect();
        if h.protocol.files_only() {
            h.jump = None;
            h.key_id = None;
        } else {
            h.files.anonymous = false;
        }
        if h.address.is_empty() {
            ed.error = Some("Fill in the address.".into());
            app.editor = Some(ed);
            return;
        }
        if h.auth == AuthMethod::Key && h.key_id.is_none() {
            ed.error = Some("Choose a key, or pick another sign-in method.".into());
            app.editor = Some(ed);
            return;
        }
        if let Some(v) = &mut app.vault {
            if ed.forget_password || h.auth != AuthMethod::Password || h.files.anonymous {
                v.data.passwords.remove(&h.id);
            }
            if ed.password_touched && !ed.password.is_empty() && h.auth == AuthMethod::Password {
                v.data.passwords.insert(h.id.clone(), ed.password.to_string());
            }
        }
        let host = h.clone();
        match app.store.host_mut(&host.id) {
            Some(x) => *x = host.clone(),
            None => app.store.hosts.push(host.clone()),
        }
        if !host.group.is_empty() && !app.store.groups.contains(&host.group) {
            app.store.groups.push(host.group.clone());
        }
        app.store.hosts.sort_by_key(|h| h.display_name().to_lowercase());
        app.save_store();
        app.save_vault();
        if save_connect {
            app.connect(&host);
        }
        return;
    }
    app.editor = Some(ed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_addresses() {
        let q = |s: &str| {
            let h = quick_target(s)?;
            Some((h.protocol, h.address, h.port, h.username, h.files.anonymous, h.files.remote_dir))
        };
        let t = |p, a: &str, port, u: &str, anon, d: &str| Some((p, a.to_string(), port, u.to_string(), anon, d.to_string()));
        assert_eq!(q("ops@203.0.113.7:2222"), t(Protocol::Ssh, "203.0.113.7", 2222, "ops", false, ""));
        assert_eq!(q("sftp://ops@example.test/srv/www"), t(Protocol::Ssh, "example.test", 22, "ops", false, "/srv/www"));
        assert_eq!(q("ftp://example.test"), t(Protocol::Ftp, "example.test", 21, "", true, ""));
        assert_eq!(q("FTP://example.test:2121/"), t(Protocol::Ftp, "example.test", 2121, "", true, ""));
        assert_eq!(q("ftps://me@[2001:db8::1]/a%20b/%D8%B3"), t(Protocol::FtpsImplicit, "2001:db8::1", 990, "me", false, "/a b/س"));
        assert_eq!(q("ftpes://a%40b@example.test:990"), t(Protocol::FtpsExplicit, "example.test", 990, "a@b", false, ""));
        // A percent sign that means nothing stays, and never cuts a letter in half.
        assert_eq!(q("ftp://u@h.test/%zz%سڵاو%"), t(Protocol::Ftp, "h.test", 21, "u", false, "/%zz%سڵاو%"));
        for bad in ["http://example.test", "ftp://", "ftp://a b/", "just words"] {
            assert_eq!(q(bad), None, "{bad}");
        }
        // A password in the address is dropped, not shown.
        let h = quick_target("ftp://me:S3cret@example.test/x").unwrap();
        assert!(!format!("{h:?}").contains("S3cret") && h.username == "me");
    }
}
