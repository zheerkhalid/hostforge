//! One HostForge per data folder. Two windows on the same folder would each
//! keep the hosts and the keychain in memory and overwrite what the other
//! saved (a password, a new host). The second start shows the first window instead.

use std::path::Path;

/// Holds the folder until it is dropped (or the process ends, however it ends).
pub struct Lock {
    _file: std::fs::File,
}

pub enum Start {
    /// This is the only HostForge using the folder. `None`: the folder cannot
    /// be written to, so there is nothing to protect.
    First(Option<Lock>),
    AlreadyRunning,
}

#[cfg(windows)]
pub fn claim(dir: &Path) -> Start {
    use std::os::windows::fs::OpenOptionsExt;
    let _ = std::fs::create_dir_all(dir);
    // No sharing: a second open fails for as long as the first one is held.
    match std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(dir.join("hostforge.lock")) {
        Ok(f) => Start::First(Some(Lock { _file: f })),
        Err(e) if e.raw_os_error() == Some(32) => Start::AlreadyRunning, // ERROR_SHARING_VIOLATION
        Err(_) => Start::First(None),
    }
}

#[cfg(not(windows))]
pub fn claim(_: &Path) -> Start {
    Start::First(None)
}

/// The name of the event that asks the first window to show itself.
#[cfg(windows)]
fn event_name(dir: &Path) -> windows::core::HSTRING {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let full = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    full.to_string_lossy().to_lowercase().hash(&mut h);
    format!("Local\\HostForge-show-{:016x}", h.finish()).into()
}

/// Runs `show` whenever another start asks for this window.
#[cfg(windows)]
pub fn on_show(dir: &Path, show: impl Fn() + Send + 'static) {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
    let name = event_name(dir);
    std::thread::spawn(move || unsafe {
        let Ok(ev) = CreateEventW(None, false, false, &name) else { return };
        while WaitForSingleObject(ev, INFINITE) == WAIT_OBJECT_0 {
            show();
        }
    });
}

#[cfg(not(windows))]
pub fn on_show(_: &Path, _: impl Fn() + Send + 'static) {}

/// Asks the HostForge that already runs to show its window.
#[cfg(windows)]
pub fn ask_to_show(dir: &Path) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, &event_name(dir)) {
            let _ = SetEvent(ev);
            let _ = CloseHandle(ev);
        }
    }
}

#[cfg(not(windows))]
pub fn ask_to_show(_: &Path) {}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn second_start_is_noticed_and_shows_the_first() {
        let dir = std::env::temp_dir().join(format!("hostforge-single-{}", std::process::id()));
        let first = claim(&dir);
        assert!(matches!(first, Start::First(Some(_))));
        let (tx, rx) = std::sync::mpsc::channel();
        on_show(&dir, move || {
            let _ = tx.send(());
        });
        assert!(matches!(claim(&dir), Start::AlreadyRunning));
        let shown = (0..100).any(|_| {
            ask_to_show(&dir);
            rx.recv_timeout(std::time::Duration::from_millis(50)).is_ok()
        });
        assert!(shown);
        drop(first);
        assert!(matches!(claim(&dir), Start::First(Some(_))), "free again after closing");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
