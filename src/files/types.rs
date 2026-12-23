//! The one interface behind which every protocol works.

use super::error::Result;
use std::future::Future;
use std::pin::Pin;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
pub enum FileKind {
    #[default]
    File,
    Dir,
    Link,
    /// Devices, sockets, pipes.
    Other,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub name: String,
    pub kind: FileKind,
    /// For a link: whether it leads to a folder, when known.
    pub to_dir: bool,
    pub link: Option<String>,
    pub size: u64,
    /// Unix seconds, UTC.
    pub mtime: Option<i64>,
    /// How exact `mtime` is, in seconds: 1, 60 or 86400.
    pub mtime_step: u32,
    /// Unix mode bits (07777).
    pub perms: Option<u32>,
    pub owner: String,
    pub group: String,
    /// Hidden attribute on Windows; names with a leading dot elsewhere.
    pub hidden: bool,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Dir
    }
    /// Can be opened as a folder (a folder, or a link to one).
    pub fn opens(&self) -> bool {
        self.is_dir() || (self.kind == FileKind::Link && self.to_dir)
    }
    pub fn is_link(&self) -> bool {
        self.kind == FileKind::Link
    }
}

/// What this server can do. The UI hides what cannot work.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Caps {
    pub chmod: bool,
    pub set_mtime: bool,
    pub resume_up: bool,
    pub resume_down: bool,
    /// Data and commands are encrypted.
    pub encrypted: bool,
    /// A rename may replace an existing file in one step.
    pub rename_replaces: bool,
    /// Links can always be told apart from folders. With FTP that depends on
    /// what the server chooses to show.
    pub sees_links: bool,
}

/// Takes downloaded bytes in order.
pub trait Sink: Send {
    fn put<'a>(&'a mut self, data: &'a [u8]) -> Fut<'a, Result<()>>;
}

/// Gives the bytes to upload. 0 means the end.
pub trait Source: Send {
    fn fill<'a>(&'a mut self, buf: &'a mut [u8]) -> Fut<'a, Result<usize>>;
}

impl Sink for Vec<u8> {
    fn put<'a>(&'a mut self, data: &'a [u8]) -> Fut<'a, Result<()>> {
        self.extend_from_slice(data);
        Box::pin(async { Ok(()) })
    }
}

impl Source for std::io::Cursor<Vec<u8>> {
    fn fill<'a>(&'a mut self, buf: &'a mut [u8]) -> Fut<'a, Result<usize>> {
        let n = std::io::Read::read(self, buf).unwrap_or(0);
        Box::pin(async move { Ok(n) })
    }
}

/// One connection to a server's files. Paths are absolute, with `/`.
///
/// Any future may be dropped half way (pause, cancel); the connection then
/// says so through [`RemoteFs::usable`] if it cannot be used again.
pub trait RemoteFs: Send {
    fn caps(&self) -> Caps;
    /// The folder the server puts us in after signing in.
    fn home(&self) -> String;
    fn usable(&self) -> bool;
    fn list<'a>(&'a mut self, path: &'a str) -> Fut<'a, Result<Vec<Entry>>>;
    /// `None` when nothing is there. Follows links when `follow` is set.
    fn stat<'a>(&'a mut self, path: &'a str, follow: bool) -> Fut<'a, Result<Option<Entry>>>;
    /// Reads from `offset` to the end.
    fn read<'a>(&'a mut self, path: &'a str, offset: u64, to: &'a mut dyn Sink) -> Fut<'a, Result<()>>;
    /// Writes from `offset` on; 0 creates or empties the file.
    fn write<'a>(&'a mut self, path: &'a str, offset: u64, from: &'a mut dyn Source) -> Fut<'a, Result<()>>;
    fn mkdir<'a>(&'a mut self, path: &'a str) -> Fut<'a, Result<()>>;
    fn rmdir<'a>(&'a mut self, path: &'a str) -> Fut<'a, Result<()>>;
    fn unlink<'a>(&'a mut self, path: &'a str) -> Fut<'a, Result<()>>;
    fn rename<'a>(&'a mut self, from: &'a str, to: &'a str) -> Fut<'a, Result<()>>;
    fn chmod<'a>(&'a mut self, path: &'a str, mode: u32) -> Fut<'a, Result<()>>;
    /// Unix seconds, UTC.
    fn set_mtime<'a>(&'a mut self, path: &'a str, mtime: i64) -> Fut<'a, Result<()>>;
    /// Keeps an idle connection open.
    fn ping<'a>(&'a mut self) -> Fut<'a, Result<()>>;
    fn close<'a>(&'a mut self) -> Fut<'a, ()>;
}

/// `rwxr-xr-x`, with the special bits.
pub fn perms_text(mode: u32) -> String {
    let mut s: Vec<char> = Vec::with_capacity(9);
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    for (bit, at, on, off) in [(0o4000, 2, 's', 'S'), (0o2000, 5, 's', 'S'), (0o1000, 8, 't', 'T')] {
        if mode & bit != 0 {
            s[at] = if s[at] == 'x' { on } else { off };
        }
    }
    s.into_iter().collect()
}

/// The reverse of [`perms_text`]; accepts exactly nine characters.
pub fn parse_perms(s: &str) -> Option<u32> {
    let c: Vec<char> = s.chars().collect();
    if c.len() != 9 {
        return None;
    }
    let mut mode = 0;
    for (i, ch) in c.iter().enumerate() {
        let bit = 1 << (8 - i);
        mode |= match (i % 3, ch) {
            (_, '-') => 0,
            (0, 'r') | (1, 'w') | (2, 'x') => bit,
            (2, 's') if i < 8 => bit | (0o4000 >> (i / 3)),
            (2, 'S') if i < 8 => 0o4000 >> (i / 3),
            (2, 't') if i == 8 => bit | 0o1000,
            (2, 'T') if i == 8 => 0o1000,
            _ => return None,
        };
    }
    Some(mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_text() {
        for m in [0o755, 0o644, 0o4755, 0o2711, 0o1777, 0o7000, 0o7777, 0] {
            assert_eq!(parse_perms(&perms_text(m)), Some(m), "{m:o}");
        }
        assert_eq!(perms_text(0o1777), "rwxrwxrwt");
        assert_eq!(parse_perms("rwxr-xr-"), None);
        assert_eq!(parse_perms("rwzr-xr-x"), None);
    }
}
