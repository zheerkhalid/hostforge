//! Keychain, Snippets, Port forwarding, Known hosts and Settings pages.

use super::app::App;
use super::dialogs::Dialog;
use super::theme::{self, pal, semibold, Icon};
use super::widgets;
use crate::model::{Forward, ForwardKind, ThemeChoice};
use crate::ssh::FwdState;
use eframe::egui::{self, vec2, Align, Frame, Layout, Margin, RichText, Stroke};
use zeroize::Zeroizing;

#[derive(Default)]
pub struct SnippetState {
    pub selected: Option<String>,
    pub name: String,
    pub body: String,
}

fn date(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn keychain(app: &mut App, ui: &mut egui::Ui) {
    let p = pal(ui);
    widgets::page_header(ui, "Keychain", "SSH keys and saved passwords, encrypted on this PC.", |ui| {
        if widgets::primary_button(ui, &Icon::ADD.with("Generate key"), true).clicked() {
            app.dialog = Some(Dialog::KeyGen { name: "my-key".into(), kind: crate::keys::KeyKind::Ed25519, passphrase: Zeroizing::new(String::new()), comment: "hostforge".into(), error: None });
        }
        if widgets::button(ui, &Icon::IMPORT.with("Import key file…")).clicked() && !app.demo {
            if let Some(path) = rfd::FileDialog::new().set_title("Choose a private key file").pick_file() {
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "imported".into());
                        app.dialog = Some(Dialog::KeyImport { name, text: Zeroizing::new(text), passphrase: Zeroizing::new(String::new()), needs_passphrase: false, remember: true, error: None });
                    }
                    Err(e) => app.dialog = Some(Dialog::Info(format!("Could not read the file: {e}"))),
                }
            }
        }
    });
    let master = app.vault.as_ref().is_some_and(|v| v.has_master_password());
    widgets::note(
        ui,
        Icon::SHIELD,
        if master { p.ok } else { p.info },
        if master {
            "Protected by your master password (Argon2id + XChaCha20-Poly1305). Nothing can be read until it is typed."
        } else {
            "Encrypted with Windows (DPAPI) for your Windows account. Add a master password in Settings for a second lock."
        },
    );
    ui.add_space(10.0);
    let keys = app.vault_data().map(|d| d.keys.clone()).unwrap_or_default();
    let mut delete = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        widgets::section(ui, &format!("Keys ({})", keys.len()));
        if keys.is_empty() {
            widgets::empty_state(ui, Icon::KEY, "No keys yet", "Generate an Ed25519 key (recommended) or import an existing private key.");
        }
        for k in &keys {
            let used = app.store.hosts.iter().filter(|h| h.key_id.as_deref() == Some(k.id.as_str())).count();
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(Icon::KEY.glyph()).size(22.0).color(p.accent));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&k.name).font(semibold(15.0)));
                            widgets::tag(ui, &k.algorithm);
                            if k.encrypted {
                                widgets::tag(ui, if k.passphrase.is_some() { "passphrase saved" } else { "passphrase" });
                            }
                        });
                        ui.label(RichText::new(&k.fingerprint).monospace().size(12.0).color(p.muted));
                        widgets::small(ui, &format!("Added {} · used by {used} host(s)", date(k.created)));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.menu_button(Icon::MORE.glyph().to_string() + " ", |ui| {
                            if ui.button("Export private key…").clicked() {
                                app.dialog = Some(Dialog::KeyExport { id: k.id.clone(), passphrase: Zeroizing::new(String::new()), error: None });
                                ui.close();
                            }
                            if k.passphrase.is_some() && ui.button("Forget saved passphrase").clicked() {
                                if let Some(e) = app.vault.as_mut().and_then(|v| v.data.keys.iter_mut().find(|x| x.id == k.id)) {
                                    e.passphrase = None;
                                }
                                app.save_vault();
                                ui.close();
                            }
                            ui.separator();
                            if ui.button(RichText::new("Delete…").color(p.danger)).clicked() {
                                delete = Some((k.id.clone(), k.name.clone(), used));
                                ui.close();
                            }
                        });
                        if widgets::button(ui, &Icon::EYE.with("Public key")).clicked() {
                            app.dialog = Some(Dialog::ShowPublic(k.name.clone(), k.public.clone()));
                        }
                        if widgets::button(ui, &Icon::COPY.with("Copy public key")).clicked() {
                            ui.ctx().copy_text(k.public.clone());
                            app.toast(ui.ctx(), "Public key copied. Add it to ~/.ssh/authorized_keys on the server.", false);
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
        ui.add_space(10.0);
        let saved = app.vault_data().map(|d| d.passwords.len()).unwrap_or(0);
        widgets::section(ui, "Saved passwords");
        widgets::card(ui, |ui| {
            widgets::setting_row(ui, &format!("{saved} host password(s) saved"), "Passwords are saved only when you tick \"Save in keychain\" and only after they worked. Edit a host to change or forget its password.", |ui| {
                if widgets::button_enabled(ui, "Forget all…", saved > 0).clicked() {
                    app.dialog = Some(Dialog::ForgetPasswords);
                }
            });
        });
    });
    if let Some((id, name, used)) = delete {
        app.dialog = Some(Dialog::DeleteKey { id, name, used });
    }
}

pub fn snippets(app: &mut App, ui: &mut egui::Ui) {
    let p = pal(ui);
    widgets::page_header(ui, "Snippets", "Commands you use often. Run them from the side panel of any tab, in one tab or in all of them.", |ui| {
        if widgets::primary_button(ui, &Icon::ADD.with("New snippet"), true).clicked() {
            app.snippets = SnippetState { selected: Some(String::new()), name: "New snippet".into(), body: String::new() };
        }
    });
    let list = app.vault_data().map(|d| d.snippets.clone()).unwrap_or_default();
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(280.0, ui.available_height()), Layout::top_down_justified(Align::Min), |ui| {
            ui.set_width(280.0);
            if list.is_empty() {
                widgets::small(ui, "No snippets yet.");
            }
            for s in &list {
                let sel = app.snippets.selected.as_deref() == Some(s.id.as_str());
                if ui.add(egui::Button::selectable(sel, RichText::new(&s.name).size(14.5)).min_size(vec2(270.0, 32.0))).clicked() {
                    app.snippets = SnippetState { selected: Some(s.id.clone()), name: s.name.clone(), body: s.body.clone() };
                }
            }
        });
        ui.separator();
        ui.vertical(|ui| {
            let Some(sel) = app.snippets.selected.clone() else {
                widgets::empty_state(ui, Icon::CODE, "Pick a snippet", "Or make a new one. Snippets can have several lines; each line is run in turn.");
                return;
            };
            widgets::label_row(ui, "Name", |ui| {
                widgets::text_field(ui, &mut app.snippets.name, "Restart app", 360.0);
            });
            ui.label(RichText::new("Commands").color(p.muted));
            ui.add(egui::TextEdit::multiline(&mut app.snippets.body).code_editor().desired_rows(10).desired_width(f32::INFINITY));
            widgets::small(ui, "Stored encrypted in the keychain, so passwords in snippets stay protected.");
            ui.horizontal(|ui| {
                if widgets::primary_button(ui, &Icon::SAVE.with("Save"), !app.snippets.name.trim().is_empty()).clicked() {
                    let st = &app.snippets;
                    if let Some(v) = &mut app.vault {
                        let id = if sel.is_empty() { crate::model::new_id() } else { sel.clone() };
                        let s = crate::vault::Snippet { id: id.clone(), name: st.name.trim().into(), body: st.body.clone() };
                        match v.data.snippets.iter_mut().find(|x| x.id == id) {
                            Some(x) => *x = s,
                            None => v.data.snippets.push(s),
                        }
                        app.snippets.selected = Some(id);
                    }
                    app.save_vault();
                    app.toast(ui.ctx(), "Snippet saved", false);
                }
                if !sel.is_empty() && widgets::danger_button(ui, "Delete", true).clicked() {
                    if let Some(v) = &mut app.vault {
                        v.data.snippets.retain(|x| x.id != sel);
                    }
                    app.snippets = SnippetState::default();
                    app.save_vault();
                }
            });
        });
    });
}

pub fn forwarding(app: &mut App, ui: &mut egui::Ui) {
    let p = pal(ui);
    widgets::page_header(ui, "Port forwarding", "Reach services through your servers (local), expose a port of this PC on a server (remote), or send a browser through a server (dynamic, SOCKS5).", |ui| {
        if widgets::primary_button(ui, &Icon::ADD.with("New rule"), app.store.hosts.iter().any(|h| !h.protocol.files_only())).clicked() {
            let host_id = app.store.hosts.iter().find(|h| !h.protocol.files_only()).map(|h| h.id.clone()).unwrap_or_default();
            app.dialog = Some(Dialog::ForwardEdit(Forward { host_id, ..Default::default() }, true));
        }
    });
    let rules = app.store.forwards.clone();
    if rules.is_empty() {
        widgets::empty_state(ui, Icon::NETWORK, "No forwarding rules", "Example: local 127.0.0.1:15432 → 127.0.0.1:5432 reaches a database that only listens on the server.");
        return;
    }
    let mut start = None;
    let mut stop = None;
    let mut edit = None;
    let mut delete = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for r in &rules {
            let host = app.store.host(&r.host_id).map(|h| h.display_name()).unwrap_or_else(|| "(missing host)".into());
            let running = app.forwards.get(&r.id);
            // The same rule may run with a terminal tab instead.
            let in_tab = app.tabs.iter().flat_map(|t| &t.panes).flat_map(|pn| &pn.forwards).find(|f| f.rule_id == r.id);
            let from_tab = running.is_none() && in_tab.is_some();
            let running = running.or(in_tab);
            let state = running.map(|f| f.state());
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    let (color, text) = match &state {
                        Some(FwdState::Running(s)) => (p.ok, s.clone()),
                        Some(FwdState::Starting(s)) => (p.warn, s.clone()),
                        Some(FwdState::Failed(e)) => (p.danger, e.clone()),
                        _ => (p.faint, "Stopped".into()),
                    };
                    let text = if from_tab { format!("{text} (with the host's terminal tab)") } else { text };
                    widgets::dot(ui, color, 10.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(if r.name.is_empty() { "Unnamed rule" } else { &r.name }).font(semibold(15.0)));
                            widgets::tag(ui, match r.kind {
                                ForwardKind::Local => "local (-L)",
                                ForwardKind::Remote => "remote (-R)",
                                ForwardKind::Dynamic => "dynamic (-D)",
                            });
                            widgets::tag(ui, &host);
                            if r.with_terminal {
                                widgets::tag(ui, "with terminal");
                            }
                        });
                        ui.label(RichText::new(r.describe()).monospace().size(12.5).color(p.muted));
                        let extra = running.map(|f| format!(" · {} open, {} total", f.active.load(std::sync::atomic::Ordering::Relaxed), f.total.load(std::sync::atomic::Ordering::Relaxed))).unwrap_or_default();
                        ui.add(egui::Label::new(RichText::new(format!("{text}{extra}")).size(12.0).color(color)).wrap());
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::DELETE, "Delete").clicked() {
                            delete = Some(r.id.clone());
                        }
                        if widgets::icon_button(ui, Icon::EDIT, "Edit").clicked() {
                            edit = Some(r.clone());
                        }
                        let is_on = matches!(state, Some(FwdState::Running(_)) | Some(FwdState::Starting(_)));
                        if is_on {
                            if widgets::button(ui, &Icon::STOP.with("Stop")).clicked() {
                                stop = Some(r.id.clone());
                            }
                        } else if widgets::primary_button(ui, &Icon::PLAY.with("Start"), true).clicked() {
                            start = Some(r.clone());
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
    });
    if let Some(r) = start {
        if app.demo {
            app.toast(ui.ctx(), "Forwarding does not run in the demo.", false);
        } else if let Some(h) = app.store.host(&r.host_id).cloned() {
            match app.chain_for(&h) {
                Ok(chain) => {
                    let fh = crate::ssh::forward_standalone(chain, r.clone(), app.known.clone(), app.notify.clone());
                    app.forwards.insert(r.id.clone(), fh);
                }
                Err(e) => app.toast(ui.ctx(), e, true),
            }
        }
    }
    if let Some(id) = stop {
        if let Some(f) = app.forwards.remove(&id) {
            f.stop();
        }
        for pn in app.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            pn.forwards.retain(|f| f.rule_id != id); // dropping it stops it
        }
    }
    if let Some(r) = edit {
        app.dialog = Some(Dialog::ForwardEdit(r, false));
    }
    if let Some(id) = delete {
        if let Some(f) = app.forwards.remove(&id) {
            f.stop();
        }
        app.store.forwards.retain(|f| f.id != id);
        app.drop_orphan_forwards();
        app.save_store();
    }
}

pub fn known_hosts(app: &mut App, ui: &mut egui::Ui) {
    let p = pal(ui);
    widgets::page_header(ui, "Known hosts", "Server keys and certificates you have trusted. HostForge keeps its own list and never reads or changes ~/.ssh/known_hosts.", |_| {});
    widgets::note(ui, Icon::SHIELD, p.info, "On the first connection you are shown the server's fingerprint. If a server's key later changes, HostForge stops and warns you; it never accepts a changed key by itself. Remove an entry here only if you know why the key changed (for example, the server was reinstalled).");
    ui.add_space(10.0);
    let entries = app.known.lock().unwrap().entries.clone();
    let pins = app.files.certs.lock().unwrap().pins.clone();
    if entries.is_empty() && pins.is_empty() {
        widgets::empty_state(ui, Icon::SHIELD, "No trusted servers yet", "They appear here after your first connection to each server.");
        return;
    }
    let mut remove = None;
    let mut remove_pin = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (i, c) in pins.iter().enumerate() {
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let name = if app.settings.privacy { "••••••".to_string() } else { format!("{}:{}", c.host, c.port) };
                            ui.label(RichText::new(name).font(semibold(14.5)));
                            widgets::tag(ui, "FTPS certificate");
                        });
                        ui.label(RichText::new(crate::files::certs::show_fingerprint(&c.sha256)).monospace().size(12.5).color(p.muted));
                        if !c.subject.is_empty() && !app.settings.privacy {
                            widgets::small(ui, &c.subject);
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::DELETE, "Remove (you will be asked again on the next connection)").clicked() {
                            remove_pin = Some(i);
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
        for (i, e) in entries.iter().enumerate() {
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let name = if app.settings.privacy { "••••••".to_string() } else { e.pattern() };
                            let host_name = app.store.hosts.iter().find(|h| h.address.eq_ignore_ascii_case(&e.host) && h.port == e.port).map(|h| h.display_name());
                            ui.label(RichText::new(host_name.clone().unwrap_or_else(|| name.clone())).font(semibold(14.5)));
                            if host_name.is_some() {
                                ui.label(RichText::new(name).color(p.muted));
                            }
                            widgets::tag(ui, &e.algorithm);
                        });
                        ui.label(RichText::new(e.fingerprint()).monospace().size(12.5).color(p.muted));
                        if !e.comment.is_empty() {
                            widgets::small(ui, &e.comment);
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::DELETE, "Remove (you will be asked again on the next connection)").clicked() {
                            remove = Some(i);
                        }
                        if widgets::icon_button(ui, Icon::COPY, "Copy fingerprint").clicked() {
                            ui.ctx().copy_text(e.fingerprint());
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
    });
    if let Some(i) = remove_pin {
        let r = app.files.certs.lock().unwrap().remove(i);
        if let Err(e) = r {
            app.toast(ui.ctx(), e, true);
        }
    }
    if let Some(i) = remove {
        let r = app.known.lock().unwrap().remove(i);
        if let Err(e) = r {
            app.toast(ui.ctx(), e, true);
        }
    }
}

pub fn settings(app: &mut App, ui: &mut egui::Ui) {
    let p = pal(ui);
    widgets::page_header(ui, "Settings", "", |_| {});
    let mut changed = false;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.set_max_width(900.0);
        widgets::section(ui, "Appearance");
        widgets::card(ui, |ui| {
            widgets::setting_row(ui, "Theme", "Colours of the window.", |ui| {
                for (t, label) in [(ThemeChoice::System, "System"), (ThemeChoice::Light, "Light"), (ThemeChoice::Dark, "Dark")] {
                    if ui.add(egui::Button::selectable(app.settings.theme == t, label)).clicked() {
                        app.settings.theme = t;
                        theme::apply_choice(ui.ctx(), t);
                        changed = true;
                    }
                }
            });
            widgets::setting_row(ui, "Terminal colours", "\"Match the theme\" uses Forge Night or Forge Day.", |ui| {
                let label = if app.settings.scheme == "auto" { "Match the theme".to_string() } else { app.settings.scheme.clone() };
                egui::ComboBox::from_id_salt("scheme").selected_text(label).width(200.0).show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut app.settings.scheme, "auto".to_string(), "Match the theme").changed();
                    for s in theme::SCHEMES {
                        changed |= ui.selectable_value(&mut app.settings.scheme, s.name.to_string(), s.name).changed();
                    }
                });
            });
            widgets::setting_row(ui, "Terminal font", "Fonts already on this PC.", |ui| {
                changed |= ui.add(egui::DragValue::new(&mut app.settings.font_size).range(9.0..=28.0).speed(0.2).suffix(" pt")).changed();
                egui::ComboBox::from_id_salt("font").selected_text(app.settings.font.clone()).width(170.0).show_ui(ui, |ui| {
                    for f in app.fonts.available.clone() {
                        let label = if f == "Hack" { "Hack (built in)".to_string() } else { f.clone() };
                        changed |= ui.selectable_value(&mut app.settings.font, f, label).changed();
                    }
                });
            });
            // Preview
            let dark = ui.visuals().dark_mode;
            let s = theme::scheme(&app.settings.scheme, dark);
            let font = theme::term_font(&app.settings.font, app.settings.font_size, &app.fonts);
            Frame::new().fill(s.bg).corner_radius(8).inner_margin(Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let parts = [("deploy@web-01", s.ansi[10]), (":", s.fg), ("~", s.ansi[12]), ("$ ls --color  ", s.fg), ("app/  ", s.ansi[4]), ("deploy.sh  ", s.ansi[2]), ("error.log  ", s.ansi[1]), ("README.md", s.fg)];
                    for (t, c) in parts {
                        ui.label(RichText::new(t).font(font.clone()).color(c));
                    }
                });
            });
        });
        ui.add_space(8.0);
        widgets::section(ui, "Terminal");
        widgets::card(ui, |ui| {
            widgets::setting_row(ui, "Copy on select", "Selected text goes to the clipboard at once.", |ui| {
                changed |= crate::ui::widgets::check(ui, &mut app.settings.copy_on_select, "").changed();
            });
            widgets::setting_row(ui, "Right click pastes", "Like PuTTY. When off, right click opens a menu.", |ui| {
                changed |= crate::ui::widgets::check(ui, &mut app.settings.right_click_paste, "").changed();
            });
            widgets::setting_row(ui, "Blinking cursor", "", |ui| {
                changed |= crate::ui::widgets::check(ui, &mut app.settings.cursor_blink, "").changed();
            });
            widgets::setting_row(ui, "Scrollback", "Lines kept above the screen in each tab (new tabs).", |ui| {
                changed |= ui.add(egui::DragValue::new(&mut app.settings.scrollback).range(500..=crate::term::MAX_SCROLLBACK).speed(100.0).suffix(" lines")).changed();
            });
            widgets::setting_row(ui, "Ask before closing connected tabs", "Also asks when you close the window while servers are connected.", |ui| {
                changed |= crate::ui::widgets::check(ui, &mut app.settings.confirm_close, "").changed();
            });
            widgets::small(ui, "Shortcuts: Ctrl+C copies when text is selected (otherwise it interrupts) · Ctrl+V pastes · Shift+PgUp/PgDn scroll · Ctrl+Tab next tab · Ctrl+Shift+T new tab · Ctrl+Shift+W close · Ctrl+Shift+D split · Ctrl+Shift+F find · Ctrl+Shift+R reconnect · Ctrl+Shift+B side panel · Ctrl+Shift+O files beside the terminal.");
        });
        ui.add_space(8.0);
        widgets::section(ui, "Files and transfers");
        if app.demo_down {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        widgets::card(ui, |ui| {
            let mut limits = false;
            widgets::setting_row(ui, "Transfers at the same time", "For one server (a host can have its own number) and for all together. Many servers allow only a few connections.", |ui| {
                limits |= ui.add(egui::DragValue::new(&mut app.settings.transfers_total).range(1..=32).suffix(" in all")).changed();
                limits |= ui.add(egui::DragValue::new(&mut app.settings.transfers_per_site).range(1..=16).suffix(" per server")).changed();
            });
            widgets::setting_row(ui, "Speed limit", "0 = no limit.", |ui| {
                limits |= ui.add(egui::DragValue::new(&mut app.settings.limit_down).range(0..=1_000_000).speed(16).prefix("↓ ").suffix(" KB/s")).changed();
                limits |= ui.add(egui::DragValue::new(&mut app.settings.limit_up).range(0..=1_000_000).speed(16).prefix("↑ ").suffix(" KB/s")).changed();
            });
            widgets::setting_row(ui, "Editor for server files", "The changed file is uploaded when you save it. Empty: the program Windows uses for that kind of file.", |ui| {
                if widgets::button(ui, "Choose…").clicked() && !app.demo {
                    if let Some(f) = rfd::FileDialog::new().set_title("Choose an editor").add_filter("Programs", &["exe"]).pick_file() {
                        app.settings.editor = f.display().to_string();
                        changed = true;
                    }
                }
                changed |= widgets::text_field(ui, &mut app.settings.editor, "Windows default", 200.0).changed();
            });
            widgets::setting_row(ui, "Show hidden files", "In new Files tabs. Ctrl+H switches.", |ui| {
                changed |= crate::ui::widgets::check(ui, &mut app.settings.files_hidden, "").changed();
            });
            widgets::setting_row(ui, "Notice when transfers are finished", "", |ui| {
                changed |= crate::ui::widgets::check(ui, &mut app.settings.transfer_notice, "").changed();
            });
            if limits {
                app.apply_limits();
                changed = true;
            }
        });
        ui.add_space(8.0);
        widgets::section(ui, "Privacy and security");
        widgets::card(ui, |ui| {
            widgets::setting_row(ui, "Hide addresses", "Hide user names and addresses in the host list, for screen sharing.", |ui| {
                changed |= crate::ui::widgets::check(ui, &mut app.settings.privacy, "").changed();
            });
            let master = app.vault.as_ref().is_some_and(|v| v.has_master_password());
            widgets::setting_row(ui, "Master password", if master { "On. The keychain needs it at every start." } else { "Off. The keychain is protected by your Windows account (DPAPI)." }, |ui| {
                if master {
                    if widgets::button(ui, "Remove").clicked() {
                        app.dialog = Some(Dialog::MasterPassword { remove: true, pw1: Zeroizing::new(String::new()), pw2: Zeroizing::new(String::new()), error: None });
                    }
                    if widgets::button(ui, "Change…").clicked() {
                        app.dialog = Some(Dialog::MasterPassword { remove: false, pw1: Zeroizing::new(String::new()), pw2: Zeroizing::new(String::new()), error: None });
                    }
                } else if widgets::primary_button(ui, &Icon::LOCK.with("Set a master password…"), !app.demo).clicked() {
                    app.dialog = Some(Dialog::MasterPassword { remove: false, pw1: Zeroizing::new(String::new()), pw2: Zeroizing::new(String::new()), error: None });
                }
            });
            if master {
                widgets::setting_row(ui, "Lock after inactivity", "0 = never. Open sessions keep running while locked.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut app.settings.auto_lock_minutes).range(0..=600).suffix(" min")).changed();
                });
            }
            widgets::setting_row(ui, "Command history", "Recorded per host; turn it off in a host's settings or in the History panel.", |ui| {
                if widgets::button(ui, "Clear all history…").clicked() {
                    app.dialog = Some(Dialog::ClearHistory(None));
                }
            });
        });
        ui.add_space(8.0);
        widgets::section(ui, "Data");
        widgets::card(ui, |ui| {
            widgets::setting_row(ui, "Encrypted backup", "Hosts, keys, passwords, snippets, history and trusted server keys in one file, protected by a password you choose. Opens on any PC.", |ui| {
                if widgets::button(ui, "Restore…").clicked() {
                    app.dialog = Some(Dialog::BackupImport { path: None, password: Zeroizing::new(String::new()), error: None });
                }
                if widgets::button(ui, &Icon::EXPORT.with("Export…")).clicked() {
                    app.dialog = Some(Dialog::BackupExport { pw1: Zeroizing::new(String::new()), pw2: Zeroizing::new(String::new()), error: None });
                }
            });
            let dir = crate::paths::data_dir();
            widgets::setting_row(ui, "Data folder", if crate::paths::is_portable() { "Portable mode: next to HostForge.exe." } else { "" }, |ui| {
                ui.label(RichText::new(if app.demo { "(demo: nothing is saved)".into() } else { dir.display().to_string() }).monospace().size(12.0).color(p.muted));
            });
        });
        ui.add_space(8.0);
        widgets::section(ui, "About");
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                let logo = super::logo_texture(ui.ctx());
                ui.add(egui::Image::new(&logo).fit_to_exact_size(vec2(48.0, 48.0)));
                ui.vertical(|ui| {
                    ui.label(RichText::new(format!("HostForge {}", env!("CARGO_PKG_VERSION"))).font(semibold(16.0)));
                    ui.label(RichText::new("SSH and file-transfer client for Windows. By Zheer Khalid · zheer.dev · MIT licence. No telemetry: HostForge only connects to the servers you open.").color(p.muted));
                    ui.hyperlink_to("github.com/zheerkhalid/hostforge", "https://github.com/zheerkhalid/hostforge");
                });
            });
        });
        let _ = Stroke::NONE;
    });
    if changed {
        app.save_settings();
    }
}
