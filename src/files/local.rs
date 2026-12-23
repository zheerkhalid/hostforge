//! The files of this PC: listing, drives, and changes to them.

use super::error::{FsError, Kind, Result};
use super::path;
use super::types::{Entry, FileKind};
use std::path::{Path, PathBuf};

#[cfg(windows)]
fn attrs(m: &std::fs::Metadata) -> u32 {
    std::os::windows::fs::MetadataExt::file_attributes(m)
}
#[cfg(not(windows))]
fn attrs(_: &std::fs::Metadata) -> u32 {
    0
}

/// Links and junctions; cloud placeholders are ordinary files.
pub fn is_link(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

pub fn entry(name: String, p: &Path, m: &std::fs::Metadata) -> Entry {
    let a = attrs(m);
    let link = is_link(m);
    let target = if link { std::fs::metadata(p).ok() } else { None };
    Entry {
        kind: if link { FileKind::Link } else if m.is_dir() { FileKind::Dir } else { FileKind::File },
        to_dir: target.as_ref().is_some_and(|t| t.is_dir()),
        link: if link { std::fs::read_link(p).ok().map(|t| t.to_string_lossy().into_owned()) } else { None },
        size: if m.is_dir() { 0 } else { target.as_ref().map_or(m.len(), |t| t.len()) },
        mtime: m.modified().ok().map(super::time::unix),
        mtime_step: 1,
        hidden: a & 2 != 0 || name.starts_with('.'),
        perms: None,
        owner: String::new(),
        group: String::new(),
        name,
    }
}

pub fn list(dir: &Path) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let rd = std::fs::read_dir(path::long(dir)).map_err(|e| {
        let mut x = FsError::local(format!("Could not open {}", dir.display()), &e);
        if e.kind() == std::io::ErrorKind::NotFound {
            x.kind = Kind::NotFound;
        }
        x
    })?;
    for e in rd.flatten() {
        // The metadata comes with the listing; no further disk access.
        if let Ok(m) = e.metadata() {
            out.push(entry(e.file_name().to_string_lossy().into_owned(), &e.path(), &m));
        }
    }
    Ok(out)
}

/// `C:\`, `D:\`… without touching the drives themselves.
#[cfg(windows)]
pub fn drives() -> Vec<PathBuf> {
    let mask = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char))).collect()
}
#[cfg(not(windows))]
pub fn drives() -> Vec<PathBuf> {
    vec!["/".into()]
}

/// Desktop, Documents, Downloads, if they are where Windows puts them.
pub fn places() -> Vec<(&'static str, PathBuf)> {
    let Some(h) = crate::paths::home_dir() else { return vec![] };
    let mut v = vec![("Home", h.clone())];
    v.extend(["Desktop", "Documents", "Downloads"].into_iter().map(|n| (n, h.join(n))));
    v
}

pub fn create_dir(p: &Path) -> Result<()> {
    std::fs::create_dir(path::long(p)).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => FsError::new(Kind::Exists, format!("{} already exists.", p.display())),
        _ => FsError::local(format!("Could not create {}", p.display()), &e),
    })
}

pub fn create_file(p: &Path) -> Result<()> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path::long(p)).map(|_| ()).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => FsError::new(Kind::Exists, format!("{} already exists.", p.display())),
        _ => FsError::local(format!("Could not create {}", p.display()), &e),
    })
}

/// Renames without ever replacing something else.
pub fn rename(from: &Path, to: &Path) -> Result<()> {
    let same = from.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase();
    if !same && std::fs::symlink_metadata(path::long(to)).is_ok() {
        return Err(FsError::new(Kind::Exists, format!("{} already exists.", to.display())));
    }
    std::fs::rename(path::long(from), path::long(to)).map_err(|e| FsError::local(format!("Could not rename {}", from.display()), &e))
}

/// Moves files and folders to the Recycle Bin. Where there is none (a network
/// drive), Windows would delete for good: that is refused instead.
#[cfg(windows)]
pub fn recycle(paths: &[PathBuf]) -> Result<()> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING};
    let fail = |e: windows::core::Error| FsError::new(Kind::Local, format!("Windows could not move it to the Recycle Bin: {}", e.message()));
    let paths = paths.to_vec();
    // Its own thread: the shell wants a single-threaded apartment.
    let r = std::thread::spawn(move || unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(fail)?;
            // With no window to ask in, "delete for good" counts as refused.
            op.SetOperationFlags(FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING).map_err(fail)?;
            for p in &paths {
                let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(HSTRING::from(p.as_os_str()).as_ptr()), None).map_err(fail)?;
                op.DeleteItem(&item, None).map_err(fail)?;
            }
            op.PerformOperations().map_err(fail)?;
            if op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(false) || paths.iter().any(|p| std::fs::symlink_metadata(p).is_ok()) {
                return Err(FsError::new(Kind::Local, "Not everything could be moved to the Recycle Bin. A file may be open in another program, or this drive has no Recycle Bin."));
            }
            Ok(())
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        r
    })
    .join();
    r.unwrap_or_else(|_| Err(FsError::new(Kind::Local, "Windows could not delete it.")))
}
#[cfg(not(windows))]
pub fn recycle(_: &[PathBuf]) -> Result<()> {
    Err(FsError::new(Kind::Unsupported, "Windows only."))
}

/// The nearest folder that still exists, for a remembered folder that is gone.
pub fn nearest(p: &Path) -> Option<PathBuf> {
    p.ancestors().find(|a| a.is_dir()).map(Path::to_path_buf)
}

/// Programs and scripts that Windows would run rather than show.
pub fn runs_code(name: &str) -> bool {
    const EXT: [&str; 46] = [
        "exe", "com", "scr", "pif", "bat", "cmd", "ps1", "psm1", "ps1xml", "psc1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "wsc", "sct", "hta", "msi", "msp", "mst", "msix", "msixbundle", "appx", "appxbundle", "appinstaller", "lnk", "url", "reg", "inf", "cpl", "msc", "jar", "gadget", "application", "appref-ms", "chm", "hlp", "scf", "library-ms", "settingcontent-ms", "website", "xbap", "iso", "py",
    ];
    let l = name.to_lowercase();
    l.rsplit_once('.').is_some_and(|(_, e)| EXT.contains(&e.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_rename_and_nearest() {
        let d = crate::testserver::temp_dir("local");
        create_dir(&d.join("کوردی")).unwrap();
        create_file(&d.join("a.txt")).unwrap();
        create_file(&d.join("b.txt")).unwrap();
        assert_eq!(create_file(&d.join("a.txt")).unwrap_err().kind, Kind::Exists);
        assert_eq!(rename(&d.join("a.txt"), &d.join("b.txt")).unwrap_err().kind, Kind::Exists);
        rename(&d.join("a.txt"), &d.join("A.txt")).unwrap();
        let mut n: Vec<_> = list(&d).unwrap().into_iter().map(|e| (e.name, e.kind)).collect();
        n.sort();
        assert_eq!(n, [("A.txt".to_string(), FileKind::File), ("b.txt".into(), FileKind::File), ("کوردی".into(), FileKind::Dir)]);
        assert_eq!(nearest(&d.join("gone").join("deeper")), Some(d.clone()));
        assert_eq!(list(&d.join("gone")).unwrap_err().kind, Kind::NotFound);
        // Deeper than 260 characters.
        let deep = (0..12).fold(d.clone(), |p, _| p.join("a-folder-with-a-long-name-0123"));
        std::fs::create_dir_all(path::long(&deep)).unwrap();
        create_file(&deep.join("x")).unwrap();
        assert_eq!(list(&deep).unwrap().len(), 1);
        std::fs::remove_dir_all(path::long(&d)).unwrap();
        assert!(runs_code("setup.EXE") && runs_code("a.txt.lnk") && !runs_code("a.txt") && !runs_code("exe"));
    }
}
