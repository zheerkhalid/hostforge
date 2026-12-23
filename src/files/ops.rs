//! Work on whole folder trees of a server: delete, permissions, search, sizes.
//! Links are never followed, so nothing outside the chosen folders is touched.

use super::error::{FsError, Kind, Result};
use super::path::{glob, is_inside, join, name_of, normalize, Masks};
use super::types::{Entry, FileKind, RemoteFs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Deeper than any real folder tree; stops a server that invents endless ones.
pub const MAX_DEPTH: usize = 100;

#[derive(Default)]
pub struct Progress {
    pub count: AtomicU64,
    pub bytes: AtomicU64,
    pub now: Mutex<String>,
    pub cancel: AtomicBool,
}

impl Progress {
    fn step(&self, p: &str) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(FsError::cancelled());
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        *self.now.lock().unwrap() = p.to_string();
        Ok(())
    }
}

/// What went wrong for single items while the rest went on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub done: u64,
    pub failed: Vec<(String, String)>,
}

/// Whether to go on after an error with one item.
fn note(o: &mut Outcome, fs: &dyn RemoteFs, p: &str, e: FsError) -> Result<()> {
    if e.kind == Kind::Cancelled || e.transient() || !fs.usable() {
        return Err(e);
    }
    if o.failed.len() < 1000 {
        o.failed.push((p.to_string(), e.message));
    }
    Ok(())
}

/// Refuses paths whose deletion could only be a mistake.
pub fn deletable(p: &str) -> Result<()> {
    if normalize(p) == "/" || !p.starts_with('/') {
        return Err(FsError::new(Kind::Denied, "The top folder of the server is not deleted."));
    }
    Ok(())
}

/// Deletes files, and folders with everything in them. A link is removed
/// itself; what it leads to stays.
pub async fn delete(fs: &mut dyn RemoteFs, paths: &[String], pr: &Progress) -> Result<Outcome> {
    let mut o = Outcome::default();
    for p in paths {
        deletable(p)?;
        // Look again: what the list showed may have been replaced by a link.
        match fs.stat(p, false).await {
            Ok(Some(e)) => tree_delete(fs, p.clone(), e.kind, pr, &mut o).await?,
            Ok(None) => note(&mut o, fs, p, FsError::new(Kind::NotFound, "It is no longer there."))?,
            Err(e) => note(&mut o, fs, p, e)?,
        }
    }
    Ok(o)
}

async fn tree_delete(fs: &mut dyn RemoteFs, root: String, kind: FileKind, pr: &Progress, o: &mut Outcome) -> Result<()> {
    // (path, is folder, its contents were already handled)
    let mut stack = vec![(root.clone(), kind == FileKind::Dir, false)];
    let base = root.matches('/').count();
    while let Some((p, dir, opened)) = stack.pop() {
        if !dir || opened {
            pr.step(&p)?;
            let r = if dir { fs.rmdir(&p).await } else { fs.unlink(&p).await };
            match r {
                Ok(()) => o.done += 1,
                Err(e) => note(o, fs, &p, e)?,
            }
            continue;
        }
        if p.matches('/').count() - base > MAX_DEPTH {
            note(o, fs, &p, FsError::new(Kind::Other, "The folders are nested too deeply."))?;
            continue;
        }
        if pr.cancel.load(Ordering::Relaxed) {
            return Err(FsError::cancelled());
        }
        // A server may show a link to a folder as a folder. A link can be deleted
        // like a file, a folder cannot; going into the link would delete files
        // somewhere else.
        if !fs.caps().sees_links {
            match fs.unlink(&p).await {
                Ok(()) => {
                    pr.step(&p)?;
                    o.done += 1;
                    continue;
                }
                Err(e) if !fs.usable() => return Err(e),
                Err(_) => {}
            }
        }
        match fs.list(&p).await {
            Ok(l) => {
                stack.push((p.clone(), true, true));
                stack.extend(l.into_iter().map(|e| (join(&p, &e.name), e.is_dir(), false)));
            }
            Err(e) => note(o, fs, &p, e)?,
        }
    }
    Ok(())
}

/// Removes exactly the listed items: files that are still as they were seen, and
/// folders that are empty by then.
pub async fn remove(fs: &mut dyn RemoteFs, list: &[(String, bool, super::transfer::Stamp)], pr: &Progress) -> Result<Outcome> {
    let mut o = Outcome::default();
    for (p, dir, was) in list {
        deletable(p)?;
        pr.step(p)?;
        let r = if *dir {
            fs.rmdir(p).await
        } else {
            match fs.stat(p, false).await {
                Ok(Some(e)) if !e.is_dir() && (e.is_link() || was.same(&e)) => fs.unlink(p).await,
                Ok(Some(_)) => Err(FsError::new(Kind::Other, "It changed after the preview and was left alone.")),
                Ok(None) => continue,
                Err(e) => Err(e),
            }
        };
        match r {
            Ok(()) => o.done += 1,
            Err(e) => note(&mut o, fs, p, e)?,
        }
    }
    Ok(o)
}

/// Sets permissions. `dirs` is used for folders when working recursively.
pub async fn chmod(fs: &mut dyn RemoteFs, paths: &[String], files: u32, dirs: u32, recursive: bool, pr: &Progress) -> Result<Outcome> {
    let mut o = Outcome::default();
    for root in paths {
        let e = match fs.stat(root, false).await {
            Ok(Some(e)) => e,
            Ok(None) => {
                note(&mut o, fs, root, FsError::new(Kind::NotFound, "It is no longer there."))?;
                continue;
            }
            Err(e) => {
                note(&mut o, fs, root, e)?;
                continue;
            }
        };
        let base = root.matches('/').count();
        let mut stack = vec![(root.clone(), e.kind, false)];
        while let Some((p, kind, after)) = stack.pop() {
            // Changing a link would change what it leads to.
            if kind == FileKind::Link && p != *root {
                continue;
            }
            let dir = kind == FileKind::Dir;
            // A folder's own mode comes last: it might take away our access.
            if dir && recursive && !after && p.matches('/').count() - base <= MAX_DEPTH {
                stack.push((p.clone(), kind, true));
                match fs.list(&p).await {
                    Ok(l) => stack.extend(l.into_iter().map(|e| (join(&p, &e.name), e.kind, false))),
                    Err(e) => note(&mut o, fs, &p, e)?,
                }
                continue;
            }
            pr.step(&p)?;
            match fs.chmod(&p, if dir { dirs } else { files }).await {
                Ok(()) => o.done += 1,
                Err(e) => note(&mut o, fs, &p, e)?,
            }
        }
    }
    Ok(o)
}

/// One file or folder below a scanned folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Path from the scanned folder, with `/`.
    pub rel: String,
    pub entry: Entry,
}

#[derive(Clone, Debug, Default)]
pub struct Tree {
    pub items: Vec<Found>,
    /// Folders that could not be read. Nothing is known about their contents.
    pub unread: Vec<(String, String)>,
    /// More was there than HostForge keeps in memory.
    pub cut: bool,
}

const MAX_ITEMS: usize = 2_000_000;

/// Everything below `root`. `keep` decides what is reported; excluded folders
/// are not entered.
pub async fn scan(fs: &mut dyn RemoteFs, root: &str, masks: &Masks, pr: &Progress, mut keep: impl FnMut(&str, &Entry) -> bool + Send) -> Result<Tree> {
    let mut t = Tree::default();
    let mut dirs = vec![(String::new(), 0usize)];
    while let Some((rel, depth)) = dirs.pop() {
        let full = if rel.is_empty() { root.to_string() } else { join(root, &rel) };
        let list = match fs.list(&full).await {
            Ok(l) => l,
            Err(e) if rel.is_empty() || e.transient() || !fs.usable() => return Err(e.context(format!("Could not open {full}"))),
            Err(e) => {
                t.unread.push((rel, e.message));
                continue;
            }
        };
        for e in list {
            let r = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if masks.excludes(&r, e.is_dir()) {
                continue;
            }
            pr.step(&r)?;
            pr.bytes.fetch_add(e.size, Ordering::Relaxed);
            if e.is_dir() {
                if depth < MAX_DEPTH {
                    dirs.push((r.clone(), depth + 1));
                } else {
                    t.unread.push((r.clone(), "The folders are nested too deeply.".into()));
                }
            }
            if keep(&r, &e) {
                if t.items.len() >= MAX_ITEMS {
                    t.cut = true;
                    return Ok(t);
                }
                t.items.push(Found { rel: r, entry: e });
            }
        }
    }
    Ok(t)
}

/// Finds names below `root`: with `*` or `?` the whole name has to match,
/// otherwise any part of it.
pub async fn find(fs: &mut dyn RemoteFs, root: &str, what: &str, pr: &Progress, found: &Mutex<Vec<Found>>) -> Result<Tree> {
    let what = what.trim().to_lowercase();
    let pattern = what.contains(['*', '?']);
    let mut n = 0;
    scan(fs, root, &Masks::default(), pr, move |rel, e| {
        let hit = if pattern { glob(&what, name_of(rel)) } else { name_of(rel).to_lowercase().contains(&what) };
        if hit && n < 10_000 {
            n += 1;
            found.lock().unwrap().push(Found { rel: rel.to_string(), entry: e.clone() });
        }
        false
    })
    .await
}

/// Moves items into another folder of the same server.
pub async fn move_into(fs: &mut dyn RemoteFs, paths: &[String], folder: &str, pr: &Progress) -> Result<Outcome> {
    let mut o = Outcome::default();
    for p in paths {
        pr.step(p)?;
        let to = join(folder, name_of(p));
        if to == *p {
            continue;
        }
        if is_inside(p, folder) {
            note(&mut o, fs, p, FsError::new(Kind::Other, "A folder cannot be moved into itself."))?;
            continue;
        }
        let r = match fs.stat(&to, false).await {
            Ok(Some(_)) => Err(FsError::new(Kind::Exists, format!("{} already has an item with this name.", folder))),
            Ok(None) => fs.rename(p, &to).await,
            Err(e) => Err(e),
        };
        match r {
            Ok(()) => o.done += 1,
            Err(e) => note(&mut o, fs, p, e)?,
        }
    }
    Ok(o)
}
