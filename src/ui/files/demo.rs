//! Invented files, transfers and answers for `--demo` and screenshots.
//! Nothing here touches the disk or the network.

use super::dialogs::{Dialog, Find, NameFor};
use super::{Bottom, FilesView, Link};
use crate::files::error::{FsError, Kind};
use crate::files::log::{ConnLog, Dir};
use crate::files::ops::Found;
use crate::files::sync::{Action, Item, Plan};
use crate::files::transfer::{Ask, Job, Row, RowState, SiteState, Stamp, Summary};
use crate::files::types::{Caps, Entry, FileKind};
use std::sync::{Arc, OnceLock};

const T: i64 = 1_766_000_000;

fn dir(name: &str, ago: i64) -> Entry {
    Entry { name: name.into(), kind: FileKind::Dir, to_dir: true, mtime: Some(T - ago * 3571), perms: Some(0o755), owner: "deploy".into(), group: "www-data".into(), hidden: name.starts_with('.'), ..Default::default() }
}
fn file(name: &str, size: u64, ago: i64) -> Entry {
    Entry { name: name.into(), kind: FileKind::File, size, mtime: Some(T - ago * 3571), perms: Some(if name.ends_with(".sh") { 0o755 } else { 0o644 }), owner: "deploy".into(), group: "www-data".into(), hidden: name.starts_with('.'), ..Default::default() }
}

fn remote(path: &str) -> Vec<Entry> {
    match path {
        "/var/www/app" => {
            let mut v = vec![
                dir("assets", 2),
                dir("config", 60),
                dir("locales", 31),
                dir("node_modules", 400),
                dir("releases", 5),
                dir("uploads", 1),
                file(".env.example", 412, 900),
                file("app.js", 48_210, 3),
                file("backup-2025-12-14.tar.gz", 1_288_490_188, 70),
                file("CHANGELOG.md", 9_120, 50),
                file("deploy.sh", 2_048, 340),
                file("favicon.ico", 15_086, 2100),
                file("index.html", 6_742, 3),
                file("package.json", 1_377, 50),
                file("ڕاپۆرتی ساڵانە.pdf", 842_113, 96),
                file("robots.txt", 68, 2100),
                file("server.log", 7_340_032, 0),
                file("Übersicht 2026.xlsx", 58_880, 120),
            ];
            v.push(Entry { name: "current".into(), kind: FileKind::Link, to_dir: true, link: Some("releases/42".into()), mtime: Some(T - 9000), perms: Some(0o777), owner: "deploy".into(), group: "www-data".into(), ..Default::default() });
            v
        }
        "/" => ["etc", "home", "srv", "tmp", "usr", "var"].map(|n| dir(n, 900)).to_vec(),
        "/var" => ["backups", "lib", "log", "www"].map(|n| dir(n, 300)).to_vec(),
        "/var/www" => vec![dir("app", 1), dir("static", 600), file("deploy.sh", 612, 200)],
        _ => vec![file("readme.txt", 1_204, 30), file("notes.md", 5_311, 12)],
    }
}

fn local(path: &str) -> Vec<Entry> {
    let strip = |mut e: Entry| {
        e.perms = None;
        e.owner.clear();
        e
    };
    match path {
        r"D:\Projects\app" => vec![dir("assets", 1), dir("config", 60), dir("docs", 22), dir("locales", 31), dir("src", 0), file("app.js", 49_004, 0), file("CHANGELOG.md", 9_744, 0), file("deploy.sh", 2_048, 340), file("index.html", 6_742, 3), file("package.json", 1_377, 50), file("release notes.docx", 31_744, 8), file("وێنەکان.zip", 18_350_080, 44)],
        r"D:\Projects" => vec![dir("app", 0), dir("website", 80), dir("tools", 500)],
        _ => vec![file("readme.txt", 1_204, 30)],
    }
    .into_iter()
    .map(strip)
    .collect()
}

pub fn fill(v: &mut FilesView) {
    v.link = Link::Ready;
    v.caps = Caps { chmod: true, set_mtime: true, resume_up: true, resume_down: true, encrypted: v.host.protocol != crate::model::Protocol::Ftp, rename_replaces: true, sees_links: true };
    v.host.files.bookmarks = vec!["/var/www/app".into(), "/var/log".into()];
    v.left.set(r"D:\Projects\app".into(), local(r"D:\Projects\app"), 0.0);
    v.right.set("/var/www/app".into(), remote("/var/www/app"), 0.0);
    v.left.select_names(&["app.js", "CHANGELOG.md"]);
    v.right.back.push("/var/www".into());
}

pub fn open(v: &mut FilesView, right: bool, p: &str) {
    let e = if right { remote(if p == "~" { "/var/www/app" } else { p }) } else { local(p) };
    let p = if p == "~" { "/var/www/app" } else { p };
    v.landed(right, p.to_string(), e, 0.0);
}

fn job(id: u64, up: bool, name: &str, size: u64) -> Job {
    Job { id, site: "web1".into(), up, local: std::path::Path::new(r"D:\Projects\app").join(name.replace('/', "\\")), remote: format!("/var/www/app/{name}"), size, ..Default::default() }
}

pub struct Queue {
    queue: Vec<Row>,
    failed: Vec<Row>,
    done: Vec<Row>,
    pub ask: Option<Ask>,
}

impl Queue {
    pub fn new(ask: bool) -> Queue {
        let row = |job, state, done, speed, note: Option<&str>| Row { job, state, done, speed, note: note.map(String::from) };
        let queue = vec![
            row(job(1, false, "backup-2025-12-14.tar.gz", 1_288_490_188), RowState::Active, 811_748_818, 11_744_051.0, None),
            row(job(2, true, "وێنەکان.zip", 18_350_080), RowState::Active, 5_872_025, 2_306_867.0, None),
            row(job(3, true, "app.js", 49_004), RowState::Asking, 0, 0.0, None),
            row(job(4, true, "assets/hero-large.webp", 2_411_724), RowState::Waiting, 0, 0.0, None),
            row(job(5, true, "assets/fonts/inter.woff2", 98_304), RowState::Waiting, 0, 0.0, None),
            row(job(6, false, "uploads/scan-0093.tif", 88_080_384), RowState::Retry(14), 0, 0.0, Some("The connection was lost.")),
            row(job(7, true, "docs/handbook.pdf", 5_242_880), RowState::Paused, 0, 0.0, None),
        ];
        let failed = vec![row(job(8, true, "config/production.json", 2_210), RowState::Failed, 0, 0.0, Some("The server does not allow writing here. Check the folder's permissions or sign in as another user.")), row(job(9, false, "uploads/private.key", 0), RowState::Failed, 0, 0.0, Some("The server does not allow reading this file."))];
        let done = vec![row(job(10, true, "index.html", 6_742), RowState::Done, 0, 0.0, None), row(job(11, true, "CHANGELOG.md", 9_744), RowState::Done, 0, 0.0, None), row(job(12, false, "deploy.sh", 2_048), RowState::Skipped, 0, 0.0, Some("The sizes are equal."))];
        let ask = ask.then(|| Ask { job: job(3, true, "app.js", 49_004), source: file("app.js", 49_004, 0), target: file("app.js", 48_210, 3), why: None });
        Queue { queue, failed, done, ask }
    }
    pub fn summary(&self) -> Summary {
        Summary { active: 2, waiting: 3, paused: 1, asking: 1, failed: self.failed.len(), done: self.done.len(), up: 2_306_867.0, down: 11_744_051.0, bytes_left: 596_000_000, sites: Vec::<SiteState>::new(), ..Default::default() }
    }
    pub fn rows(&self, b: Bottom, r: std::ops::Range<usize>) -> Vec<Row> {
        let l = match b {
            Bottom::Queue => &self.queue,
            Bottom::Failed => &self.failed,
            _ => &self.done,
        };
        l.iter().skip(r.start).take(r.len()).cloned().collect()
    }
}

pub fn plan() -> Plan {
    let s = |size, ago: i64| Some(Stamp { size, mtime: Some(T - ago * 3571), step: 1 });
    let i = |action, name: &str, here, there, why, on| Item { action, local: name.into(), remote: name.into(), dir: false, here, there, why, on };
    let mut items = vec![
        i(Action::Upload, "app.js", s(49_004, 0), s(48_210, 3), "newer here", true),
        i(Action::Upload, "CHANGELOG.md", s(9_744, 0), s(9_120, 50), "newer here", true),
        i(Action::Upload, "assets/hero-large.webp", s(2_411_724, 1), None, "new", true),
        i(Action::Upload, "assets/fonts/inter.woff2", s(98_304, 1), None, "new", true),
        i(Action::Upload, "locales/کوردی.json", s(12_902, 5), s(12_466, 31), "newer here", true),
        i(Action::Upload, "src/server.js", s(22_016, 0), None, "new", true),
        i(Action::Upload, "release notes.docx", s(31_744, 8), None, "new", false),
        i(Action::DeleteRemote, "assets/old-banner.png", None, s(733_184, 900), "not on this PC", true),
        i(Action::DeleteRemote, "robots.txt", None, s(68, 2100), "not on this PC", false),
    ];
    items[1].on = true;
    Plan { items, notes: vec![("uploads/aux.txt".into(), "Windows does not allow this name.".into())], equal: 214 }
}

pub fn log() -> Option<Arc<ConnLog>> {
    static L: OnceLock<Arc<ConnLog>> = OnceLock::new();
    Some(
        L.get_or_init(|| {
            let l = ConnLog::default();
            for (d, t) in [
                (Dir::Note, "Connecting to ftp.shop.example, port 21"),
                (Dir::Received, "220 Welcome"),
                (Dir::Sent, "AUTH TLS"),
                (Dir::Received, "234 Proceed with negotiation."),
                (Dir::Note, "Encrypted with TLS 1.3. The certificate is valid."),
                (Dir::Sent, "USER webmaster"),
                (Dir::Received, "331 Please specify the password."),
                (Dir::Sent, "PASS ********"),
                (Dir::Received, "230 Login successful."),
                (Dir::Sent, "MLSD /var/www/app"),
                (Dir::Received, "226 Directory send OK."),
                (Dir::Error, "550 config/production.json: Permission denied"),
            ] {
                l.add(d, t);
            }
            Arc::new(l)
        })
        .clone(),
    )
}

pub fn certificate(changed: bool) -> crate::ssh::Prompt {
    use crate::files::certs::{CertInfo, CertProblem};
    let info = CertInfo { sha256: "3f9a1c07d2b85e6640c1aa97e35bd8127f04c6de91b23a58ef7740d61c9be2a5".into(), subject: "CN=ftp.shop.example".into(), issuer: "CN=ftp.shop.example".into(), names: vec!["ftp.shop.example".into()], from: T - 86_400 * 200, until: T + 86_400 * 165 };
    let old = changed.then(|| "a81be0f4427d95c36e10bb72f8d3c94e05a6171f2cd98b3340ee6a5d27c1f09b".to_string());
    crate::ssh::Prompt::Certificate { host: "ftp.shop.example".into(), port: 21, problem: Box::new(CertProblem { info, reason: "The certificate was not issued by an authority that Windows trusts.".into(), changed_from: old, public: false }) }
}

/// Puts a view in the state a screenshot shows.
pub fn pose(v: &mut FilesView, view: &str) {
    v.bottom = Some(Bottom::Queue);
    match view {
        "files-sync" => {
            v.bottom = None;
            v.dialog = Some(Dialog::Sync(Box::new({
                let mut s = super::sync::Sync::new(v);
                s.opt.delete = true;
                s.preview(plan())
            })));
        }
        "files-sync-options" => v.dialog = Some(Dialog::Sync(Box::new(super::sync::Sync::new(v)))),
        "files-perms" => v.dialog = Some(Dialog::perms(&[dir("uploads", 1)], "/var/www/app")),
        "files-rename" => v.dialog = Some(Dialog::name(NameFor::Rename("index.html".into()), true)),
        "files-delete" => v.dialog = Some(Dialog::Delete { right: true, names: vec!["uploads".into(), "ڕاپۆرتی ساڵانە.pdf".into(), "server.log".into()], folders: 1 }),
        "files-props" => v.dialog = Some(Dialog::Props { entry: file("server.log", 7_340_032, 0), path: "/var/www/app/server.log".into(), right: true, target: None, size: None }),
        "files-find" => {
            let mut f = Find::new("/var/www/app".into());
            f.what = "*.json".into();
            f.found = ["package.json", "config/production.json", "locales/en.json", "locales/کوردی.json"].iter().enumerate().map(|(i, n)| Found { rel: n.to_string(), entry: file(n, 1_377 * (i as u64 + 1), 50) }).collect();
            f.state = "4 found among 1893.".into();
            v.dialog = Some(Dialog::Find(f));
        }
        "files-50000" => {
            v.bottom = None;
            let many = (0..50_000).map(|i| file(&format!("photo {i:05}.jpg"), 1_000 + (i as u64 * 7919) % 9_000_000, (i as i64 * 31) % 9000)).collect();
            v.right.set("/srv/photos".into(), many, 0.0);
        }
        "files-log" => v.bottom = Some(Bottom::Log),
        "files-failed" => v.bottom = Some(Bottom::Failed),
        "files-closed" => {
            v.bottom = None;
            v.link = Link::Closed(FsError::new(Kind::Network, "The connection was lost. Check your network, then connect again.").message);
        }
        _ => {}
    }
}
