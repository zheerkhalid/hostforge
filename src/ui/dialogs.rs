//! Connection prompts (host key, password, passphrase, one-time codes) and
//! the other modal dialogs.

use super::app::App;
use super::theme::{pal_ctx, semibold, Icon, Palette};
use super::widgets;
use crate::import::Imported;
use crate::keys::{self, ImportError, KeyKind};
use crate::model::{AuthMethod, Forward, ForwardKind, Host, Store};
use crate::ssh::{Answer, Prompt};
use eframe::egui::{self, vec2, Align, Key, Layout, RichText};
use std::path::PathBuf;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

pub struct PendingPrompt {
    pub pane_id: u64,
    pub label: String,
    pub prompt: Prompt,
    reply: Option<oneshot::Sender<Answer>>,
    inputs: Vec<Zeroizing<String>>,
    remember: bool,
    /// The question belongs to a saved host, so a password can be kept for it.
    saved: bool,
    verified: bool,
}

impl PendingPrompt {
    pub fn saved_host(mut self, saved: bool) -> PendingPrompt {
        self.saved = saved;
        self
    }
    /// False once the connection that asked has gone.
    pub fn is_waiting(&self) -> bool {
        self.reply.as_ref().is_some_and(|r| !r.is_closed())
    }
    pub fn new(pane_id: u64, label: String, prompt: Prompt, reply: oneshot::Sender<Answer>) -> PendingPrompt {
        let n = match &prompt {
            Prompt::Interactive { prompts, .. } => prompts.len().max(1),
            _ => 1,
        };
        PendingPrompt { pane_id, label, prompt, reply: Some(reply), inputs: (0..n).map(|_| Zeroizing::new(String::new())).collect(), remember: false, saved: false, verified: false }
    }
    pub fn answer(&mut self, a: Answer) {
        if let Some(r) = self.reply.take() {
            let _ = r.send(a);
        }
    }
}

pub fn prompts(app: &mut App, ctx: &egui::Context) {
    let Some(pp) = app.prompts.front_mut() else { return };
    let p = pal_ctx(ctx);
    // The tab that asks becomes visible.
    if let Some(i) = app.tabs.iter().position(|t| t.panes.iter().any(|x| x.id == pp.pane_id) || t.files.as_ref().is_some_and(|f| f.id == pp.pane_id)) {
        app.active = Some(i);
    }
    let mut done: Option<Answer> = None;
    let enter = ctx.input(|i| i.key_pressed(Key::Enter));
    let label = pp.label.clone();
    match pp.prompt.clone() {
        Prompt::HostKey { host, port, algorithm, fingerprint, changed: None } => {
            widgets::modal(ctx, "prompt", 520.0, |ui| {
                widgets::modal_title(ui, "Trust this server?");
                let opening = if label.is_empty() { String::new() } else { format!(" (while opening {label})") };
                widgets::para(ui, &format!("This is the first connection to the server {host}:{port}{opening}. Make sure this is that server's real key. On the server, `ssh-keygen -lf /etc/ssh/ssh_host_{}_key.pub` shows the same fingerprint.", algorithm.trim_start_matches("ssh-").split('-').next().unwrap_or("ed25519")));
                ui.add_space(6.0);
                ui.label(RichText::new(&algorithm).color(p.muted));
                widgets::mono(ui, &fingerprint);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::primary_button(ui, "Trust and connect", true).clicked() {
                            done = Some(Answer::Yes);
                        }
                        if widgets::button(ui, "Cancel").clicked() {
                            done = Some(Answer::No);
                        }
                    });
                });
            });
        }
        Prompt::HostKey { host, port, algorithm, fingerprint, changed: Some(stored) } => {
            widgets::modal(ctx, "prompt", 560.0, |ui| {
                egui::Frame::new().fill(p.danger).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(Icon::WARNING.with("THE SERVER'S KEY HAS CHANGED")).font(semibold(17.0)).color(egui::Color32::WHITE));
                    ui.label(RichText::new("Someone could be intercepting this connection (a man-in-the-middle attack), or the server was reinstalled. HostForge has not connected.").color(egui::Color32::WHITE));
                });
                ui.add_space(8.0);
                widgets::para(ui, &if label.is_empty() { format!("Server {host}:{port}") } else { format!("Server {host}:{port} (while opening {label})") });
                ui.label(RichText::new("Trusted key until now:").color(p.muted));
                for (alg, fp) in &stored {
                    widgets::mono(ui, &format!("{alg}\n{fp}"));
                }
                ui.label(RichText::new("Key the server offers now:").color(p.muted));
                widgets::mono(ui, &format!("{algorithm}\n{fingerprint}"));
                ui.add_space(6.0);
                crate::ui::widgets::check(ui, &mut pp.verified, "I checked the new fingerprint with the server's administrator, and the change is expected");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if widgets::danger_button(ui, "Replace the stored key and connect", pp.verified).clicked() {
                        done = Some(Answer::Yes);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::primary_button(ui, "Disconnect", true).clicked() {
                            done = Some(Answer::No);
                        }
                    });
                });
            });
        }
        Prompt::Certificate { host, port, problem } => certificate_prompt(ctx, &p, &host, port, &problem, &mut pp.verified, &mut done),
        Prompt::Username { label: who } => {
            let esc = widgets::modal(ctx, "prompt", 440.0, |ui| {
                widgets::modal_title(ui, "User name");
                widgets::para(ui, &format!("Sign in to {who} as:"));
                let r = widgets::text_field(ui, &mut pp.inputs[0], "root", f32::INFINITY);
                if !r.has_focus() {
                    r.request_focus();
                }
                let filled = !pp.inputs[0].trim().is_empty();
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if (widgets::primary_button(ui, "Continue", filled).clicked() || enter) && filled {
                        done = Some(Answer::Secret { value: std::mem::take(&mut pp.inputs[0]), remember: false });
                    }
                    if widgets::button(ui, "Cancel").clicked() {
                        done = Some(Answer::No);
                    }
                });
            });
            if esc && done.is_none() {
                done = Some(Answer::No);
            }
        }
        Prompt::Password { label: who, retry } | Prompt::Passphrase { key_name: who, retry } => {
            let is_pw = matches!(pp.prompt, Prompt::Password { .. });
            let esc = widgets::modal(ctx, "prompt", 440.0, |ui| {
                widgets::modal_title(ui, if is_pw { "Password" } else { "Key passphrase" });
                widgets::para(ui, &if is_pw { format!("Password for {who}") } else { format!("Passphrase for the key \"{who}\"") });
                if retry {
                    ui.label(RichText::new(if is_pw { "Wrong password, try again." } else { "Wrong passphrase, try again." }).color(p.danger));
                }
                ui.add_space(4.0);
                let r = ui.add(egui::TextEdit::singleline(&mut *pp.inputs[0]).password(true).desired_width(f32::INFINITY).margin(vec2(8.0, 6.0)));
                if !r.has_focus() {
                    r.request_focus();
                }
                if pp.saved || !is_pw {
                    crate::ui::widgets::check(ui, &mut pp.remember, if is_pw { "Save in the keychain (only if it works)" } else { "Remember the passphrase in the keychain" });
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "Connect", true).clicked() || enter {
                        done = Some(Answer::Secret { value: std::mem::take(&mut pp.inputs[0]), remember: pp.remember });
                    }
                    if widgets::button(ui, "Cancel").clicked() {
                        done = Some(Answer::No);
                    }
                });
            });
            if esc && done.is_none() {
                done = Some(Answer::No);
            }
        }
        Prompt::Interactive { label: who, instructions, prompts } => {
            let esc = widgets::modal(ctx, "prompt", 460.0, |ui| {
                widgets::modal_title(ui, "The server asks");
                widgets::para(ui, &who);
                if !instructions.trim().is_empty() {
                    widgets::para(ui, &instructions);
                }
                for (i, (q, echo)) in prompts.iter().enumerate() {
                    ui.label(q.trim());
                    let r = ui.add(egui::TextEdit::singleline(&mut *pp.inputs[i]).password(!echo).desired_width(f32::INFINITY));
                    if i == 0 && !r.has_focus() && pp.inputs[0].is_empty() {
                        r.request_focus();
                    }
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "Send", true).clicked() || enter {
                        done = Some(Answer::Many(pp.inputs.iter_mut().map(std::mem::take).collect()));
                    }
                    if widgets::button(ui, "Cancel").clicked() {
                        done = Some(Answer::No);
                    }
                });
            });
            if esc && done.is_none() {
                done = Some(Answer::No);
            }
        }
    }
    if let Some(a) = done {
        pp.answer(a);
        app.prompts.pop_front();
        app.focus_terminal = true;
    }
}

pub enum Dialog {
    Welcome,
    Info(String),
    ConfirmCloseTab(usize),
    /// The window is being closed while this many terminals and tunnels run.
    ConfirmQuit(usize),
    ConfirmPaste { tab: usize, pane: usize, text: Zeroizing<String> },
    DeleteHost(String),
    RenameTab(usize, String),
    ImportReview { source: String, items: Vec<Imported>, checked: Vec<bool> },
    /// Saved sites of another file-transfer program.
    SitesReview { sites: Vec<crate::files::sites::Site>, skipped: Vec<(String, String)>, checked: Vec<bool>, passwords: bool },
    BackupImport { path: Option<PathBuf>, password: Zeroizing<String>, error: Option<String> },
    BackupExport { pw1: Zeroizing<String>, pw2: Zeroizing<String>, error: Option<String> },
    KeyGen { name: String, kind: KeyKind, passphrase: Zeroizing<String>, comment: String, error: Option<String> },
    KeyImport { name: String, text: Zeroizing<String>, passphrase: Zeroizing<String>, needs_passphrase: bool, remember: bool, error: Option<String> },
    KeyExport { id: String, passphrase: Zeroizing<String>, error: Option<String> },
    ShowPublic(String, String),
    DeleteKey { id: String, name: String, used: usize },
    ForgetPasswords,
    ClearHistory(Option<String>),
    ForwardEdit(Forward, bool),
    MasterPassword { remove: bool, pw1: Zeroizing<String>, pw2: Zeroizing<String>, error: Option<String> },
}

fn buttons(ui: &mut egui::Ui, ok: &str, ok_enabled: bool, danger: bool) -> (bool, bool) {
    let mut res = (false, false);
    ui.add_space(10.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let r = if danger { widgets::danger_button(ui, ok, ok_enabled) } else { widgets::primary_button(ui, ok, ok_enabled) };
        res.0 = r.clicked();
        res.1 = widgets::button(ui, "Cancel").clicked();
    });
    res
}

pub fn dialogs(app: &mut App, ctx: &egui::Context) {
    if !app.prompts.is_empty() {
        return;
    }
    let Some(mut d) = app.dialog.take() else { return };
    let p = pal_ctx(ctx);
    let enter = ctx.input(|i| i.key_pressed(Key::Enter));
    let mut keep = true;
    match &mut d {
        Dialog::Welcome => {
            let esc = widgets::modal(ctx, "welcome", 520.0, |ui| {
                ui.horizontal(|ui| {
                    let logo = super::logo_texture(ctx);
                    ui.add(egui::Image::new(&logo).fit_to_exact_size(vec2(56.0, 56.0)));
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Welcome to HostForge").font(semibold(20.0)));
                        widgets::para(ui, "Save your servers once, then open them with a double-click.");
                    });
                });
                ui.add_space(8.0);
                for line in [
                    "Passwords, keys and command history are encrypted on this PC (Windows DPAPI). You can add a master password in Settings.",
                    "Each connection opens in a tab. The side panel shows the host's command history, your snippets and its files (SFTP).",
                    "Nothing is read from ~/.ssh or PuTTY unless you click Import.",
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("•").color(p.accent));
                        ui.label(line);
                    });
                }
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, &Icon::ADD.with("Add my first host"), true).clicked() {
                        keep = false;
                        app.editor = Some(super::hosts::Editor::new(None));
                    }
                    if widgets::button(ui, "Later").clicked() {
                        keep = false;
                    }
                });
            });
            if esc || !keep {
                keep = false;
                app.settings.welcomed = true;
                app.save_settings();
            }
        }
        Dialog::Info(text) => {
            let esc = widgets::modal(ctx, "info", 420.0, |ui| {
                widgets::para(ui, text);
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "OK", true).clicked() || enter {
                        keep = false;
                    }
                });
            });
            keep &= !esc;
        }
        Dialog::ConfirmCloseTab(i) => {
            let i = *i;
            let name = app.tabs.get(i).map(|t| t.title()).unwrap_or_default();
            let esc = widgets::modal(ctx, "close", 420.0, |ui| {
                widgets::modal_title(ui, "Close this tab?");
                let working = app.tabs.get(i).is_some_and(|t| t.panes.is_empty());
                widgets::para(ui, &if working { format!("HostForge is still changing files on {name}. Closing the tab stops that in the middle. Transfers in the queue go on.") } else { format!("{name} is still connected. Programs running in it will be stopped.") });
                let (ok, cancel) = buttons(ui, "Close tab", true, true);
                if ok || enter {
                    app.close_tab(i);
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::ConfirmQuit(n) => {
            let esc = widgets::modal(ctx, "quit", 440.0, |ui| {
                widgets::modal_title(ui, "Close HostForge?");
                if *n > 0 {
                    widgets::para(ui, &format!("{n} terminal(s) or tunnel(s) are still connected. Closing the window ends them and stops the programs running in them."));
                }
                if let Some(t) = app.files_running() {
                    widgets::para(ui, &t);
                }
                let (ok, cancel) = buttons(ui, "Close HostForge", true, true);
                if ok || enter {
                    app.quit_confirmed = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::ConfirmPaste { tab, pane, text } => {
            let lines = text.split(['\r', '\n']).filter(|l| !l.is_empty()).count().max(1);
            let esc = widgets::modal(ctx, "paste", 520.0, |ui| {
                widgets::modal_title(ui, &format!("Paste {lines} line(s)?"));
                widgets::para(ui, "Each line runs as a command as soon as it arrives. Control characters are shown as ^X.");
                let shown = super::terminal::visible_controls(text);
                let preview: String = shown.lines().take(8).collect::<Vec<_>>().join("\n");
                widgets::mono(ui, &preview);
                let (ok, cancel) = buttons(ui, "Paste and run", true, false);
                if ok {
                    if let Some(pn) = app.tabs.get_mut(*tab).and_then(|t| t.panes.get_mut(*pane)) {
                        let b = super::terminal::paste_bytes(text, false);
                        pn.send(&b);
                    }
                    app.focus_terminal = true;
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::DeleteHost(id) => {
            let name = app.store.host(id).map(|h| h.display_name()).unwrap_or_default();
            let id = id.clone();
            let esc = widgets::modal(ctx, "delhost", 420.0, |ui| {
                widgets::modal_title(ui, &format!("Delete {name}?"));
                widgets::para(ui, "Its saved password, command history and forwarding rules are deleted too. Keys in the keychain stay.");
                let (ok, cancel) = buttons(ui, "Delete", true, true);
                if ok {
                    app.store.remove_host(&id);
                    if let Some(v) = &mut app.vault {
                        v.data.passwords.remove(&id);
                        v.data.history.remove(&id);
                    }
                    app.drop_orphan_forwards();
                    app.forget_files(&id);
                    app.save_store();
                    app.save_vault();
                    app.editor = None;
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::RenameTab(i, name) => {
            let esc = widgets::modal(ctx, "rename", 380.0, |ui| {
                widgets::modal_title(ui, "Rename tab");
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
                r.request_focus();
                let (ok, cancel) = buttons(ui, "Rename", true, false);
                if ok || enter {
                    if let Some(t) = app.tabs.get_mut(*i) {
                        t.custom_title = if name.trim().is_empty() { None } else { Some(name.trim().to_string()) };
                    }
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::ImportReview { source, items, checked } => {
            let esc = widgets::modal(ctx, "import", 600.0, |ui| {
                widgets::modal_title(ui, &format!("Import from {source}"));
                widgets::para(ui, "Choose the hosts to add. Key files they use are copied into the keychain (encrypted). Passwords are not imported.");
                egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                    for (i, it) in items.iter().enumerate() {
                        let exists = app.store.hosts.iter().any(|h| h.address.eq_ignore_ascii_case(&it.host.address) && h.port == it.host.port && h.username == it.host.username);
                        ui.horizontal(|ui| {
                            crate::ui::widgets::check(ui, &mut checked[i], "");
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&it.alias).font(semibold(14.0)));
                                let mut sub = it.host.target();
                                if let Some(k) = &it.identity_file {
                                    sub.push_str(&format!(" · key {}", k.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()));
                                }
                                if !it.jump.is_empty() {
                                    sub.push_str(&format!(" · via {}", it.jump.join(", ")));
                                }
                                if exists {
                                    sub.push_str(" · already saved");
                                }
                                widgets::small(ui, &sub);
                            });
                        });
                    }
                });
                let n = checked.iter().filter(|c| **c).count();
                let (ok, cancel) = buttons(ui, &format!("Import {n} host(s)"), n > 0, false);
                if ok {
                    let report = apply_import(app, items, checked);
                    app.toast(ctx, report, false);
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::SitesReview { sites, skipped, checked, passwords } => {
            let esc = widgets::modal(ctx, "sites", 600.0, |ui| {
                widgets::modal_title(ui, "Import saved sites");
                widgets::para(ui, "Choose the sites to add to your hosts.");
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (s, on) in sites.iter().zip(checked.iter_mut()) {
                        ui.horizontal(|ui| {
                            crate::ui::widgets::check(ui, on, "");
                            ui.vertical(|ui| {
                                ui.label(RichText::new(if s.name.is_empty() { &s.address } else { &s.name }).font(semibold(14.0)));
                                let who = if s.anonymous { "anonymous".to_string() } else { s.username.clone() };
                                let known = app.store.hosts.iter().any(|h| s.is_host(h));
                                widgets::small(ui, &format!("{} · {who}{}{}:{}{}{}", s.protocol.label(), if who.is_empty() { "" } else { "@" }, s.address, s.port, if s.group.is_empty() { String::new() } else { format!(" · {}", s.group) }, if known { " · already saved" } else { "" }));
                            });
                        });
                    }
                    for (n, why) in skipped.iter() {
                        ui.label(RichText::new(format!("{n}: left out. {why}")).size(12.5).color(p.warn));
                    }
                });
                let open = sites.iter().zip(checked.iter()).filter(|(s, on)| **on && s.password.is_some()).count();
                if open > 0 {
                    ui.add_space(6.0);
                    crate::ui::widgets::check(ui, passwords, format!("Also take over {open} password(s)"));
                    widgets::small(ui, "This file stores them readable for anyone who has it. In HostForge they go into the encrypted keychain. Delete the file afterwards if you no longer need it.");
                }
                let n = checked.iter().filter(|c| **c).count();
                let (ok, cancel) = buttons(ui, &format!("Import {n} site(s)"), n > 0, false);
                if ok {
                    let done = super::hosts::add_sites(app, sites, checked, *passwords);
                    app.toast(ctx, done, false);
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::BackupExport { pw1, pw2, error } => {
            let esc = widgets::modal(ctx, "bexport", 460.0, |ui| {
                widgets::modal_title(ui, "Export an encrypted backup");
                widgets::para(ui, "Everything goes in one file: hosts, keys, saved passwords, snippets, history, trusted server keys and certificates. Choose a password for it; without that password the file cannot be opened.");
                widgets::password_field(ui, pw1, "Backup password (8+ characters)", f32::INFINITY);
                widgets::password_field(ui, pw2, "Repeat the password", f32::INFINITY);
                if let Some(e) = error.as_ref() {
                    ui.label(RichText::new(e.as_str()).color(p.danger));
                }
                let (ok, cancel) = buttons(ui, "Choose file and export…", !pw1.is_empty(), false);
                if ok {
                    if **pw1 != **pw2 {
                        *error = Some("The two passwords differ.".into());
                    } else if pw1.chars().count() < 8 {
                        *error = Some("Use at least 8 characters.".into());
                    } else if app.demo {
                        *error = Some("Export is turned off in the demo.".into());
                    } else if let Some(path) = rfd::FileDialog::new().set_title("Save the backup").set_file_name(format!("HostForge-backup.{}", crate::backup::EXTENSION)).add_filter("HostForge backup", &[crate::backup::EXTENSION]).save_file() {
                        let b = crate::backup::Backup {
                            format: 1,
                            app_version: env!("CARGO_PKG_VERSION").into(),
                            created: crate::model::now(),
                            store: app.store.clone(),
                            settings: app.settings.clone(),
                            vault: app.vault_data().cloned().unwrap_or_default(),
                            known_hosts: std::fs::read_to_string(crate::paths::known_hosts_file()).unwrap_or_default(),
                            certificates: app.files.certs.lock().unwrap().pins.clone(),
                        };
                        match crate::backup::export(&b, pw1, crate::crypto::KdfParams::STRONG).and_then(|bytes| crate::paths::write_atomic(&path, &bytes).map_err(|e| e.to_string())) {
                            Ok(()) => {
                                app.toast(ctx, "Backup saved", false);
                                keep = false;
                            }
                            Err(e) => *error = Some(e),
                        }
                    }
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::BackupImport { path, password, error } => {
            let esc = widgets::modal(ctx, "bimport", 460.0, |ui| {
                widgets::modal_title(ui, "Restore a backup");
                widgets::para(ui, "Hosts, keys, passwords and snippets from the backup are added to what is here; entries with the same id are replaced.");
                ui.horizontal(|ui| {
                    if widgets::button(ui, "Choose file…").clicked() {
                        *path = rfd::FileDialog::new().add_filter("HostForge backup", &[crate::backup::EXTENSION]).pick_file();
                    }
                    if let Some(p) = path.as_ref() {
                        ui.label(p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default());
                    }
                });
                widgets::password_field(ui, password, "Backup password", f32::INFINITY);
                if let Some(e) = error.as_ref() {
                    ui.label(RichText::new(e.as_str()).color(p.danger));
                }
                let (ok, cancel) = buttons(ui, "Restore", path.is_some() && !password.is_empty() && !app.demo, false);
                if ok {
                    let r = std::fs::read(path.as_ref().unwrap()).map_err(|e| e.to_string()).and_then(|bytes| crate::backup::import(&bytes, password));
                    match r {
                        Ok(b) => {
                            let (hosts, keys) = match app.vault.as_mut() {
                                Some(v) => crate::backup::merge(&mut app.store, &mut v.data, &b),
                                None => (0, 0),
                            };
                            for e in crate::known_hosts::parse(&b.known_hosts) {
                                if let Some(k) = e.key() {
                                    let mut kh = app.known.lock().unwrap();
                                    if kh.check(&e.host, e.port, &k) == crate::known_hosts::Status::Unknown {
                                        let _ = kh.add(&e.host, e.port, &k, false);
                                    }
                                }
                            }
                            if let Err(e) = app.files.certs.lock().unwrap().add_missing(&b.certificates) {
                                app.toasts.push(super::app::Toast { text: e, error: true, until: f64::MAX });
                            }
                            app.save_store();
                            app.save_vault();
                            app.toast(ctx, format!("Restored: {hosts} new host(s), {keys} new key(s)"), false);
                            keep = false;
                        }
                        Err(e) => *error = Some(e),
                    }
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::KeyGen { name, kind, passphrase, comment, error } => {
            let esc = widgets::modal(ctx, "keygen", 480.0, |ui| {
                widgets::modal_title(ui, "Generate a key");
                widgets::label_row(ui, "Name", |ui| {
                    widgets::text_field(ui, name, "laptop", 300.0);
                });
                widgets::label_row(ui, "Type", |ui| {
                    for k in [KeyKind::Ed25519, KeyKind::Rsa3072, KeyKind::Rsa4096] {
                        ui.radio_value(kind, k, k.label());
                    }
                });
                widgets::label_row(ui, "Comment", |ui| {
                    widgets::text_field(ui, comment, "shown at the end of the public key", 300.0);
                });
                widgets::label_row(ui, "Passphrase", |ui| {
                    widgets::password_field(ui, passphrase, "optional", 300.0);
                });
                widgets::small(ui, "The key is stored encrypted in the keychain either way. A passphrase adds a second lock, asked at each connection unless you choose to remember it.");
                if let Some(e) = error.as_ref() {
                    ui.label(RichText::new(e.as_str()).color(p.danger));
                }
                let (ok, cancel) = buttons(ui, "Generate", !name.trim().is_empty(), false);
                if ok {
                    let pp = if passphrase.is_empty() { None } else { Some(passphrase.as_str()) };
                    match keys::generate(*kind, name.trim(), comment.trim(), pp) {
                        Ok(entry) => {
                            let public = entry.public.clone();
                            let nm = entry.name.clone();
                            if let Some(v) = &mut app.vault {
                                v.data.keys.push(entry);
                            }
                            app.save_vault();
                            app.dialog = Some(Dialog::ShowPublic(nm, public));
                            return;
                        }
                        Err(e) => *error = Some(e),
                    }
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::KeyImport { name, text, passphrase, needs_passphrase, remember, error } => {
            let esc = widgets::modal(ctx, "keyimport", 460.0, |ui| {
                widgets::modal_title(ui, "Import a key");
                widgets::label_row(ui, "Name", |ui| {
                    widgets::text_field(ui, name, "name", 280.0);
                });
                if *needs_passphrase {
                    widgets::para(ui, "This key is protected by a passphrase. Type it so HostForge can read the key.");
                    widgets::password_field(ui, passphrase, "Passphrase", f32::INFINITY);
                    crate::ui::widgets::check(ui, remember, "Remember the passphrase in the keychain");
                }
                if let Some(e) = error.as_ref() {
                    ui.label(RichText::new(e.as_str()).color(p.danger));
                }
                let (ok, cancel) = buttons(ui, "Import", !name.trim().is_empty(), false);
                if ok {
                    let pp = if passphrase.is_empty() { None } else { Some(passphrase.as_str()) };
                    match keys::import(text, name.trim(), pp) {
                        Ok(mut entry) => {
                            if entry.encrypted && *remember && !passphrase.is_empty() {
                                entry.passphrase = Some(passphrase.to_string());
                            }
                            let dup = app.vault_data().is_some_and(|d| d.keys.iter().any(|k| k.fingerprint == entry.fingerprint));
                            if dup {
                                *error = Some("This key is already in the keychain.".into());
                            } else {
                                if let Some(v) = &mut app.vault {
                                    v.data.keys.push(entry);
                                }
                                app.save_vault();
                                app.toast(ctx, "Key imported", false);
                                keep = false;
                            }
                        }
                        Err(ImportError::NeedsPassphrase) => {
                            *needs_passphrase = true;
                            *error = None;
                        }
                        Err(e) => *error = Some(e.to_string()),
                    }
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::KeyExport { id, passphrase, error } => {
            let entry = app.vault_data().and_then(|d| d.key(id)).cloned();
            let esc = widgets::modal(ctx, "keyexport", 460.0, |ui| {
                widgets::modal_title(ui, "Export private key");
                widgets::para(ui, "Saves the private key in OpenSSH format. Protect the file with a passphrase; anyone who has the key file and its passphrase can sign in to your servers.");
                widgets::password_field(ui, passphrase, "Passphrase for the exported file (recommended)", f32::INFINITY);
                if let Some(e) = error.as_ref() {
                    ui.label(RichText::new(e.as_str()).color(p.danger));
                }
                let (ok, cancel) = buttons(ui, "Choose file and export…", entry.is_some() && !app.demo, false);
                if ok {
                    if let Some(entry) = &entry {
                        let np = if passphrase.is_empty() { None } else { Some(passphrase.as_str()) };
                        match keys::export_private(entry, None, np) {
                            Ok(text) => {
                                if let Some(path) = rfd::FileDialog::new().set_file_name(entry.name.clone()).save_file() {
                                    match std::fs::write(&path, text.as_bytes()) {
                                        Ok(()) => {
                                            // `<file>.pub` next to it (never with_extension, which could
                                            // replace another file such as `deploy.pub` for `deploy.key`).
                                            let mut pub_path = path.as_os_str().to_owned();
                                            pub_path.push(".pub");
                                            let _ = std::fs::write(PathBuf::from(pub_path), format!("{}\n", entry.public));
                                            app.toast(ctx, "Key exported", false);
                                            keep = false;
                                        }
                                        Err(e) => *error = Some(e.to_string()),
                                    }
                                }
                            }
                            Err(ImportError::NeedsPassphrase) => *error = Some("This key is protected by a passphrase that is not saved. Connect once with \"remember passphrase\", then export.".into()),
                            Err(e) => *error = Some(e.to_string()),
                        }
                    }
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::ShowPublic(name, public) => {
            let esc = widgets::modal(ctx, "pub", 560.0, |ui| {
                widgets::modal_title(ui, &format!("Public key: {name}"));
                widgets::para(ui, "Add this line to ~/.ssh/authorized_keys on each server you want to sign in to with this key.");
                widgets::mono(ui, public);
                ui.horizontal(|ui| {
                    if widgets::button(ui, &Icon::COPY.with("Copy public key")).clicked() {
                        ctx.copy_text(public.clone());
                    }
                    if widgets::button(ui, &Icon::TERMINAL.with("Copy install command")).on_hover_text("Run it in a terminal tab on the server, signed in with your password").clicked() {
                        ctx.copy_text(keys::install_command(public));
                    }
                });
                ui.add_space(6.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "Done", true).clicked() {
                        keep = false;
                    }
                });
            });
            keep &= !esc;
        }
        Dialog::DeleteKey { id, name, used } => {
            let esc = widgets::modal(ctx, "delkey", 440.0, |ui| {
                widgets::modal_title(ui, &format!("Delete the key \"{name}\"?"));
                if *used > 0 {
                    ui.label(RichText::new(format!("{used} host(s) use this key and will need another sign-in method.")).color(p.warn));
                }
                widgets::para(ui, "The key is removed from the keychain. If you have no other copy, it is gone for good.");
                let (ok, cancel) = buttons(ui, "Delete", true, true);
                if ok {
                    if let Some(v) = &mut app.vault {
                        v.data.keys.retain(|k| &k.id != id);
                    }
                    for h in &mut app.store.hosts {
                        if h.key_id.as_deref() == Some(id.as_str()) {
                            h.key_id = None;
                        }
                    }
                    app.save_vault();
                    app.save_store();
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::ForgetPasswords => {
            let esc = widgets::modal(ctx, "forget", 420.0, |ui| {
                widgets::modal_title(ui, "Forget all saved passwords?");
                widgets::para(ui, "You will be asked for each password at the next connection.");
                let (ok, cancel) = buttons(ui, "Forget all", true, true);
                if ok {
                    if let Some(v) = &mut app.vault {
                        v.data.passwords.clear();
                    }
                    app.save_vault();
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::ClearHistory(host) => {
            let name = host.as_ref().and_then(|h| app.store.host(h)).map(|h| h.display_name());
            let esc = widgets::modal(ctx, "clearhist", 420.0, |ui| {
                widgets::modal_title(ui, &match &name {
                    Some(n) => format!("Clear {n}'s command history?"),
                    None => "Clear the command history of every host?".into(),
                });
                let (ok, cancel) = buttons(ui, "Clear", true, true);
                if ok {
                    if let Some(v) = &mut app.vault {
                        v.data.clear_history(host.as_deref());
                    }
                    app.save_vault();
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::ForwardEdit(rule, is_new) => {
            let hosts: Vec<(String, String)> = app.store.hosts.iter().filter(|h| !h.protocol.files_only()).map(|h| (h.id.clone(), h.display_name())).collect();
            let esc = widgets::modal(ctx, "fwd", 520.0, |ui| {
                widgets::modal_title(ui, if *is_new { "New forwarding rule" } else { "Edit forwarding rule" });
                widgets::label_row(ui, "Name", |ui| {
                    widgets::text_field(ui, &mut rule.name, "Postgres", 320.0);
                });
                widgets::label_row(ui, "Through host", |ui| {
                    let cur = hosts.iter().find(|(id, _)| *id == rule.host_id).map(|(_, n)| n.clone()).unwrap_or_default();
                    egui::ComboBox::from_id_salt("fwdhost").selected_text(cur).width(320.0).show_ui(ui, |ui| {
                        for (id, n) in &hosts {
                            ui.selectable_value(&mut rule.host_id, id.clone(), n);
                        }
                    });
                });
                widgets::label_row(ui, "Type", |ui| {
                    ui.radio_value(&mut rule.kind, ForwardKind::Local, "Local (-L)");
                    ui.radio_value(&mut rule.kind, ForwardKind::Remote, "Remote (-R)");
                    ui.radio_value(&mut rule.kind, ForwardKind::Dynamic, "Dynamic (-D, SOCKS5 proxy)");
                });
                let (a, b) = if rule.kind == ForwardKind::Remote { ("Listen on the server", "Destination (from this PC)") } else { ("Listen on this PC", "Destination (from the server)") };
                widgets::label_row(ui, a, |ui| {
                    widgets::text_field(ui, &mut rule.bind_addr, "127.0.0.1", 200.0);
                    ui.add(egui::DragValue::new(&mut rule.bind_port).range(1..=65535));
                });
                if rule.kind == ForwardKind::Dynamic {
                    widgets::note(ui, Icon::INFO, p.info, &format!("Set a browser or program to use the SOCKS5 proxy {}:{}. Its connections then go out from the server, which also looks up the names.", rule.bind_addr, rule.bind_port));
                } else {
                    widgets::label_row(ui, b, |ui| {
                        widgets::text_field(ui, &mut rule.dest_host, "127.0.0.1", 200.0);
                        ui.add(egui::DragValue::new(&mut rule.dest_port).range(1..=65535));
                    });
                }
                crate::ui::widgets::check(ui, &mut rule.with_terminal, "Start together with the host's first terminal tab");
                if rule.kind != ForwardKind::Remote && rule.bind_addr != "127.0.0.1" && rule.bind_addr != "localhost" {
                    widgets::note(ui, Icon::WARNING, p.warn, "Listening on an address other than 127.0.0.1 lets other computers on your network use this tunnel.");
                }
                let (ok, cancel) = buttons(ui, "Save", !rule.host_id.is_empty(), false);
                if ok {
                    let r = rule.clone();
                    // A tunnel that runs with the old settings would no longer match the page.
                    app.forwards.remove(&r.id);
                    match app.store.forwards.iter_mut().find(|f| f.id == r.id) {
                        Some(f) => *f = r,
                        None => app.store.forwards.push(r),
                    }
                    app.save_store();
                    keep = false;
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
        Dialog::MasterPassword { remove, pw1, pw2, error } => {
            let esc = widgets::modal(ctx, "master", 480.0, |ui| {
                if *remove {
                    widgets::modal_title(ui, "Remove the master password?");
                    widgets::para(ui, "The keychain will be protected by your Windows account only (DPAPI).");
                } else {
                    widgets::modal_title(ui, "Master password");
                    widgets::para(ui, "The keychain is then encrypted with a key made from this password (Argon2id, XChaCha20-Poly1305), and HostForge asks for it at every start. If you forget it, the saved passwords, keys and history cannot be recovered.");
                    widgets::password_field(ui, pw1, "New master password (8+ characters)", f32::INFINITY);
                    widgets::password_field(ui, pw2, "Repeat it", f32::INFINITY);
                }
                if let Some(e) = error.as_ref() {
                    ui.label(RichText::new(e.as_str()).color(p.danger));
                }
                let (ok, cancel) = buttons(ui, if *remove { "Remove" } else { "Set master password" }, *remove || !pw1.is_empty(), *remove);
                if ok {
                    let res = if *remove {
                        app.vault.as_mut().map(|v| v.set_master_password(None, crate::crypto::KdfParams::STRONG))
                    } else if **pw1 != **pw2 {
                        Some(Err("The two passwords differ.".to_string()))
                    } else {
                        app.vault.as_mut().map(|v| v.set_master_password(Some(pw1), crate::crypto::KdfParams::STRONG))
                    };
                    match res {
                        Some(Ok(())) => {
                            app.toast(ctx, if *remove { "Master password removed" } else { "Master password set" }, false);
                            keep = false;
                        }
                        Some(Err(e)) => *error = Some(e),
                        None => keep = false,
                    }
                }
                keep &= !cancel;
            });
            keep &= !esc;
        }
    }
    if keep && app.dialog.is_none() {
        app.dialog = Some(d);
    }
}

/// Adds the chosen imported hosts, their key files and jump hosts.
fn apply_import(app: &mut App, items: &[Imported], checked: &[bool]) -> String {
    let mut added = 0;
    let mut keys_added = 0;
    let mut skipped_keys = Vec::new();
    let mut alias_ids: Vec<(String, String)> = Vec::new();
    let mut pending_jumps: Vec<(String, Vec<String>)> = Vec::new();
    for (it, _) in items.iter().zip(checked).filter(|(_, c)| **c) {
        if let Some(existing) = app.store.hosts.iter().find(|h| h.address.eq_ignore_ascii_case(&it.host.address) && h.port == it.host.port && h.username == it.host.username) {
            alias_ids.push((it.alias.clone(), existing.id.clone()));
            continue;
        }
        let mut h = it.host.clone();
        h.id = crate::model::new_id();
        if let Some(path) = it.identity_file.as_ref().filter(|p| {
            let local = crate::import::is_local_key_path(p);
            if !local {
                skipped_keys.push(p.display().to_string());
            }
            local
        }) {
            match std::fs::read_to_string(path).map(Zeroizing::new) {
                Ok(text) => {
                    let name = path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| "imported".into());
                    match keys::import(&text, &name, None) {
                        Ok(entry) => {
                            let existing = app.vault_data().and_then(|d| d.keys.iter().find(|k| k.fingerprint == entry.fingerprint)).map(|k| k.id.clone());
                            let id = match existing {
                                Some(id) => id,
                                None => {
                                    let id = entry.id.clone();
                                    if let Some(v) = &mut app.vault {
                                        v.data.keys.push(entry);
                                    }
                                    keys_added += 1;
                                    id
                                }
                            };
                            h.key_id = Some(id);
                        }
                        Err(_) => {
                            skipped_keys.push(name);
                            h.auth = AuthMethod::Password;
                        }
                    }
                }
                Err(_) => {
                    // The key file may be missing; fall back to the agent.
                    h.auth = AuthMethod::Agent;
                }
            }
        }
        alias_ids.push((it.alias.clone(), h.id.clone()));
        if !it.jump.is_empty() {
            pending_jumps.push((h.id.clone(), it.jump.clone()));
        }
        if !h.group.is_empty() && !app.store.groups.contains(&h.group) {
            app.store.groups.push(h.group.clone());
        }
        app.store.hosts.push(h);
        added += 1;
    }
    for (host_id, jumps) in pending_jumps {
        added += link_jumps(&mut app.store, &host_id, &jumps, &alias_ids);
    }
    app.store.hosts.sort_by_key(|h| h.display_name().to_lowercase());
    app.save_store();
    app.save_vault();
    let mut msg = format!("Imported {added} host(s) and {keys_added} key(s).");
    if !skipped_keys.is_empty() {
        msg.push_str(&format!(" Could not read: {}. Import those keys on the Keychain page.", skipped_keys.join(", ")));
    }
    msg
}

/// Connects a host to its ProxyJump list (`a,b` = through a, then b). Hops that
/// are not saved yet are added. Returns how many were.
fn link_jumps(store: &mut Store, host_id: &str, jumps: &[String], alias_ids: &[(String, String)]) -> usize {
    let mut added = 0;
    let mut before: Option<String> = None;
    for jump in jumps {
        let known = alias_ids.iter().find(|(a, _)| a == jump).map(|(_, id)| id.clone()).or_else(|| store.hosts.iter().find(|h| &h.name == jump).map(|h| h.id.clone()));
        let id = match known {
            // A saved hop that already goes the same way (or directly, when it is first) is used as it is.
            Some(id) if before.is_none() || store.host(&id).is_some_and(|h| h.jump == before) => id,
            known => {
                let mut j = match known.and_then(|id| store.host(&id).cloned()) {
                    Some(h) => Host { id: crate::model::new_id(), name: format!("{} (jump)", h.display_name()), ..h },
                    None => {
                        let (username, address, port) = crate::import::parse_destination(jump);
                        Host { name: jump.clone(), address, username, port, group: "Imported".into(), ..Default::default() }
                    }
                };
                j.jump = before.clone();
                let id = j.id.clone();
                store.hosts.push(j);
                added += 1;
                id
            }
        };
        before = Some(id);
    }
    if let (Some(last), Some(h)) = (before.filter(|b| b != host_id), store.host_mut(host_id)) {
        h.jump = Some(last);
    }
    added
}

fn certificate_facts(ui: &mut egui::Ui, p: &Palette, c: &crate::files::certs::CertInfo) {
    let day = |t: i64| crate::files::time::show(t).split(' ').next().unwrap_or_default().to_string();
    egui::Grid::new("certificate").num_columns(2).spacing([14.0, 4.0]).show(ui, |ui| {
        let names = c.names.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
        for (k, v) in [("Issued to", c.subject.clone()), ("Names", names), ("Issued by", if c.self_signed() { "itself (self-signed)".into() } else { c.issuer.clone() }), ("Valid", format!("{} to {}", day(c.from), day(c.until)))] {
            if !v.is_empty() {
                ui.label(RichText::new(k).color(p.muted));
                ui.add(egui::Label::new(v).wrap());
                ui.end_row();
            }
        }
    });
    ui.add_space(4.0);
    ui.label(RichText::new("SHA-256 fingerprint").color(p.muted));
    widgets::mono(ui, &c.fingerprint());
}

fn certificate_prompt(ctx: &egui::Context, p: &Palette, host: &str, port: u16, c: &crate::files::certs::CertProblem, verified: &mut bool, done: &mut Option<Answer>) {
    widgets::modal(ctx, "prompt", 580.0, |ui| {
        if let Some(old) = &c.changed_from {
            egui::Frame::new().fill(p.danger).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(Icon::WARNING.with("THE SERVER'S CERTIFICATE HAS CHANGED")).font(semibold(17.0)).color(egui::Color32::WHITE));
                ui.label(RichText::new("Someone could be intercepting this connection, or the certificate was renewed. HostForge has not signed in, and your password was not sent.").color(egui::Color32::WHITE));
            });
            ui.add_space(8.0);
            widgets::para(ui, &format!("Server {host}:{port}"));
            if c.public {
                widgets::para(ui, "Windows trusts the new certificate: it was issued by a known authority for this name. That usually means the server got a proper certificate.");
            }
            ui.label(RichText::new("Trusted until now").color(p.muted));
            widgets::mono(ui, &crate::files::certs::CertInfo { sha256: old.clone(), ..Default::default() }.fingerprint());
            ui.add_space(4.0);
        } else {
            widgets::modal_title(ui, "Trust this server's certificate?");
            widgets::para(ui, &format!("Windows cannot confirm that {host}:{port} is the real server. {} Continue only if you know this server uses such a certificate, and compare the fingerprint with its administrator.", c.reason));
            ui.add_space(6.0);
        }
        certificate_facts(ui, p, &c.info);
        ui.add_space(8.0);
        let changed = c.changed_from.is_some();
        if changed {
            crate::ui::widgets::check(ui, verified, "I checked the new fingerprint with the server's administrator, and the change is expected");
            ui.add_space(8.0);
        }
        ui.horizontal(|ui| {
            if changed && widgets::danger_button(ui, "Accept the new certificate and connect", *verified).clicked() {
                *done = Some(Answer::Yes);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !changed && widgets::primary_button(ui, "Trust and connect", true).clicked() {
                    *done = Some(Answer::Yes);
                }
                let no = if changed { widgets::primary_button(ui, "Disconnect", true) } else { widgets::button(ui, "Cancel") };
                if no.clicked() {
                    *done = Some(Answer::No);
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxyjump_list_becomes_a_chain_in_the_right_order() {
        let mut s = Store::default();
        s.hosts.push(Host { id: "t".into(), name: "target".into(), ..Default::default() });
        s.hosts.push(Host { id: "a".into(), name: "outer".into(), ..Default::default() });
        let n = link_jumps(&mut s, "t", &["outer".into(), "me@middle.test:2200".into()], &[("outer".into(), "a".into())]);
        assert_eq!(n, 1);
        let chain = s.jump_chain("t").unwrap();
        assert_eq!(chain.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["outer", "me@middle.test:2200"]);
        assert_eq!((chain[1].username.as_str(), chain[1].port), ("me", 2200));
        // A single jump host is linked directly.
        s.hosts.push(Host { id: "u".into(), name: "other".into(), ..Default::default() });
        assert_eq!(link_jumps(&mut s, "u", &["outer".into()], &[]), 0);
        assert_eq!(s.host("u").unwrap().jump.as_deref(), Some("a"));
    }
}
