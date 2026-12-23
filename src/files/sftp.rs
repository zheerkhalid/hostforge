//! SFTP behind the common interface. Requests are sent ahead of the answers,
//! so a distant server does not slow a transfer down.

use super::encoding::Names;
use super::error::{FsError, Kind, Result};
use super::log::{ConnLog, Dir};
use super::path;
use super::types::{parse_perms, Caps, Entry, FileKind, Fut, RemoteFs, Sink, Source};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::rawsession::{Limits, PendingWrite, SftpResult};
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::{Data, FileAttributes, OpenFlags, SftpString, StatusCode};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

/// Bytes per request; every server accepts this size.
const CHUNK: u32 = 32 * 1024;
const READ_AHEAD: usize = 48;
const WRITE_AHEAD: usize = 32;

pub struct Sftp {
    raw: Arc<RawSftpSession>,
    /// Keeps the SSH connection open.
    conn: Arc<crate::ssh::Connection>,
    names: Names,
    log: Arc<ConnLog>,
    home: String,
    posix_rename: bool,
    broken: bool,
    /// A transfer is running; if it was dropped, its file is still open there.
    busy: bool,
}

fn error(e: SftpError) -> FsError {
    match e {
        SftpError::Status(s) => {
            let text = s.error_message.trim().to_string();
            let (kind, say) = match s.status_code {
                StatusCode::NoSuchFile => (Kind::NotFound, "It is not on the server (any more). Refresh the folder."),
                StatusCode::PermissionDenied => (Kind::Denied, "The server does not allow this for your account."),
                StatusCode::OpUnsupported => (Kind::Unsupported, "This server does not support that."),
                StatusCode::NoConnection | StatusCode::ConnectionLost => (Kind::Network, "The connection to the server was lost."),
                _ => {
                    let l = text.to_lowercase();
                    if l.contains("exist") && !l.contains("not exist") {
                        (Kind::Exists, "It already exists on the server.")
                    } else if l.contains("space") || l.contains("quota") {
                        (Kind::NoSpace, "The server has no space left, or your quota is used up.")
                    } else {
                        (Kind::Other, "The server refused, without saying why. A full disk, an existing name or a folder that is not empty are the usual reasons.")
                    }
                }
            };
            let dull = text.is_empty() || ["failure", "ok", "no such file", "permission denied"].contains(&text.to_lowercase().as_str());
            FsError::new(kind, if dull { say.to_string() } else { format!("{say} (Server: {text})") })
        }
        SftpError::Timeout => FsError::new(Kind::Network, "The server did not answer in time."),
        SftpError::Limited(e) => FsError::new(Kind::Other, format!("The server's limits do not allow this ({e}).")),
        SftpError::IO(_) => FsError::lost(),
        e if e.to_string().contains("closed") || e.to_string().contains("dropped") || e.to_string().contains("SendError") => FsError::lost(),
        e => FsError::new(Kind::Network, format!("The SFTP connection failed ({e}).")),
    }
}

/// `-rw-r--r-- 1 owner group …` → (owner, group)
fn owners(longname: &str) -> Option<(String, String)> {
    let mut w = longname.split_whitespace();
    let mode = w.next()?;
    parse_perms(mode.get(1..10)?)?;
    let _links = w.next()?;
    Some((w.next()?.to_string(), w.next()?.to_string()))
}

fn entry(name: String, a: &FileAttributes, longname: &str) -> Entry {
    let mode = a.permissions.unwrap_or(0);
    let kind = match mode & 0o170000 {
        0o040000 => FileKind::Dir,
        0o120000 => FileKind::Link,
        0o100000 | 0 => FileKind::File,
        _ => FileKind::Other,
    };
    let (owner, group) = match owners(longname) {
        Some(o) => o,
        None => (
            a.user.clone().or_else(|| a.uid.map(|u| u.to_string())).unwrap_or_default(),
            a.group.clone().or_else(|| a.gid.map(|g| g.to_string())).unwrap_or_default(),
        ),
    };
    Entry { hidden: name.starts_with('.'), name, kind, to_dir: false, link: None, size: if kind == FileKind::Dir { 0 } else { a.size.unwrap_or(0) }, mtime: a.mtime.map(|t| t as i64), mtime_step: 1, perms: a.permissions.map(|m| m & 0o7777), owner, group }
}

type ReadFut = Pin<Box<dyn Future<Output = SftpResult<Data>> + Send>>;

enum Slot {
    Waiting(ReadFut),
    Done(SftpResult<Data>),
}

/// Requests in flight, answered in order.
#[derive(Default)]
struct Window(VecDeque<(u64, u32, Slot)>);

impl Window {
    /// Drives every request and returns the oldest one's answer.
    async fn next(&mut self) -> Option<(u64, u32, SftpResult<Data>)> {
        if self.0.is_empty() {
            return None;
        }
        std::future::poll_fn(|cx| {
            for (_, _, s) in self.0.iter_mut() {
                if let Slot::Waiting(f) = s {
                    if let Poll::Ready(r) = f.as_mut().poll(cx) {
                        *s = Slot::Done(r);
                    }
                }
            }
            if matches!(self.0.front(), Some((_, _, Slot::Done(_)))) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        match self.0.pop_front() {
            Some((o, l, Slot::Done(r))) => Some((o, l, r)),
            _ => None,
        }
    }
}

impl Sftp {
    pub async fn open(conn: Arc<crate::ssh::Connection>, names: Names, log: Arc<ConnLog>) -> Result<Sftp> {
        let refused = |e: russh::Error| FsError::new(if conn.is_closed() { Kind::Network } else { Kind::Unsupported }, format!("The server did not start SFTP ({e}). The administrator may have turned it off."));
        let ch = conn.handle.channel_open_session().await.map_err(|e| {
            if conn.is_closed() {
                FsError::lost()
            } else {
                FsError::new(Kind::Busy, format!("The server did not open another channel ({e}). It may limit them; lower the number of simultaneous transfers of this site."))
            }
        })?;
        ch.request_subsystem(true, "sftp").await.map_err(refused)?;
        let cfg = russh_sftp::client::Config { request_timeout_secs: 60, ..Default::default() };
        let mut raw = RawSftpSession::new_with_config(ch.into_stream(), cfg);
        let v = raw.init().await.map_err(|e| {
            let e = error(e);
            FsError::new(if conn.is_closed() { Kind::Network } else { Kind::Unsupported }, format!("The server did not start SFTP. The account may not be allowed to use it. ({})", e.message))
        })?;
        if v.extensions.get("limits@openssh.com").is_some_and(|x| x == "1") {
            if let Ok(l) = raw.limits().await {
                raw.set_limits(Limits::from(l));
            }
        }
        let posix_rename = v.extensions.get("posix-rename@openssh.com").is_some_and(|x| x == "1");
        let home = match raw.realpath(".").await {
            Ok(n) => n.files.first().map(|f| names.decode(f.filename.as_bytes())).filter(|p| p.starts_with('/')).unwrap_or_else(|| "/".into()),
            Err(_) => "/".into(),
        };
        log.note(format!("SFTP version {} is open.", v.version));
        Ok(Sftp { raw: Arc::new(raw), conn, names, log, home, posix_rename, broken: false, busy: false })
    }

    fn p(&self, path: &str) -> SftpString {
        SftpString::from(self.names.encode(path))
    }

    fn fail(&mut self, e: SftpError) -> FsError {
        let e = error(e);
        if e.kind == Kind::Network {
            self.broken = true;
        }
        self.log.add(Dir::Error, e.message.clone());
        e
    }

    async fn do_list(&mut self, p: &str) -> Result<Vec<Entry>> {
        self.log.sent(&format!("list {p}"));
        let h = match self.raw.opendir(self.p(p)).await {
            Ok(h) => h.handle,
            Err(e) => return Err(self.fail(e)),
        };
        let mut out: Vec<Entry> = Vec::new();
        let mut left_out = 0;
        let res = loop {
            match self.raw.readdir(h.clone()).await {
                Ok(n) => {
                    if n.files.is_empty() {
                        break Ok(());
                    }
                    for f in &n.files {
                        let name = self.names.decode(f.filename.as_bytes());
                        if name == "." || name == ".." {
                            continue;
                        }
                        if !path::listable(&name) {
                            left_out += 1;
                            continue;
                        }
                        out.push(entry(name, &f.attrs, &f.longname));
                    }
                }
                Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => break Ok(()),
                Err(e) => break Err(self.fail(e)),
            }
        };
        let _ = self.raw.close(h).await;
        res?;
        if left_out > 0 {
            self.log.add(Dir::Error, format!("{left_out} name(s) with slashes or control characters were left out of the listing."));
        }
        // Links show what they lead to; asked in one go, for a sane number of them.
        let links: Vec<usize> = out.iter().enumerate().filter(|(_, e)| e.is_link()).map(|(i, _)| i).take(500).collect();
        for part in links.chunks(32) {
            let mut set = tokio::task::JoinSet::new();
            for &i in part {
                let raw = self.raw.clone();
                let full = self.p(&path::join(p, &out[i].name));
                set.spawn(async move {
                    let t = raw.readlink(full.clone()).await.ok().and_then(|n| n.files.into_iter().next()).map(|f| f.filename.into_bytes());
                    let dir = raw.stat(full).await.is_ok_and(|a| a.attrs.permissions.unwrap_or(0) & 0o170000 == 0o040000);
                    (i, t, dir)
                });
            }
            while let Some(r) = set.join_next().await {
                if let Ok((i, t, dir)) = r {
                    out[i].link = t.map(|b| self.names.decode(&b));
                    out[i].to_dir = dir;
                }
            }
        }
        self.log.add(Dir::Received, format!("{} item(s)", out.len()));
        Ok(out)
    }

    async fn do_stat(&mut self, p: &str, follow: bool) -> Result<Option<Entry>> {
        let r = if follow { self.raw.stat(self.p(p)).await } else { self.raw.lstat(self.p(p)).await };
        match r {
            Ok(a) => Ok(Some(entry(path::name_of(p).to_string(), &a.attrs, ""))),
            Err(SftpError::Status(s)) if s.status_code == StatusCode::NoSuchFile => Ok(None),
            Err(e) => Err(self.fail(e)),
        }
    }

    async fn do_read(&mut self, p: &str, offset: u64, to: &mut dyn Sink) -> Result<()> {
        self.log.sent(&format!("read {p}{}", if offset > 0 { format!(" from byte {offset}") } else { String::new() }));
        let h = match self.raw.open(self.p(p), OpenFlags::READ, FileAttributes::empty()).await {
            Ok(h) => h.handle,
            Err(e) => return Err(self.fail(e)),
        };
        // The size decides how far to ask ahead; reading still goes on to the real end.
        let size = self.raw.fstat(h.clone()).await.ok().and_then(|a| a.attrs.size).unwrap_or(u64::MAX);
        let mut at = offset;
        let mut w = Window::default();
        let ask = |raw: &Arc<RawSftpSession>, at: u64, len: u32| -> (u64, u32, Slot) {
            let (raw, h) = (raw.clone(), h.clone());
            (at, len, Slot::Waiting(Box::pin(async move { raw.read(h, at, len).await })))
        };
        let mut done = false;
        let mut ahead = 4;
        let res = loop {
            while !done && w.0.len() < ahead && (at < size || w.0.is_empty()) {
                w.0.push_back(ask(&self.raw, at, CHUNK));
                at += CHUNK as u64;
            }
            let Some((o, len, r)) = w.next().await else { break Ok(()) };
            match r {
                Ok(d) if d.data.is_empty() => {
                    done = true;
                    w.0.clear();
                }
                Ok(d) => {
                    if let Err(e) = to.put(&d.data).await {
                        break Err(e);
                    }
                    ahead = (ahead + 1).min(READ_AHEAD);
                    let got = d.data.len() as u32;
                    if got < len {
                        // A short answer: ask for the rest before going on.
                        w.0.push_front(ask(&self.raw, o + got as u64, len - got));
                    }
                }
                Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => {
                    done = true;
                    w.0.clear();
                }
                Err(e) => break Err(self.fail(e)),
            }
        };
        if !self.broken {
            let _ = self.raw.close(h).await;
        }
        res
    }

    async fn do_write(&mut self, p: &str, offset: u64, from: &mut dyn Source) -> Result<()> {
        self.log.sent(&format!("write {p}{}", if offset > 0 { format!(" from byte {offset}") } else { String::new() }));
        let flags = if offset == 0 { OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE } else { OpenFlags::WRITE };
        let h = match self.raw.open(self.p(p), flags, FileAttributes::empty()).await {
            Ok(h) => h.handle,
            Err(e) => return Err(self.fail(e)),
        };
        let mut at = offset;
        let mut buf = vec![0u8; CHUNK as usize];
        let mut sent: VecDeque<PendingWrite> = VecDeque::new();
        let mut end = false;
        let mut res = Ok(());
        while res.is_ok() {
            if !end && sent.len() < WRITE_AHEAD {
                match from.fill(&mut buf).await {
                    Ok(0) => end = true,
                    Ok(n) => match self.raw.write_nowait(&h, at, &buf[..n]) {
                        Ok(w) => {
                            sent.push_back(w);
                            at += n as u64;
                        }
                        Err(e) => res = Err(self.fail(e)),
                    },
                    Err(e) => res = Err(e),
                }
                continue;
            }
            match sent.pop_front() {
                None => break,
                Some(w) => {
                    if let Err(e) = w.await {
                        res = Err(self.fail(e));
                    }
                }
            }
        }
        if !self.broken {
            // Closing can report the last write's problem (a full disk).
            let c = self.raw.close(h).await;
            if let (Ok(()), Err(e)) = (&res, c) {
                res = Err(self.fail(e));
            }
        }
        res
    }

    async fn do_rename(&mut self, a: &str, b: &str) -> Result<()> {
        self.log.sent(&format!("rename {a} to {b}"));
        let r = if self.posix_rename { self.raw.posix_rename(self.p(a), self.p(b)).await } else { self.raw.rename(self.p(a), self.p(b)).await };
        r.map(|_| ()).map_err(|e| self.fail(e))
    }
}

macro_rules! simple {
    ($s:ident, $what:expr, $e:expr) => {
        Box::pin(async move {
            $s.log.sent(&$what);
            let r = $e.await;
            r.map(|_| ()).map_err(|e| $s.fail(e))
        })
    };
}

impl RemoteFs for Sftp {
    fn caps(&self) -> Caps {
        Caps { chmod: true, set_mtime: true, resume_up: true, resume_down: true, encrypted: true, rename_replaces: self.posix_rename, sees_links: true }
    }
    fn home(&self) -> String {
        self.home.clone()
    }
    fn usable(&self) -> bool {
        !self.broken && !self.busy && !self.conn.is_closed()
    }
    fn list<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<Vec<Entry>>> {
        Box::pin(self.do_list(p))
    }
    fn stat<'a>(&'a mut self, p: &'a str, follow: bool) -> Fut<'a, Result<Option<Entry>>> {
        Box::pin(self.do_stat(p, follow))
    }
    fn read<'a>(&'a mut self, p: &'a str, offset: u64, to: &'a mut dyn Sink) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            self.busy = true;
            let r = self.do_read(p, offset, to).await;
            self.busy = false;
            r
        })
    }
    fn write<'a>(&'a mut self, p: &'a str, offset: u64, from: &'a mut dyn Source) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            self.busy = true;
            let r = self.do_write(p, offset, from).await;
            self.busy = false;
            r
        })
    }
    fn mkdir<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<()>> {
        simple!(self, format!("mkdir {p}"), self.raw.mkdir(self.p(p), FileAttributes::empty()))
    }
    fn rmdir<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<()>> {
        simple!(self, format!("rmdir {p}"), self.raw.rmdir(self.p(p)))
    }
    fn unlink<'a>(&'a mut self, p: &'a str) -> Fut<'a, Result<()>> {
        simple!(self, format!("remove {p}"), self.raw.remove(self.p(p)))
    }
    fn rename<'a>(&'a mut self, a: &'a str, b: &'a str) -> Fut<'a, Result<()>> {
        Box::pin(self.do_rename(a, b))
    }
    fn chmod<'a>(&'a mut self, p: &'a str, mode: u32) -> Fut<'a, Result<()>> {
        let attrs = FileAttributes { permissions: Some(mode & 0o7777), ..FileAttributes::empty() };
        simple!(self, format!("chmod {mode:o} {p}"), self.raw.setstat(self.p(p), attrs))
    }
    fn set_mtime<'a>(&'a mut self, p: &'a str, t: i64) -> Fut<'a, Result<()>> {
        let t = t.clamp(0, u32::MAX as i64) as u32;
        let attrs = FileAttributes { mtime: Some(t), atime: Some(t), ..FileAttributes::empty() };
        simple!(self, format!("set time of {p}"), self.raw.setstat(self.p(p), attrs))
    }
    fn ping<'a>(&'a mut self) -> Fut<'a, Result<()>> {
        Box::pin(async move { self.raw.realpath(".").await.map(|_| ()).map_err(|e| self.fail(e)) })
    }
    fn close<'a>(&'a mut self) -> Fut<'a, ()> {
        Box::pin(async move {
            let _ = self.raw.close_session();
            self.broken = true;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_names_from_the_long_form() {
        assert_eq!(owners("-rw-r--r--    1 web      www-data     3870 Dec 18 09:10 a b"), Some(("web".into(), "www-data".into())));
        assert_eq!(owners("a b c d"), None);
        assert_eq!(owners(""), None);
    }
}
