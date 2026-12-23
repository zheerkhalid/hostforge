//! Compares a folder of this PC with one on a server and lists what would have
//! to be done to make them equal. Nothing is changed here: the user sees the
//! list first and can untick every line.

use super::error::{FsError, Result};
use super::ops::{Found, Progress, Tree, MAX_DEPTH};
use super::path::{join, local_child, Masks};
use super::transfer::{NewJob, Rule, Stamp};
use super::types::{Entry, FileKind};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Upload,
    Download,
    Both,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub direction: Direction,
    pub by_time: bool,
    pub by_size: bool,
    /// Also delete what is missing on the source side. Not for `Both`: there it
    /// cannot be known whether a file is new here or was deleted there.
    pub delete: bool,
    /// The server lets us set modified times. Where it does not, an uploaded
    /// file always looks newer there.
    pub times_kept: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { direction: Direction::Upload, by_time: true, by_size: true, delete: false, times_kept: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Upload,
    Download,
    DeleteRemote,
    DeleteLocal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub action: Action,
    /// Path below the compared folder, as named on each side.
    pub local: String,
    pub remote: String,
    pub dir: bool,
    pub here: Option<Stamp>,
    pub there: Option<Stamp>,
    pub why: &'static str,
    /// The tick in front of the line.
    pub on: bool,
}

impl Item {
    pub fn size(&self) -> u64 {
        match self.action {
            Action::Upload => self.here.map_or(0, |s| s.size),
            Action::Download => self.there.map_or(0, |s| s.size),
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub items: Vec<Item>,
    /// What was left out, and why.
    pub notes: Vec<(String, String)>,
    pub equal: usize,
}

/// Reads a folder tree of this PC. Links are reported but never followed.
pub fn scan_local(root: &Path, masks: &Masks, pr: &Progress) -> Result<Tree> {
    let mut t = Tree::default();
    let mut dirs = vec![(String::new(), root.to_path_buf(), 0)];
    while let Some((rel, dir, depth)) = dirs.pop() {
        let list = match super::local::list(&dir) {
            Ok(l) => l,
            Err(e) if rel.is_empty() => return Err(e),
            Err(e) => {
                t.unread.push((rel, e.message));
                continue;
            }
        };
        for e in list {
            if pr.cancel.load(Ordering::Relaxed) {
                return Err(FsError::cancelled());
            }
            let r = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if masks.excludes(&r, e.is_dir()) {
                continue;
            }
            pr.count.fetch_add(1, Ordering::Relaxed);
            if e.is_dir() {
                if depth < MAX_DEPTH {
                    dirs.push((r.clone(), dir.join(&e.name), depth + 1));
                } else {
                    t.unread.push((r.clone(), "The folders are nested too deeply.".into()));
                }
            }
            t.items.push(Found { rel: r, entry: e });
        }
    }
    Ok(t)
}

/// Where a path of the server would be on this PC, if Windows allows it.
pub fn local_path(root: &Path, rel: &str) -> Option<PathBuf> {
    rel.split('/').try_fold(root.to_path_buf(), |d, part| local_child(&d, part))
}

fn below(set: &HashSet<String>, rel: &str) -> bool {
    set.contains(rel) || rel.char_indices().any(|(i, c)| c == '/' && set.contains(&rel[..i]))
}

fn stamp(e: &Entry) -> Stamp {
    Stamp { size: e.size, mtime: e.mtime, step: e.mtime_step }
}

pub fn plan(local: &Tree, remote: &Tree, o: &Options) -> Plan {
    let mut p = Plan::default();
    // Everything below these is left alone.
    let mut closed_l: HashSet<String> = HashSet::new();
    let mut closed_r: HashSet<String> = HashSet::new();
    for (rel, why) in &local.unread {
        p.notes.push((rel.clone(), format!("This PC: {why}")));
        closed_l.insert(rel.clone());
        closed_r.insert(rel.clone());
    }
    for (rel, why) in &remote.unread {
        p.notes.push((rel.clone(), format!("Server: {why}")));
        closed_l.insert(rel.clone());
        closed_r.insert(rel.clone());
    }
    if local.cut || remote.cut {
        p.notes.push((String::new(), "There are more files than HostForge can compare at once. Choose a smaller folder.".into()));
        return p;
    }

    // Windows does not tell `Readme` from `README`; the server does.
    let mut lower: HashMap<String, Vec<&Found>> = HashMap::new();
    for f in &remote.items {
        lower.entry(f.rel.to_lowercase()).or_default().push(f);
    }
    let mut paired: HashSet<&str> = HashSet::new();
    let mut l_items: Vec<&Found> = local.items.iter().collect();
    l_items.sort_by(|a, b| a.rel.cmp(&b.rel));
    // Server names of local folders whose spelling differs there.
    let mut spelled: HashMap<&str, &str> = HashMap::new();
    let there_name = |spelled: &HashMap<&str, &str>, rel: &str| -> String {
        match rel.rsplit_once('/') {
            Some((d, n)) => {
                let mut d = d;
                let mut tail = vec![n];
                loop {
                    if let Some(x) = spelled.get(d) {
                        tail.push(x);
                        break;
                    }
                    match d.rsplit_once('/') {
                        Some((a, b)) => {
                            tail.push(b);
                            d = a;
                        }
                        None => {
                            tail.push(d);
                            break;
                        }
                    }
                }
                tail.reverse();
                tail.join("/")
            }
            None => rel.to_string(),
        }
    };

    for l in l_items {
        if below(&closed_l, &l.rel) {
            continue;
        }
        if l.entry.is_link() && l.entry.to_dir {
            p.notes.push((l.rel.clone(), "A link to a folder is not followed.".into()));
            closed_l.insert(l.rel.clone());
            closed_r.insert(l.rel.clone());
            continue;
        }
        let cand = lower.get(&l.rel.to_lowercase());
        let r = cand.and_then(|c| c.iter().find(|r| r.rel == l.rel).or(c.first()).copied());
        match r {
            Some(r) => {
                paired.insert(&r.rel);
                if r.rel != l.rel {
                    spelled.insert(&l.rel, &r.rel);
                }
                pair(l, r, o, &mut p, &mut closed_l, &mut closed_r);
            }
            None => {
                let remote = there_name(&spelled, &l.rel);
                let base = Item { action: Action::Upload, local: l.rel.clone(), remote, dir: l.entry.is_dir(), here: Some(stamp(&l.entry)), there: None, why: "Only on this PC", on: true };
                match o.direction {
                    Direction::Upload | Direction::Both => p.items.push(base),
                    Direction::Download if o.delete => p.items.push(Item { action: Action::DeleteLocal, why: "Not on the server", ..base }),
                    Direction::Download => {}
                }
            }
        }
    }
    let here_dirs: HashMap<&str, &str> = spelled.iter().map(|(a, b)| (*b, *a)).collect();
    let mut new_here: HashSet<String> = HashSet::new();
    let mut r_items: Vec<&Found> = remote.items.iter().collect();
    r_items.sort_by(|a, b| a.rel.cmp(&b.rel));
    for r in r_items {
        if paired.contains(r.rel.as_str()) || below(&closed_r, &r.rel) {
            continue;
        }
        let close = |p: &mut Plan, closed: &mut HashSet<String>, why: &str| {
            p.notes.push((r.rel.clone(), why.into()));
            closed.insert(r.rel.clone());
        };
        if r.entry.kind == FileKind::Other || (r.entry.is_link() && r.entry.to_dir) {
            close(&mut p, &mut closed_r, if r.entry.is_link() { "A link to a folder is not followed." } else { "Not a regular file." });
            continue;
        }
        let local = there_name(&here_dirs, &r.rel);
        let base = Item { action: Action::Download, local, remote: r.rel.clone(), dir: r.entry.is_dir(), here: None, there: Some(stamp(&r.entry)), why: "Only on the server", on: true };
        if o.direction == Direction::Upload {
            if o.delete {
                p.items.push(Item { action: Action::DeleteRemote, why: "Not on this PC", ..base });
            }
            continue;
        }
        if local_path(Path::new("x"), &r.rel).is_none() {
            close(&mut p, &mut closed_r, "Windows does not allow this name.");
        } else if lower.get(&r.rel.to_lowercase()).is_some_and(|c| c.iter().any(|x| paired.contains(x.rel.as_str()))) || !new_here.insert(r.rel.to_lowercase()) {
            close(&mut p, &mut closed_r, "Another item has the same name except for capital letters. Windows cannot keep both.");
        } else {
            p.items.push(base);
        }
    }
    // Contents before their folder when deleting, folders first otherwise.
    p.items.sort_by(|a, b| {
        let del = |i: &Item| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote);
        del(a).cmp(&del(b)).then_with(|| if del(a) { b.remote.cmp(&a.remote) } else { a.remote.cmp(&b.remote) })
    });
    p
}

fn pair(l: &Found, r: &Found, o: &Options, p: &mut Plan, closed_l: &mut HashSet<String>, closed_r: &mut HashSet<String>) {
    let (a, b) = (&l.entry, &r.entry);
    if a.is_dir() && b.is_dir() {
        return;
    }
    if a.is_dir() || b.is_dir() || (b.is_link() && b.to_dir) || b.kind == FileKind::Other {
        p.notes.push((l.rel.clone(), if b.is_link() { "A link to a folder is not followed." } else { "A file on one side and a folder on the other." }.into()));
        closed_l.insert(l.rel.clone());
        closed_r.insert(r.rel.clone());
        return;
    }
    let slack = a.mtime_step.max(b.mtime_step).max(2) as i64;
    let newer = match (a.mtime, b.mtime) {
        (Some(x), Some(y)) if (x - y).abs() > slack - (slack > 2) as i64 => (x - y).signum(),
        _ => 0,
    };
    let sizes = a.size != b.size;
    let same_but_time = !sizes && !o.times_kept;
    let time = o.by_time && !same_but_time && newer != 0;
    let size = o.by_size && sizes;
    let item = |action, why, on| Item { action, local: l.rel.clone(), remote: r.rel.clone(), dir: false, here: Some(stamp(a)), there: Some(stamp(b)), why, on };
    let made = match o.direction {
        Direction::Upload if time && newer > 0 => Some(item(Action::Upload, "Newer on this PC", true)),
        Direction::Upload if size => Some(item(Action::Upload, if newer < 0 { "Different size, but newer on the server" } else { "Different size" }, newer >= 0)),
        Direction::Download if time && newer < 0 => Some(item(Action::Download, "Newer on the server", true)),
        Direction::Download if size => Some(item(Action::Download, if newer > 0 { "Different size, but newer on this PC" } else { "Different size" }, newer <= 0)),
        Direction::Both if time && newer > 0 => Some(item(Action::Upload, "Newer on this PC", true)),
        Direction::Both if time && newer < 0 => Some(item(Action::Download, "Newer on the server", true)),
        // Nothing tells which one is right.
        Direction::Both if size => Some(item(Action::Upload, "Different size, same time", false)),
        _ => None,
    };
    match made {
        Some(i) => p.items.push(i),
        None => p.equal += 1,
    }
}

/// The ticked lines as work: transfers for the queue, and deletions.
#[derive(Debug, Default)]
pub struct Steps {
    pub jobs: Vec<NewJob>,
    /// (path, folder, what the preview showed)
    pub delete_remote: Vec<(String, bool, Stamp)>,
    pub delete_local: Vec<(PathBuf, bool, Stamp)>,
}

pub fn steps(p: &Plan, local: &Path, remote: &str) -> Steps {
    let mut s = Steps::default();
    for i in p.items.iter().filter(|i| i.on) {
        let Some(l) = local_path(local, &i.local) else { continue };
        let r = i.remote.split('/').fold(remote.to_string(), |d, n| join(&d, n));
        match i.action {
            Action::Upload | Action::Download => {
                let up = i.action == Action::Upload;
                s.jobs.push(NewJob {
                    up,
                    local: l,
                    remote: r,
                    folder: i.dir,
                    size: i.size(),
                    // Only what the preview showed is replaced; if the file
                    // changed since, the queue asks.
                    rule: Rule::Ask,
                    expect: if i.dir { None } else if up { i.there } else { i.here },
                    alone: true,
                    edit: None,
                });
            }
            Action::DeleteRemote => s.delete_remote.push((r, i.dir, i.there.unwrap_or_default())),
            Action::DeleteLocal => s.delete_local.push((l, i.dir, i.here.unwrap_or_default())),
        }
    }
    s
}

/// Files go to the Recycle Bin, folders are removed only when empty.
pub fn delete_local(list: &[(PathBuf, bool, Stamp)]) -> super::ops::Outcome {
    let mut o = super::ops::Outcome::default();
    let mut files = Vec::new();
    for (p, dir, was) in list {
        if *dir {
            continue;
        }
        match std::fs::symlink_metadata(super::path::long(p)) {
            Ok(m) if was.same(&super::local::entry(String::new(), p, &m)) => files.push(p.clone()),
            Ok(_) => o.failed.push((p.display().to_string(), "It changed after the preview and was left alone.".into())),
            Err(_) => {}
        }
    }
    for c in files.chunks(200) {
        match super::local::recycle(c) {
            Ok(()) => o.done += c.len() as u64,
            Err(e) => o.failed.push((c[0].display().to_string(), e.message)),
        }
    }
    for (p, _, _) in list.iter().filter(|x| x.1) {
        match std::fs::remove_dir(super::path::long(p)) {
            Ok(()) => o.done += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => o.failed.push((p.display().to_string(), "The folder is not empty: something in it was left out of the comparison.".into())),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(rel: &str, size: u64, t: i64) -> Found {
        let kind = if rel.ends_with('/') { FileKind::Dir } else { FileKind::File };
        let rel = rel.trim_end_matches('/').to_string();
        Found { entry: Entry { name: super::super::path::name_of(&rel).into(), kind, size, mtime: Some(t), mtime_step: 1, ..Default::default() }, rel }
    }
    fn tree(v: Vec<Found>) -> Tree {
        Tree { items: v, ..Default::default() }
    }
    fn show(p: &Plan) -> Vec<String> {
        p.items.iter().map(|i| format!("{}{:?} {}", if i.on { "" } else { "-" }, i.action, i.remote)).collect()
    }

    #[test]
    fn directions() {
        let l = tree(vec![f("a", 1, 100), f("new", 2, 900), f("d/", 0, 1), f("d/x", 3, 5), f("both", 5, 50), f("odd", 1, 70)]);
        let r = tree(vec![f("a", 1, 101), f("new", 2, 100), f("gone/", 0, 1), f("gone/y", 4, 5), f("both", 5, 500), f("odd", 2, 70)]);
        let mut o = Options::default();
        assert_eq!(show(&plan(&l, &r, &o)), ["Upload d", "Upload d/x", "Upload new", "Upload odd"]);
        o.delete = true;
        assert_eq!(show(&plan(&l, &r, &o))[4..], ["DeleteRemote gone/y", "DeleteRemote gone"]);
        o.direction = Direction::Both;
        assert_eq!(show(&plan(&l, &r, &o)), ["Download both", "Upload d", "Upload d/x", "Download gone", "Download gone/y", "Upload new", "-Upload odd"], "never deletes");
        o.direction = Direction::Download;
        assert_eq!(show(&plan(&l, &r, &o)), ["Download both", "Download gone", "Download gone/y", "Download odd", "DeleteLocal d/x", "DeleteLocal d"]);
        // Uploads get a new time on some servers: equal size then means equal.
        o = Options { direction: Direction::Both, times_kept: false, ..Default::default() };
        assert_eq!(show(&plan(&l, &r, &o)), ["Upload d", "Upload d/x", "Download gone", "Download gone/y", "-Upload odd"]);
    }

    #[test]
    fn coarse_times() {
        let l = tree(vec![f("a", 1, 100_000), f("b", 1, 190_000)]);
        let mut r = tree(vec![f("a", 1, 99_960), f("b", 1, 100_000)]);
        r.items[0].entry.mtime_step = 60;
        r.items[1].entry.mtime_step = 86_400;
        assert_eq!(show(&plan(&l, &r, &Options::default())), ["Upload b"]);
    }

    #[test]
    fn unread_folders_are_left_alone() {
        let l = tree(vec![f("d/", 0, 1), f("d/x", 3, 5)]);
        let mut r = tree(vec![f("d/", 0, 1)]);
        r.unread.push(("d".into(), "Permission denied".into()));
        let o = Options { direction: Direction::Download, delete: true, ..Default::default() };
        let p = plan(&l, &r, &o);
        assert!(p.items.is_empty(), "x may well exist there: {:?}", p.items);
        assert_eq!(p.notes.len(), 1);
    }

    #[test]
    fn names_and_kinds() {
        let l = tree(vec![f("Docs/", 0, 1), f("Docs/new.txt", 1, 1), f("x", 1, 1), f("k/", 0, 1), f("k/in", 1, 1)]);
        let r = tree(vec![f("docs/", 0, 1), f("X", 1, 1), f("k", 9, 1), f("A.txt", 1, 1), f("a.txt", 1, 1), f("con", 1, 1), f("we:ird/", 0, 1), f("we:ird/f", 1, 1)]);
        let p = plan(&l, &r, &Options { direction: Direction::Both, ..Default::default() });
        // The file goes into the folder as it is spelled on the server.
        assert_eq!(show(&p), ["Download A.txt", "Upload docs/new.txt"]);
        assert_eq!(p.items[1].local, "Docs/new.txt");
        assert_eq!(p.notes.len(), 4, "{:?}", p.notes);
        let s = steps(&p, Path::new(r"C:\t"), "/srv");
        assert_eq!(s.jobs[1].remote, "/srv/docs/new.txt");
        assert_eq!(s.jobs[1].local, Path::new(r"C:\t\Docs\new.txt"));
    }

    #[test]
    fn many_files_are_planned_quickly() {
        let v: Vec<Found> = (0..100_000).map(|i| f(&format!("d{}/file{i}", i % 100), 1, i)).collect();
        let t = std::time::Instant::now();
        let p = plan(&tree(v.clone()), &tree(v), &Options::default());
        assert_eq!((p.items.len(), p.equal), (0, 100_000));
        assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
    }

    #[test]
    fn local_scan_and_delete_guard() {
        let d = crate::testserver::temp_dir("sync-local");
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/f.txt"), "x").unwrap();
        std::fs::write(d.join("skip.tmp"), "x").unwrap();
        let mut t = scan_local(&d, &Masks::parse("*.tmp"), &Progress::default()).unwrap();
        t.items.sort_by(|a, b| a.rel.cmp(&b.rel));
        assert_eq!(t.items.iter().map(|i| i.rel.as_str()).collect::<Vec<_>>(), ["a", "a/b", "a/b/f.txt"]);
        // Changed after the preview: stays. So does the folder around it.
        let o = delete_local(&[(d.join("a/b/f.txt"), false, Stamp { size: 99, mtime: Some(1), step: 1 }), (d.join("a/b"), true, Stamp::default())]);
        assert_eq!((o.done, o.failed.len()), (0, 2));
        assert!(d.join("a/b/f.txt").exists());
        crate::testserver::remove_dir(&d);
    }
}
