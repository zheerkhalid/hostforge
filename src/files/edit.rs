//! Editing files of a server in a program of this PC: a copy is downloaded,
//! opened, watched, and sent back each time it is saved.

use super::transfer::{NewJob, Rule, Stamp};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Downloading,
    /// Open; nothing to send.
    Watching,
    Uploading,
    /// The last upload failed or was cancelled; the copy still has the changes.
    NotSent(String),
}

/// How to open the copy.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum With {
    /// The program Windows uses for this kind of file.
    #[default]
    Default,
    /// Always as text.
    Program(String),
}

pub struct Edit {
    pub id: u64,
    pub site: String,
    pub remote: String,
    pub copy: PathBuf,
    pub state: State,
    with: With,
    /// What the server has, as far as we know.
    server: Option<Stamp>,
    /// The version of the copy that was sent (or downloaded).
    sent: Option<Stamp>,
    /// Seen at the last look; sent when it stays the same.
    last: Option<Stamp>,
    /// Being sent now.
    sending: Option<Stamp>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Info {
    remote: String,
    sent: Option<Stamp>,
}

pub struct Edits {
    dir: PathBuf,
    next: u64,
    pub list: Vec<Edit>,
    looked: Option<Instant>,
    /// Starting programs is left out in tests.
    pub launch: bool,
}

/// What `Edits` wants done.
pub enum Do {
    Queue(String, NewJob),
    Tell(String),
}

fn look(p: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(p).ok()?;
    Some(Stamp { size: m.len(), mtime: m.modified().ok().map(precise), step: 1 })
}

/// Finer than seconds, so that two saves within one second are both seen.
fn precise(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Windows would run this file, or it is not clear what it would do.
pub fn blocked(name: &str, with: &With) -> Option<String> {
    (*with == With::Default && super::local::runs_code(name)).then(|| format!("Opening \"{name}\" would run it as a program on this PC. Use \"Edit as text\" to change it, or download it first."))
}

impl Edits {
    /// Also tidies up after the last run. Copies with changes that never
    /// reached the server are kept; their paths are returned.
    pub fn new(dir: PathBuf) -> (Edits, Vec<String>) {
        let mut kept = Vec::new();
        for d in std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let info: Option<Info> = std::fs::read(d.join("info.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
            let file = std::fs::read_dir(d.join("f")).into_iter().flatten().flatten().map(|e| e.path()).find(|p| p.is_file());
            if let (Some(i), Some(f)) = (&info, &file) {
                if i.sent.is_some() && look(f) != i.sent {
                    kept.push(format!("Changes to {} were not sent to the server. They are in {}", i.remote, f.display()));
                    continue;
                }
            }
            let _ = std::fs::remove_dir_all(&d);
        }
        (Edits { dir, next: 1, list: Vec::new(), looked: None, launch: true }, kept)
    }

    pub fn open(&mut self, site: &str, remote: &str, with: With) -> Result<Do, String> {
        let name = super::path::name_of(remote);
        if let Some(e) = blocked(name, &with) {
            return Err(e);
        }
        if let Some(e) = self.list.iter().find(|e| e.site == site && e.remote == remote) {
            if e.state != State::Downloading {
                self.start(e)?;
            }
            return Ok(Do::Tell(format!("{name} is already open. It is sent to the server whenever you save it.")));
        }
        // Each copy in a folder of its own: the name stays as it is.
        let home = self.dir.join(crate::model::new_id()).join("f");
        std::fs::create_dir_all(&home).map_err(|e| format!("Could not create a folder for the copy: {e}"))?;
        let copy = super::path::local_child(&home, name).unwrap_or_else(|| home.join("file.txt"));
        // Ids of edits must not meet those of an earlier run of the queue.
        let id = self.next;
        self.next += 1;
        self.list.push(Edit { id, site: site.into(), remote: remote.into(), copy: copy.clone(), state: State::Downloading, with, server: None, sent: None, last: None, sending: None });
        Ok(Do::Queue(site.into(), NewJob { up: false, local: copy, remote: remote.into(), rule: Rule::Overwrite, edit: Some(id), ..Default::default() }))
    }

    fn start(&self, e: &Edit) -> Result<(), String> {
        if !self.launch {
            return Ok(());
        }
        match &e.with {
            With::Program(p) => {
                let p = if p.trim().is_empty() { "notepad.exe" } else { p.trim().trim_matches('"') };
                std::process::Command::new(p).arg(&e.copy).spawn().map(|_| ()).map_err(|x| format!("Could not start {p}: {x}. Choose another editor in Settings."))
            }
            With::Default => open_with_windows(&e.copy),
        }
    }

    fn write_info(&self, e: &Edit) {
        if let Some(d) = e.copy.parent().and_then(Path::parent) {
            let _ = std::fs::write(d.join("info.json"), serde_json::to_vec(&Info { remote: e.remote.clone(), sent: e.sent }).unwrap_or_default());
        }
    }

    /// The queue finished a job of an edit.
    pub fn finished(&mut self, id: u64, r: Result<Option<Stamp>, String>) -> Option<Do> {
        let i = self.list.iter().position(|e| e.id == id)?;
        let name = super::path::name_of(&self.list[i].remote).to_string();
        if self.list[i].state == State::Downloading {
            return match r {
                Ok(server) => {
                    let e = &mut self.list[i];
                    e.server = server;
                    e.sent = look(&e.copy);
                    e.last = e.sent;
                    e.state = State::Watching;
                    self.write_info(&self.list[i]);
                    self.start(&self.list[i]).err().map(Do::Tell)
                }
                Err(m) => {
                    self.close(id);
                    Some(Do::Tell(format!("{name} could not be opened. {m}")))
                }
            };
        }
        let e = &mut self.list[i];
        match r {
            Ok(server) => {
                e.server = server.or(e.server);
                e.sent = e.sending.take();
                e.state = State::Watching;
                self.write_info(&self.list[i]);
                Some(Do::Tell(format!("{name} was saved to the server.")))
            }
            Err(m) => {
                // Not tried again by itself; the next save or "Send now" does.
                e.last = e.sending.take();
                e.state = State::NotSent(m.clone());
                Some(Do::Tell(format!("{name} was NOT saved to the server. {m}")))
            }
        }
    }

    /// Looks for saved changes, about once a second. Only small local lookups.
    pub fn poll(&mut self) -> Vec<Do> {
        if self.list.is_empty() || self.looked.is_some_and(|t| t.elapsed() < Duration::from_millis(900)) {
            return vec![];
        }
        self.looked = Some(Instant::now());
        let mut out = Vec::new();
        for e in &mut self.list {
            let waiting = match &e.state {
                State::Watching => e.sent,
                State::NotSent(_) => e.last,
                _ => continue,
            };
            let Some(now) = look(&e.copy) else { continue };
            if Some(now) == waiting {
                continue;
            }
            // The same at two looks, and nobody is writing.
            if e.sending != Some(now) || std::fs::File::open(&e.copy).is_err() {
                e.sending = Some(now);
                continue;
            }
            out.push(Self::send(e, Rule::Ask));
        }
        out
    }

    fn send(e: &mut Edit, rule: Rule) -> Do {
        e.state = State::Uploading;
        Do::Queue(e.site.clone(), NewJob { up: true, local: e.copy.clone(), remote: e.remote.clone(), rule, expect: Some(e.server.unwrap_or_default()), edit: Some(e.id), ..Default::default() })
    }

    /// "Send now", after an upload that failed.
    pub fn send_now(&mut self, id: u64) -> Option<Do> {
        let e = self.list.iter_mut().find(|e| e.id == id && matches!(e.state, State::Watching | State::NotSent(_)))?;
        e.sending = Some(look(&e.copy)?);
        Some(Self::send(e, Rule::Ask))
    }

    /// Changes that the server does not have yet.
    pub fn unsent(&self) -> Vec<&Edit> {
        self.list.iter().filter(|e| matches!(e.state, State::Uploading | State::NotSent(_)) || (e.state == State::Watching && look(&e.copy).is_some_and(|n| Some(n) != e.sent))).collect()
    }

    /// Stops watching and deletes the copy.
    pub fn close(&mut self, id: u64) {
        if let Some(i) = self.list.iter().position(|e| e.id == id) {
            let e = self.list.remove(i);
            remove_copy(&e);
        }
    }

    /// When HostForge ends: copies with unsent changes stay on the disk.
    pub fn end(&mut self) {
        let keep: Vec<u64> = self.unsent().iter().map(|e| e.id).collect();
        for e in std::mem::take(&mut self.list) {
            if !keep.contains(&e.id) {
                remove_copy(&e);
            }
        }
    }
}

fn remove_copy(e: &Edit) {
    if let Some(d) = e.copy.parent().and_then(Path::parent) {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[cfg(windows)]
pub fn open_with_windows(p: &Path) -> Result<(), String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let file = HSTRING::from(p.as_os_str());
    for verb in [w!("open"), w!("openas")] {
        let r = unsafe { ShellExecuteW(None, verb, &file, None, None, SW_SHOWNORMAL) }.0 as isize;
        if r > 32 {
            return Ok(());
        }
        // 31: no program for this kind of file. Ask which one.
        if r != 31 {
            break;
        }
    }
    Err(format!("Windows could not open {}. Try \"Edit as text\".", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
}
#[cfg(not(windows))]
pub fn open_with_windows(_: &Path) -> Result<(), String> {
    Err("Windows only.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll_twice(e: &mut Edits) -> Vec<Do> {
        for _ in 0..2 {
            e.looked = None;
            let v = e.poll();
            if !v.is_empty() {
                return v;
            }
        }
        vec![]
    }

    #[test]
    fn watch_save_and_leftovers() {
        let d = crate::testserver::temp_dir("edit");
        let (mut e, kept) = Edits::new(d.clone());
        e.launch = false;
        assert!(kept.is_empty());
        assert!(e.open("s", "/x/run.bat", With::Default).is_err());
        let Ok(Do::Queue(_, j)) = e.open("s", "/x/site.conf", With::Program(String::new())) else { panic!() };
        let copy = j.local.clone();
        assert!(copy.starts_with(&d) && copy.ends_with("site.conf") && !j.up);
        std::fs::write(&copy, "one").unwrap();
        let server = Stamp { size: 3, mtime: Some(5), step: 1 };
        assert!(e.finished(1, Ok(Some(server))).is_none());
        assert!(poll_twice(&mut e).is_empty() && e.unsent().is_empty());
        std::fs::write(&copy, "two!").unwrap();
        assert_eq!(e.unsent().len(), 1);
        let v = poll_twice(&mut e);
        let Some(Do::Queue(_, j)) = v.first() else { panic!() };
        assert!(j.up && j.expect == Some(server) && j.edit == Some(1));
        // A refused upload is not repeated until the next save.
        e.finished(1, Err("No.".into()));
        assert!(poll_twice(&mut e).is_empty() && e.unsent().len() == 1);
        assert!(matches!(e.send_now(1), Some(Do::Queue(..))));
        let sent = Stamp { size: 4, mtime: Some(9), step: 1 };
        e.finished(1, Ok(Some(sent)));
        assert!(e.unsent().is_empty() && poll_twice(&mut e).is_empty());
        // Ends with an unsent change: the copy survives and is reported.
        std::fs::write(&copy, "three").unwrap();
        e.end();
        assert!(copy.exists());
        let (mut e, kept) = Edits::new(d.clone());
        assert_eq!(kept.len(), 1);
        assert!(kept[0].contains("/x/site.conf"));
        // Without changes nothing is left behind.
        e.launch = false;
        let Ok(Do::Queue(_, j)) = e.open("s", "/y/con", With::Program(String::new())) else { panic!() };
        std::fs::write(&j.local, "x").unwrap();
        e.finished(1, Ok(None));
        e.end();
        assert!(!j.local.exists());
        crate::testserver::remove_dir(&d);
    }
}
