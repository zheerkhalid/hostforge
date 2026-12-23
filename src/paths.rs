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
pub fn certificates_file() -> PathBuf {
    data_dir().join("certificates.json")
}
pub fn queue_file() -> PathBuf {
    data_dir().join("transfers.json")
}
/// Copies of remote files that are open in an editor.
pub fn edit_dir() -> PathBuf {
    data_dir().join("edit")
}

/// Writes a file through a temporary file and a rename, so a crash never leaves half a file.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        // On the disk before the rename: otherwise a power cut can leave the
        // new name pointing at an empty file.
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Renames a file nobody could read to `<name>.damaged` (or `.damaged-2`, …:
/// an earlier one is never replaced). Returns the new path.
pub fn set_aside(path: &std::path::Path) -> std::io::Result<PathBuf> {
    for n in 1..1000 {
        let mut aside = path.as_os_str().to_owned();
        aside.push(if n == 1 { ".damaged".to_string() } else { format!(".damaged-{n}") });
        let aside = PathBuf::from(aside);
        if !aside.exists() {
            return std::fs::rename(path, &aside).map(|_| aside);
        }
    }
    Err(std::io::Error::other("too many damaged copies"))
}

/// The user's home folder (only used to suggest a default path in Import dialogs).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}
