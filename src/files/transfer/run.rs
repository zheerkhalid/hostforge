//! Moving one file (or preparing one folder). Everything is written to an
//! unfinished copy first, which gets its real name only when it is complete.

use super::job::{Job, Rule, Stamp};
use super::limiter::Limiter;
use crate::files::error::{FsError, Kind, Result};
use crate::files::path::{free_name, join, local_child, long, name_of, parent, partial_name};
use crate::files::types::{Entry, FileKind, Fut, RemoteFs, Sink, Source};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[derive(Default)]
pub struct Meter {
    pub done: AtomicU64,
    pub total: AtomicU64,
    /// Bytes really moved now (without what an earlier try had done).
    pub moved: AtomicU64,
}

pub struct Ctx {
    pub meter: Arc<Meter>,
    pub up: Arc<Limiter>,
    pub down: Arc<Limiter>,
}

pub enum End {
    Done(Option<Entry>),
    /// Not needed; with the reason.
    Skipped(String),
    /// The target exists and the user has to decide.
    Ask { source: Entry, target: Entry, why: Option<String> },
    /// A folder: what is inside, and what was left out.
    Folder(Vec<Job>, Vec<(Job, String)>),
}

struct FromFile<'a> {
    file: tokio::fs::File,
    ctx: &'a Ctx,
    what: String,
}

impl Source for FromFile<'_> {
    fn fill<'b>(&'b mut self, buf: &'b mut [u8]) -> Fut<'b, Result<usize>> {
        Box::pin(async move {
            let n = self.ctx.up.piece(buf.len());
            let n = self.file.read(&mut buf[..n]).await.map_err(|e| FsError::local(&self.what, &e))?;
            self.ctx.up.take(n).await;
            self.ctx.meter.done.fetch_add(n as u64, Ordering::Relaxed);
            self.ctx.meter.moved.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        })
    }
}

struct ToFile<'a> {
    file: tokio::fs::File,
    ctx: &'a Ctx,
    what: String,
}

impl Sink for ToFile<'_> {
    fn put<'b>(&'b mut self, data: &'b [u8]) -> Fut<'b, Result<()>> {
        Box::pin(async move {
            for part in data.chunks(self.ctx.down.piece(data.len().max(1))) {
                self.ctx.down.take(part.len()).await;
                self.file.write_all(part).await.map_err(|e| FsError::local(&self.what, &e))?;
                self.ctx.meter.done.fetch_add(part.len() as u64, Ordering::Relaxed);
                self.ctx.meter.moved.fetch_add(part.len() as u64, Ordering::Relaxed);
            }
            Ok(())
        })
    }
}

enum Decision {
    Go,
    Continue(u64),
    NewName,
    Skip(String),
    Ask,
}

fn decide(rule: Rule, src: &Entry, dst: &Entry) -> Decision {
    // Listings without seconds cannot tell times apart more finely than that.
    let slack = src.mtime_step.max(dst.mtime_step).max(2) as i64;
    match rule {
        Rule::Ask => Decision::Ask,
        Rule::Overwrite => Decision::Go,
        Rule::Skip => Decision::Skip("It already exists.".into()),
        Rule::Rename => Decision::NewName,
        Rule::IfSizeDiffers if src.size == dst.size => Decision::Skip("Same size.".into()),
        Rule::IfSizeDiffers => Decision::Go,
        Rule::IfNewer => match (src.mtime, dst.mtime) {
            (Some(s), Some(d)) if s >= d + slack => Decision::Go,
            (Some(_), Some(_)) => Decision::Skip("The existing file is not older.".into()),
            // Without times nothing can be said: ask rather than guess.
            _ => Decision::Ask,
        },
        Rule::Resume if dst.size < src.size => Decision::Continue(dst.size),
        Rule::Resume if dst.size == src.size => Decision::Skip("It is already complete.".into()),
        Rule::Resume => Decision::Skip("The existing file is larger, so it is not an unfinished copy.".into()),
    }
}

/// Whether the target is exactly what the user saw before, so that replacing it
/// needs no question. `Err`: it changed since.
fn seen(job: &Job, now: Option<&Entry>) -> std::result::Result<bool, String> {
    let Some(want) = job.expect.filter(|_| job.rule == Rule::Ask) else { return Ok(false) };
    let place = if job.up { "on the server" } else { "on this PC" };
    let since = if job.edit.is_some() { "since you opened it" } else { "after the preview" };
    match now {
        Some(d) if want.same(d) => Ok(true),
        Some(_) => Err(format!("The file {place} changed {since}.")),
        None if job.edit.is_some() => Err(format!("The file was deleted {place} {since}.")),
        None => Ok(false),
    }
}

fn is_dir_error(p: impl std::fmt::Display) -> FsError {
    FsError::new(Kind::Exists, format!("{p} is a folder there. Rename one of them first."))
}

pub async fn run(fs: &mut dyn RemoteFs, job: &mut Job, ctx: &Ctx) -> Result<End> {
    match (job.folder, job.up) {
        (true, true) => up_folder(fs, job).await,
        (true, false) => down_folder(fs, job).await,
        (false, true) => upload(fs, job, ctx).await,
        (false, false) => download(fs, job, ctx).await,
    }
}

/// Runs disk work away from the network threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|_| Err(FsError::new(Kind::Local, "An internal error happened while reading the disk.")))
}

fn child(job: &Job, local: PathBuf, remote: String, folder: bool, size: u64) -> Job {
    Job { site: job.site.clone(), up: job.up, local, remote, folder, size, rule: job.rule, batch: job.batch, ..Default::default() }
}

async fn up_folder(fs: &mut dyn RemoteFs, job: &mut Job) -> Result<End> {
    if job.alone {
        make_dirs(fs, &job.remote).await?;
        return Ok(End::Folder(vec![], vec![]));
    }
    let dir = job.local.clone();
    let list = blocking(move || crate::files::local::list(&dir)).await?;
    make_dir(fs, &job.remote).await?;
    let (mut inside, mut left) = (Vec::new(), Vec::new());
    for e in list {
        let c = child(job, job.local.join(&e.name), join(&job.remote, &e.name), e.is_dir(), e.size);
        if e.is_link() && e.to_dir {
            left.push((c, "A link to a folder is not followed.".to_string()));
        } else {
            inside.push(c);
        }
    }
    Ok(End::Folder(inside, left))
}

/// Creates a folder unless it is there already.
pub async fn make_dir(fs: &mut dyn RemoteFs, p: &str) -> Result<()> {
    match fs.stat(p, true).await? {
        Some(e) if e.opens() => Ok(()),
        Some(_) => Err(FsError::new(Kind::Exists, format!("{p} exists on the server and is not a folder."))),
        None => match fs.mkdir(p).await {
            Ok(()) => Ok(()),
            // Another transfer may have made it a moment ago.
            Err(e) if fs.usable() => match fs.stat(p, true).await {
                Ok(Some(x)) if x.opens() => Ok(()),
                _ => Err(e.context(format!("Could not create {p}"))),
            },
            Err(e) => Err(e),
        },
    }
}

/// Creates a folder and those above it.
async fn make_dirs(fs: &mut dyn RemoteFs, p: &str) -> Result<()> {
    let mut missing = vec![];
    let mut at = p.to_string();
    while at != "/" && fs.stat(&at, true).await?.is_none() {
        let up = parent(&at);
        missing.push(std::mem::replace(&mut at, up));
    }
    if missing.is_empty() {
        return make_dir(fs, p).await;
    }
    for d in missing.iter().rev() {
        make_dir(fs, d).await?;
    }
    Ok(())
}

async fn down_folder(fs: &mut dyn RemoteFs, job: &mut Job) -> Result<End> {
    let list = if job.alone { vec![] } else { fs.list(&job.remote).await? };
    let dir = job.local.clone();
    blocking(move || {
        if std::fs::metadata(long(&dir)).is_ok_and(|m| !m.is_dir()) {
            return Err(FsError::new(Kind::Exists, format!("{} exists and is not a folder.", dir.display())));
        }
        std::fs::create_dir_all(long(&dir)).map_err(|e| FsError::local(format!("Could not create {}", dir.display()), &e))
    })
    .await?;
    let (mut inside, mut left) = (Vec::new(), Vec::new());
    let mut used = std::collections::HashSet::new();
    for e in list {
        let remote = join(&job.remote, &e.name);
        let Some(mut local) = local_child(&job.local, &e.name) else {
            left.push((child(job, job.local.clone(), remote, e.is_dir(), e.size), "Windows does not allow this name.".to_string()));
            continue;
        };
        if e.kind == FileKind::Other || (e.is_link() && e.to_dir) {
            let why = if e.is_link() { "A link to a folder is not followed." } else { "Not a regular file." };
            left.push((child(job, local, remote, false, 0), why.to_string()));
            continue;
        }
        // `Readme` and `README` are two files there and would be one here.
        if !used.insert(e.name.to_lowercase()) {
            let n = free_name(&e.name, |n| used.contains(&n.to_lowercase()));
            used.insert(n.to_lowercase());
            local = job.local.join(n);
        }
        inside.push(child(job, local, remote, e.is_dir(), e.size));
    }
    Ok(End::Folder(inside, left))
}

async fn upload(fs: &mut dyn RemoteFs, job: &mut Job, ctx: &Ctx) -> Result<End> {
    let local = job.local.clone();
    let what = format!("Could not read {}", local.display());
    let mut file = tokio::fs::File::open(long(&local)).await.map_err(|e| FsError::local(&what, &e))?;
    let meta = file.metadata().await.map_err(|e| FsError::local(&what, &e))?;
    if meta.is_dir() {
        return Err(FsError::new(Kind::Local, format!("{} is a folder now.", local.display())));
    }
    let mtime = meta.modified().ok().map(crate::files::time::unix);
    let src = Entry { name: job.name(), size: meta.len(), mtime, mtime_step: 1, ..Default::default() };
    let stamp = Stamp::of(&src);
    job.size = src.size;
    ctx.meter.total.store(src.size, Ordering::Relaxed);

    if job.alone {
        make_dirs(fs, &parent(&job.remote)).await?;
    }
    let mut dst = fs.stat(&job.remote, false).await?;
    // Through a link: the file it leads to gets the new contents, the link stays.
    let mut through_link = false;
    if dst.as_ref().is_some_and(|d| d.is_link()) {
        through_link = true;
        dst = fs.stat(&job.remote, true).await?;
    }
    if dst.as_ref().is_some_and(|d| d.is_dir()) {
        return Err(is_dir_error(&job.remote));
    }
    let mut from_target = None;
    let seen = match seen(job, dst.as_ref()) {
        Ok(x) => x,
        Err(why) => return Ok(End::Ask { source: src, target: dst.unwrap_or_default(), why: Some(why) }),
    };
    if let (Some(d), false) = (&dst, seen) {
        match decide(job.rule, &src, d) {
            Decision::Go => {}
            Decision::Ask => return Ok(End::Ask { source: src, target: d.clone(), why: None }),
            Decision::Skip(why) => return Ok(End::Skipped(why)),
            Decision::Continue(at) => from_target = Some(at),
            Decision::NewName => {
                let dir = parent(&job.remote);
                let taken: std::collections::HashSet<String> = fs.list(&dir).await?.into_iter().map(|e| e.name).collect();
                let n = free_name(name_of(&job.remote), |n| taken.contains(n));
                job.remote = join(&dir, &n);
                job.rule = Rule::Ask;
                dst = None;
            }
        }
    }

    let read_from = |file: tokio::fs::File| FromFile { file, ctx, what: what.clone() };
    if let Some(at) = from_target {
        seek(&mut file, at, &what).await?;
        ctx.meter.done.store(at, Ordering::Relaxed);
        fs.write(&job.remote, at, &mut read_from(file)).await?;
    } else if through_link {
        fs.write(&job.remote, 0, &mut read_from(file)).await?;
    } else {
        let temp = join(&parent(&job.remote), &partial_name(name_of(&job.remote)));
        let mut at = 0;
        if job.part == Some(stamp) {
            at = settled_size(fs, &temp).await?.filter(|n| *n <= src.size).unwrap_or(0);
        }
        job.part = Some(stamp);
        seek(&mut file, at, &what).await?;
        ctx.meter.done.store(at, Ordering::Relaxed);
        let before = ctx.meter.moved.load(Ordering::Relaxed);
        // An empty rest needs no transfer, but an empty file has to be created.
        let wrote = if at > 0 && at == src.size { Ok(()) } else { fs.write(&temp, at, &mut read_from(file)).await };
        if let Err(e) = wrote {
            let nothing_sent = ctx.meter.moved.load(Ordering::Relaxed) == before;
            if at > 0 && e.kind == Kind::Unsupported {
                // This server cannot continue files: start over next time.
                job.part = None;
                return Err(FsError::new(Kind::Network, "The server cannot continue an unfinished file. Starting it again."));
            }
            let not_new = matches!(e.kind, Kind::Denied | Kind::Other | Kind::Exists) && nothing_sent && at == 0;
            if !(not_new && dst.is_some() && fs.usable()) {
                return Err(e);
            }
            // Existing files may be written here, but no new ones created.
            job.part = None;
            ctx.meter.done.store(0, Ordering::Relaxed);
            let file = tokio::fs::File::open(long(&local)).await.map_err(|e| FsError::local(&what, &e))?;
            fs.write(&job.remote, 0, &mut read_from(file)).await?;
        } else {
            check_size(fs, &temp, src.size).await.inspect_err(|_| job.part = None)?;
            if let Some(mode) = dst.as_ref().and_then(|d| d.perms) {
                if fs.caps().chmod {
                    let _ = fs.chmod(&temp, mode).await;
                }
            }
            replace(fs, &temp, &job.remote, dst.is_some()).await?;
            job.part = None;
            return finish_up(fs, job, mtime).await;
        }
    }
    check_size(fs, &job.remote, src.size).await?;
    finish_up(fs, job, mtime).await
}

async fn finish_up(fs: &mut dyn RemoteFs, job: &Job, mtime: Option<i64>) -> Result<End> {
    if let Some(t) = mtime {
        // Nice to have; many FTP servers do not offer it.
        if let Err(e) = fs.set_mtime(&job.remote, t).await {
            if e.transient() {
                return Ok(End::Done(None));
            }
        }
    }
    let after = if job.edit.is_some() { fs.stat(&job.remote, true).await.ok().flatten() } else { None };
    Ok(End::Done(after))
}

async fn seek(f: &mut tokio::fs::File, at: u64, what: &str) -> Result<()> {
    if at > 0 {
        f.seek(std::io::SeekFrom::Start(at)).await.map_err(|e| FsError::local(what, &e))?;
    }
    Ok(())
}

/// The size of an unfinished file. After a break the server may still be
/// writing what arrived before it, so the size has to stay the same for a moment.
async fn settled_size(fs: &mut dyn RemoteFs, p: &str) -> Result<Option<u64>> {
    let mut last = None;
    for _ in 0..40 {
        let Some(e) = fs.stat(p, false).await?.filter(|e| e.kind == FileKind::File) else { return Ok(None) };
        if last == Some(e.size) {
            break;
        }
        last = Some(e.size);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    Ok(last)
}

async fn check_size(fs: &mut dyn RemoteFs, p: &str, want: u64) -> Result<()> {
    match fs.stat(p, true).await? {
        Some(e) if e.size != want => Err(FsError::new(Kind::Network, format!("The file on the server has {} bytes instead of {want}. It will be sent again.", e.size))),
        None => Err(FsError::new(Kind::Other, "The server accepted the file, but it is not there. A filter on the server may have removed it.")),
        _ => Ok(()),
    }
}

/// Gives the finished copy its real name. The old file is lost only after the
/// new one is in place.
pub async fn replace(fs: &mut dyn RemoteFs, temp: &str, to: &str, exists: bool) -> Result<()> {
    let first = fs.rename(temp, to).await;
    let Err(e) = first else { return Ok(()) };
    if !exists || !fs.usable() || e.transient() {
        return Err(e.context(format!("The file was sent as {temp}, but could not be renamed")));
    }
    let old = format!("{to}.hfold");
    if fs.stat(&old, false).await?.is_some() {
        // Left over from a broken attempt; `to` still exists, so it is not needed.
        let _ = fs.unlink(&old).await;
    }
    fs.rename(to, &old).await.map_err(|e| e.context(format!("{to} could not be replaced")))?;
    match fs.rename(temp, to).await {
        Ok(()) => {
            let _ = fs.unlink(&old).await;
            Ok(())
        }
        Err(e) => {
            let _ = fs.rename(&old, to).await;
            Err(e.context(format!("{to} could not be replaced")))
        }
    }
}

async fn download(fs: &mut dyn RemoteFs, job: &mut Job, ctx: &Ctx) -> Result<End> {
    let Some(src) = fs.stat(&job.remote, true).await? else {
        return Err(FsError::new(Kind::NotFound, "It is not on the server (any more). Refresh the folder."));
    };
    if src.is_dir() {
        return Err(FsError::new(Kind::Other, "It is a folder now."));
    }
    let stamp = Stamp::of(&src);
    job.size = src.size;
    ctx.meter.total.store(src.size, Ordering::Relaxed);

    let final_ = job.local.clone();
    let existing = blocking(move || {
        if let Some(d) = final_.parent() {
            std::fs::create_dir_all(long(d)).map_err(|e| FsError::local(format!("Could not create {}", d.display()), &e))?;
        }
        Ok(std::fs::metadata(long(&final_)).ok().map(|m| {
            let mut e = crate::files::local::entry(final_.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), &final_, &m);
            e.size = m.len();
            e
        }))
    })
    .await?;
    let mut copy_first = false;
    let seen = match &existing {
        Some(d) => match seen(job, Some(d)) {
            Ok(x) => x,
            Err(why) => return Ok(End::Ask { source: src, target: d.clone(), why: Some(why) }),
        },
        None => false,
    };
    if let Some(d) = existing.as_ref().filter(|d| !seen || d.is_dir()) {
        if d.is_dir() {
            return Err(is_dir_error(job.local.display()));
        }
        match decide(job.rule, &src, d) {
            Decision::Go => {}
            Decision::Ask => return Ok(End::Ask { source: src, target: d.clone(), why: None }),
            Decision::Skip(why) => return Ok(End::Skipped(why)),
            Decision::Continue(_) => copy_first = job.part != Some(stamp),
            Decision::NewName => {
                let dir = job.local.parent().unwrap_or(Path::new("")).to_path_buf();
                let n = free_name(&d.name, |n| std::fs::symlink_metadata(long(&dir.join(n))).is_ok());
                job.local = dir.join(n);
                job.rule = Rule::Ask;
            }
        }
    }

    let name = job.local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let part = long(&job.local.with_file_name(partial_name(&name)));
    let what = format!("Could not write {}", job.local.display());
    if copy_first {
        let (a, b, w) = (long(&job.local), part.clone(), what.clone());
        blocking(move || std::fs::copy(a, b).map(|_| ()).map_err(|e| FsError::local(w, &e))).await?;
        job.part = Some(stamp);
    }
    let resume = job.part == Some(stamp);
    let at = if resume { tokio::fs::metadata(&part).await.map(|m| m.len()).ok().filter(|n| *n <= src.size).unwrap_or(0) } else { 0 };
    job.part = Some(stamp);
    let mut o = tokio::fs::OpenOptions::new();
    let file = o.write(true).create(true).truncate(at == 0).open(&part).await;
    let mut file = file.map_err(|e| FsError::local(&what, &e))?;
    seek(&mut file, at, &what).await?;
    ctx.meter.done.store(at, Ordering::Relaxed);
    let mut to = ToFile { file, ctx, what: what.clone() };
    if at == 0 || at < src.size {
        if let Err(e) = fs.read(&job.remote, at, &mut to).await {
            let _ = to.file.flush().await;
            if at > 0 && e.kind == Kind::Unsupported {
                job.part = None;
                return Err(FsError::new(Kind::Network, "The server cannot continue an unfinished file. Starting it again."));
            }
            return Err(e);
        }
    }
    to.file.flush().await.map_err(|e| FsError::local(&what, &e))?;
    let have = to.file.metadata().await.map(|m| m.len()).unwrap_or(0);
    if have < src.size {
        return Err(FsError::new(Kind::Network, format!("Only {have} of {} bytes arrived.", src.size)));
    }
    let file = to.file.into_std().await;
    let (to_name, mtime) = (long(&job.local), src.mtime);
    blocking(move || {
        if let Some(t) = mtime {
            let _ = file.set_modified(crate::files::time::system(t));
        }
        drop(file);
        // A virus scanner may hold a new file for a moment.
        let mut tries = 0;
        loop {
            match std::fs::rename(&part, &to_name) {
                Ok(()) => return Ok(()),
                Err(_) if tries < 10 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => return Err(FsError::local(what, &e)),
            }
        }
    })
    .await?;
    job.part = None;
    Ok(End::Done(Some(src)))
}

/// Removes the unfinished copy of a cancelled job.
pub async fn clean_up(fs: Option<&mut dyn RemoteFs>, job: &Job) {
    if job.part.is_none() || job.folder {
        return;
    }
    if job.up {
        if let Some(fs) = fs {
            let _ = fs.unlink(&join(&parent(&job.remote), &partial_name(name_of(&job.remote)))).await;
        }
    } else if let Some(n) = job.local.file_name() {
        let _ = tokio::fs::remove_file(long(&job.local.with_file_name(partial_name(&n.to_string_lossy())))).await;
    }
}
