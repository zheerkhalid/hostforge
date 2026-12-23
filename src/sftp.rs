//! SFTP operations used by the file panel: list, upload and download (files
//! and folders, with progress and cancel), rename, delete, new folder.

use russh_sftp::client::SftpSession;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub mtime: u32,
    pub perms: u32,
}

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    /// Items inside a downloaded folder that were skipped: unsafe names and links.
    pub skipped: AtomicU64,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed);
        if t == 0 {
            0.0
        } else {
            (self.done.load(Ordering::Relaxed) as f64 / t as f64).min(1.0) as f32
        }
    }
    fn cancelled(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Cancelled.".into())
        } else {
            Ok(())
        }
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

pub fn parent(path: &str) -> String {
    let t = path.trim_end_matches('/');
    match t.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => t[..i].into(),
    }
}

/// Rejects names that would escape the folder, or that Windows would turn into
/// another name, from a hostile server listing or a typo: `..`, separators,
/// drive and stream colons, characters Windows forbids, control characters,
/// trailing dots or spaces (Windows drops them, so `a. ` would overwrite `a`
/// and `.. ` would mean the folder itself), and device names such as `CON` or `nul.txt`.
pub fn safe_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
        return false;
    }
    if name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')) {
        return false;
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit())
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && matches!(&stem[3..], "¹" | "²" | "³"));
    !reserved
}

/// The local path a download of `remote` into `local_dir` writes (for the overwrite question).
pub fn download_target(remote: &str, local_dir: &Path) -> Option<PathBuf> {
    let name = remote.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    safe_name(name).then(|| local_dir.join(name))
}

pub async fn list(s: &SftpSession, path: &str) -> Result<Vec<Entry>, String> {
    let rd = s.read_dir(path).await.map_err(|e| format!("Could not open {path}: {e}"))?;
    let mut out: Vec<Entry> = rd
        .map(|e| {
            let m = e.metadata();
            Entry {
                name: e.file_name().to_string(),
                is_dir: m.is_dir(),
                is_link: m.is_symlink(),
                size: m.size.unwrap_or(0),
                mtime: m.mtime.unwrap_or(0),
                perms: m.permissions.unwrap_or(0),
            }
        })
        .filter(|e| e.name != "." && e.name != "..")
        .collect();
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

pub async fn home(s: &SftpSession) -> String {
    s.canonicalize(".").await.map(|p| p.to_string()).unwrap_or_else(|_| "/".into())
}

fn local_size(p: &Path, depth: u32) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() && depth < 32 => std::fs::read_dir(p).map(|rd| rd.flatten().map(|e| local_size(&e.path(), depth + 1)).sum()).unwrap_or(0),
        Ok(m) if m.is_file() => m.len(),
        _ => 0,
    }
}

async fn upload_file(s: &SftpSession, local: &Path, remote: &str, pr: &Progress) -> Result<(), String> {
    let mut src = tokio::fs::File::open(local).await.map_err(|e| format!("{}: {e}", local.display()))?;
    let mut dst = s.create(remote).await.map_err(|e| format!("Could not create {remote}: {e}"))?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        pr.cancelled()?;
        let n = src.read(&mut buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).await.map_err(|e| format!("Upload failed: {e}"))?;
        pr.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    dst.shutdown().await.map_err(|e| format!("Upload failed: {e}"))?;
    Ok(())
}

/// Uploads a file or a whole folder into `remote_dir`.
pub async fn upload(s: &SftpSession, local: &Path, remote_dir: &str, pr: &Progress) -> Result<(), String> {
    pr.total.fetch_add(local_size(local, 0), Ordering::Relaxed);
    upload_inner(s, local, remote_dir, pr, 0).await
}

async fn upload_inner(s: &SftpSession, local: &Path, remote_dir: &str, pr: &Progress, depth: u32) -> Result<(), String> {
    let name = local.file_name().map(|n| n.to_string_lossy().to_string()).ok_or("Cannot upload a drive root.")?;
    let target = join(remote_dir, &name);
    let meta = std::fs::symlink_metadata(local).map_err(|e| e.to_string())?;
    if meta.is_dir() {
        if depth > 32 {
            return Err("Folders nested deeper than 32 levels are not uploaded.".into());
        }
        if !s.try_exists(target.as_str()).await.unwrap_or(false) {
            s.create_dir(target.as_str()).await.map_err(|e| format!("Could not create {target}: {e}"))?;
        }
        let mut items: Vec<PathBuf> = std::fs::read_dir(local).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
        items.sort();
        for p in items {
            Box::pin(upload_inner(s, &p, &target, pr, depth + 1)).await?;
        }
        Ok(())
    } else if meta.is_file() {
        upload_file(s, local, &target, pr).await
    } else {
        Ok(())
    }
}

async fn download_file(s: &SftpSession, remote: &str, local: &Path, pr: &Progress) -> Result<(), String> {
    let mut src = s.open(remote).await.map_err(|e| format!("Could not open {remote}: {e}"))?;
    let part = local.with_extension(format!("{}hfpart", local.extension().map(|e| format!("{}.", e.to_string_lossy())).unwrap_or_default()));
    let mut dst = tokio::fs::File::create(&part).await.map_err(|e| format!("{}: {e}", part.display()))?;
    let mut buf = vec![0u8; 64 * 1024];
    let res: Result<(), String> = async {
        loop {
            pr.cancelled()?;
            let n = src.read(&mut buf).await.map_err(|e| format!("Download failed: {e}"))?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).await.map_err(|e| e.to_string())?;
            pr.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        dst.flush().await.map_err(|e| e.to_string())
    }
    .await;
    drop(dst);
    // The rename replaces an existing file in one step: if it fails (the file
    // is open in another program), the old file is still there.
    let res = res.and_then(|_| std::fs::rename(&part, local).map_err(|e| format!("Could not replace {}: {e}", local.display())));
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

async fn remote_size(s: &SftpSession, path: &str, depth: u32) -> u64 {
    let Ok(m) = s.symlink_metadata(path).await else { return 0 };
    if m.is_dir() && depth < 32 {
        let mut total = 0;
        if let Ok(list) = list(s, path).await {
            for e in list {
                total += Box::pin(remote_size(s, &join(path, &e.name), depth + 1)).await;
            }
        }
        total
    } else if m.is_symlink() {
        0
    } else {
        m.size.unwrap_or(0)
    }
}

/// Downloads a remote file or folder into the local folder `local_dir`.
pub async fn download(s: &SftpSession, remote: &str, local_dir: &Path, pr: &Progress) -> Result<PathBuf, String> {
    pr.total.fetch_add(remote_size(s, remote, 0).await, Ordering::Relaxed);
    download_inner(s, remote, local_dir, pr, 0).await
}

async fn download_inner(s: &SftpSession, remote: &str, local_dir: &Path, pr: &Progress, depth: u32) -> Result<PathBuf, String> {
    let name = remote.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
    if !safe_name(&name) {
        return Err(format!("Skipped an unsafe file name: {name:?}"));
    }
    let target = local_dir.join(&name);
    let mut m = s.symlink_metadata(remote).await.map_err(|e| format!("{remote}: {e}"))?;
    if m.is_symlink() && depth == 0 {
        // The link the user picked: download what it points to. Links found
        // inside folders are skipped (they could loop or point anywhere).
        m = s.metadata(remote).await.map_err(|e| format!("{remote}: the link's target cannot be read ({e})"))?;
    }
    if m.is_dir() {
        if depth > 32 {
            return Err("Folders nested deeper than 32 levels are not downloaded.".into());
        }
        if std::fs::symlink_metadata(&target).is_ok_and(|t| !t.is_dir()) {
            return Err(format!("{} exists and is not a folder.", target.display()));
        }
        std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        for e in list(s, remote).await? {
            if e.is_link || !safe_name(&e.name) {
                pr.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Box::pin(download_inner(s, &join(remote, &e.name), &target, pr, depth + 1)).await?;
        }
    } else if m.is_symlink() {
        pr.skipped.fetch_add(1, Ordering::Relaxed);
    } else {
        download_file(s, remote, &target, pr).await?;
    }
    Ok(target)
}

/// Deletes a file, or a folder with everything in it.
pub async fn remove(s: &SftpSession, path: &str, depth: u32) -> Result<(), String> {
    let m = s.symlink_metadata(path).await.map_err(|e| format!("{path}: {e}"))?;
    if m.is_dir() {
        if depth > 32 {
            return Err("Folder is nested too deeply to delete.".into());
        }
        for e in list(s, path).await? {
            Box::pin(remove(s, &join(path, &e.name), depth + 1)).await?;
        }
        s.remove_dir(path).await.map_err(|e| format!("Could not delete {path}: {e}"))
    } else {
        s.remove_file(path).await.map_err(|e| format!("Could not delete {path}: {e}"))
    }
}

pub fn human_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

pub fn perms_string(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        _ => '-',
    };
    let mut s = String::from(kind);
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_names() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/home/u", "a"), "/home/u/a");
        assert_eq!(parent("/home/u/"), "/home");
        assert_eq!(parent("/home"), "/");
        assert!(!safe_name(".."));
        assert!(!safe_name("a/b"));
        assert!(!safe_name("C:x"));
        assert!(safe_name("report 2026.pdf"));
        for bad in ["..\\x", "a\\b", "/etc/passwd", "C:\\Windows", "file.txt:stream", "a. ", "a.", ".. ", "...", "x ", "CON", "con.txt", "NUL", "nul.tar.gz", "COM1", "lpt9.log", "COM¹", "a\nb", "a\u{1b}b", "a|b", "a?b", "a*b", "a<b", "a\"b"] {
            assert!(!safe_name(bad), "{bad:?} must be refused");
        }
        for good in [".env", ".bashrc", "console.log", "COM10", "a.b", "日本語.txt", "file name.tar.gz"] {
            assert!(safe_name(good), "{good:?} must be allowed");
        }
        assert_eq!(download_target("/srv/a/report.pdf", Path::new("C:/dl")), Some(Path::new("C:/dl").join("report.pdf")));
        assert_eq!(download_target("/srv/..", Path::new("C:/dl")), None);
        assert_eq!(download_target("/srv/x/../..\\evil", Path::new("C:/dl")), None);
        assert_eq!(perms_string(0o100644), "-rw-r--r--");
        assert_eq!(human_size(1536), "1.5 KB");
    }
}
