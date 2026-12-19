//! Where HostForge keeps its files.
//!
//! - `HOSTFORGE_HOME` (or `--home <folder>`) wins; tests and the self-test use it.
//! - A file named `portable` next to the EXE keeps everything in `data\` beside it.
//! - Otherwise `%APPDATA%\HostForge`.
//!
//! HostForge never reads `~/.ssh` or the PuTTY registry on its own: only the
//! Import buttons do, after a click.

use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("HOSTFORGE_HOME") {
        return PathBuf::from(h);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("portable").is_file() {
                return dir.join("data");
            }
        }
    }
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("HostForge")
}

pub fn is_portable() -> bool {
    std::env::var_os("HOSTFORGE_HOME").is_none()
        && std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("portable").is_file())).unwrap_or(false)
}

pub fn hosts_file() -> PathBuf {
    data_dir().join("hosts.json")
}
pub fn settings_file() -> PathBuf {
    data_dir().join("settings.json")
}
pub fn vault_file() -> PathBuf {
    data_dir().join("vault.bin")
}
pub fn known_hosts_file() -> PathBuf {
    data_dir().join("known_hosts")
}

/// Writes a file through a temporary file and a rename, so a crash never leaves half a file.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// The user's home folder (only used to suggest a default path in Import dialogs).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}
