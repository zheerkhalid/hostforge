//! The keychain: passwords, private keys, passphrases, command history and
//! snippets, in one encrypted file (`vault.bin`).
//!
//! - By default it is sealed with Windows DPAPI for the current user.
//! - With a master password it is sealed with Argon2id + XChaCha20-Poly1305,
//!   and nothing can be read until the password is typed.
//!
//! The decrypted JSON only ever exists in memory, and is wiped when dropped.

use crate::crypto::{self, KdfParams};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use zeroize::{Zeroize, Zeroizing};

const FILE_MAGIC: &[u8; 4] = b"HFV1";
const PW_MAGIC: &[u8; 4] = b"HFMK";
const MODE_DPAPI: u8 = 1;
const MODE_MASTER: u8 = 2;
/// Most commands kept per host.
pub const HISTORY_LIMIT: usize = 2000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
// Field-level defaults: the type wipes itself on Drop, so serde cannot
// take fields out of a whole default value.
pub struct KeyEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// OpenSSH (or PEM / PuTTY) text of the private key, possibly passphrase-protected.
    #[serde(default)]
    pub private: String,
    /// `ssh-ed25519 AAAA... comment`
    #[serde(default)]
    pub public: String,
    #[serde(default)]
    pub algorithm: String,
    #[serde(default)]
    pub fingerprint: String,
    /// Remembered passphrase, if the user chose to save it.
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default)]
    pub created: i64,
}

/// Copies of a key are handed to connections; each copy wipes its secret
/// text and remembered passphrase when it is dropped.
impl Drop for KeyEntry {
    fn drop(&mut self) {
        self.private.zeroize();
        if let Some(p) = &mut self.passphrase {
            p.zeroize();
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HistoryEntry {
    pub cmd: String,
    pub last: i64,
    pub count: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Snippet {
    pub id: String,
    pub name: String,
    pub body: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
// Field-level defaults: the type wipes itself on Drop, so serde cannot
// take fields out of a whole default value.
pub struct VaultData {
    /// Host id → password.
    #[serde(default)]
    pub passwords: BTreeMap<String, String>,
    #[serde(default)]
    pub keys: Vec<KeyEntry>,
    /// Host id → commands, newest last.
    #[serde(default)]
    pub history: BTreeMap<String, Vec<HistoryEntry>>,
    #[serde(default)]
    pub snippets: Vec<Snippet>,
}

/// Copies (a backup being written, a backup being restored) wipe themselves too.
impl Drop for VaultData {
    fn drop(&mut self) {
        self.wipe();
    }
}

impl VaultData {
    /// Overwrites every secret in memory (called when the vault is dropped or locked).
    pub fn wipe(&mut self) {
        for v in self.passwords.values_mut() {
            v.zeroize();
        }
        for k in &mut self.keys {
            k.private.zeroize();
            if let Some(p) = &mut k.passphrase {
                p.zeroize();
            }
        }
        for list in self.history.values_mut() {
            for e in list {
                e.cmd.zeroize();
            }
        }
        for s in &mut self.snippets {
            s.body.zeroize();
        }
    }
}

impl VaultData {
    pub fn key(&self, id: &str) -> Option<&KeyEntry> {
        self.keys.iter().find(|k| k.id == id)
    }

    /// Adds a command to a host's history (moves an existing one to the end).
    pub fn record(&mut self, host_id: &str, cmd: &str) {
        let cmd = cmd.trim();
        if cmd.is_empty() || cmd.len() > 4000 {
            return;
        }
        let list = self.history.entry(host_id.to_string()).or_default();
        let mut count = 0;
        if let Some(i) = list.iter().position(|e| e.cmd == cmd) {
            count = list[i].count;
            list.remove(i);
        }
        list.push(HistoryEntry { cmd: cmd.to_string(), last: crate::model::now(), count: count + 1 });
        if list.len() > HISTORY_LIMIT {
            let extra = list.len() - HISTORY_LIMIT;
            list.drain(..extra);
        }
    }

    /// Adds another list of commands (from a backup), by time.
    pub fn merge_history(&mut self, host_id: &str, other: &[HistoryEntry]) {
        if other.is_empty() {
            return;
        }
        let list = self.history.entry(host_id.to_string()).or_default();
        for o in other {
            match list.iter_mut().find(|e| e.cmd == o.cmd) {
                Some(e) => {
                    e.last = e.last.max(o.last);
                    e.count = e.count.max(o.count);
                }
                None => list.push(o.clone()),
            }
        }
        list.sort_by_key(|e| e.last);
        let extra = list.len().saturating_sub(HISTORY_LIMIT);
        list.drain(..extra);
    }

    pub fn clear_history(&mut self, host_id: Option<&str>) {
        match host_id {
            Some(id) => {
                self.history.remove(id);
            }
            None => self.history.clear(),
        }
    }
}

#[derive(Clone)]
enum Mode {
    Dpapi,
    Master { key: Zeroizing<[u8; 32]>, salt: [u8; 16], kdf: KdfParams },
}

/// Result of opening the vault file.
pub enum Opened {
    Ready(Vault),
    /// Sealed with a master password; call [`Vault::unlock`].
    NeedsPassword,
}

pub struct Vault {
    path: PathBuf,
    mode: Mode,
    pub data: VaultData,
}

impl Drop for Vault {
    fn drop(&mut self) {
        self.data.wipe();
    }
}

impl Vault {
    /// An empty, DPAPI-sealed vault that is not written until [`Vault::save`].
    pub fn new(path: &Path) -> Vault {
        Vault { path: path.to_path_buf(), mode: Mode::Dpapi, data: VaultData::default() }
    }

    /// A vault held only in memory (demo mode): `save` does nothing.
    pub fn in_memory() -> Vault {
        Vault { path: PathBuf::new(), mode: Mode::Dpapi, data: VaultData::default() }
    }

    pub fn open(path: &Path) -> Result<Opened, String> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Opened::Ready(Vault::new(path))),
            Err(e) => return Err(format!("Could not read the keychain: {e}")),
        };
        if bytes.len() < 5 || &bytes[..4] != FILE_MAGIC {
            return Err("The keychain file is damaged.".into());
        }
        match bytes[4] {
            MODE_DPAPI => {
                let plain = Zeroizing::new(crate::dpapi::unprotect(&bytes[5..])?);
                let data = serde_json::from_slice(&plain).map_err(|_| "The keychain file is damaged.".to_string())?;
                Ok(Opened::Ready(Vault { path: path.to_path_buf(), mode: Mode::Dpapi, data }))
            }
            MODE_MASTER => Ok(Opened::NeedsPassword),
            _ => Err("The keychain was written by a newer HostForge.".into()),
        }
    }

    pub fn is_master(path: &Path) -> bool {
        std::fs::read(path).map(|b| b.len() > 5 && &b[..4] == FILE_MAGIC && b[4] == MODE_MASTER).unwrap_or(false)
    }

    pub fn unlock(path: &Path, password: &str) -> Result<Vault, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("Could not read the keychain: {e}"))?;
        if bytes.len() < 5 || &bytes[..4] != FILE_MAGIC || bytes[4] != MODE_MASTER {
            return Err("The keychain is not protected by a master password.".into());
        }
        let blob = &bytes[5..];
        let (kdf, salt) = crypto::read_header(PW_MAGIC, blob)?;
        let key = crypto::derive_key(password, &salt, kdf)?;
        let plain = crypto::open_with_key(PW_MAGIC, &key, blob).map_err(|_| "Wrong master password.".to_string())?;
        let data = serde_json::from_slice(&plain).map_err(|_| "The keychain file is damaged.".to_string())?;
        Ok(Vault { path: path.to_path_buf(), mode: Mode::Master { key, salt, kdf }, data })
    }

    pub fn has_master_password(&self) -> bool {
        matches!(self.mode, Mode::Master { .. })
    }

    /// Turns the master password on (Some) or off (None, back to DPAPI), then saves.
    pub fn set_master_password(&mut self, password: Option<&str>, kdf: KdfParams) -> Result<(), String> {
        let mode = match password {
            Some(pw) => {
                if pw.chars().count() < 8 {
                    return Err("Use at least 8 characters for the master password.".into());
                }
                let salt: [u8; 16] = crypto::random_bytes();
                let key = crypto::derive_key(pw, &salt, kdf)?;
                Mode::Master { key, salt, kdf }
            }
            None => Mode::Dpapi,
        };
        let before = std::mem::replace(&mut self.mode, mode);
        // If it could not be saved, the file still has the old protection, and
        // later saves must not quietly switch to a password reported as failed.
        self.save().inspect_err(|_| self.mode = before)
    }

    /// Starts over with an empty keychain. The file that cannot be opened is
    /// kept under another name; returns that name.
    pub fn start_over(path: &Path) -> Result<(Vault, PathBuf), String> {
        let aside = crate::paths::set_aside(path).map_err(|e| format!("Could not rename the keychain file: {e}"))?;
        Ok((Vault::new(path), aside))
    }

    pub fn save(&self) -> Result<(), String> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        let plain = Zeroizing::new(serde_json::to_vec(&self.data).map_err(|e| e.to_string())?);
        let mut out = FILE_MAGIC.to_vec();
        match &self.mode {
            Mode::Dpapi => {
                out.push(MODE_DPAPI);
                out.extend(crate::dpapi::protect(&plain)?);
            }
            Mode::Master { key, salt, kdf } => {
                out.push(MODE_MASTER);
                out.extend(crypto::seal_with_key(PW_MAGIC, key, salt, *kdf, &plain)?);
            }
        }
        crate::paths::write_atomic(&self.path, &out).map_err(|e| format!("Could not save the keychain: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hostforge-vault-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("vault.bin")
    }

    #[test]
    fn dpapi_round_trip_and_nothing_in_plain_text() {
        let p = temp("dpapi");
        let mut v = Vault::new(&p);
        v.data.passwords.insert("h1".into(), "Sup3rSecretPassw0rd".into());
        v.data.record("h1", "sudo systemctl restart nginx-unique-cmd");
        v.save().unwrap();
        let raw = std::fs::read(&p).unwrap();
        for needle in [&b"Sup3rSecret"[..], b"nginx-unique-cmd", b"systemctl", b"passwords", b"history"] {
            assert!(!raw.windows(needle.len()).any(|w| w == needle), "plain text found on disk");
        }
        let Opened::Ready(v2) = Vault::open(&p).unwrap() else { panic!("expected ready") };
        assert_eq!(v2.data.passwords["h1"], "Sup3rSecretPassw0rd");
        assert_eq!(v2.data.history["h1"][0].cmd, "sudo systemctl restart nginx-unique-cmd");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn master_password_round_trip() {
        let p = temp("master");
        let mut v = Vault::new(&p);
        v.data.record("h", "echo master-unique");
        v.set_master_password(Some("a long master password"), KdfParams::TEST).unwrap();
        assert!(Vault::is_master(&p));
        assert!(matches!(Vault::open(&p).unwrap(), Opened::NeedsPassword));
        assert!(Vault::unlock(&p, "wrong password").is_err());
        let mut v2 = Vault::unlock(&p, "a long master password").unwrap();
        assert_eq!(v2.data.history["h"][0].cmd, "echo master-unique");
        let raw = std::fs::read(&p).unwrap();
        assert!(!raw.windows(13).any(|w| w == b"master-unique"));
        // Saving again keeps the master password (no re-derivation needed).
        v2.data.record("h", "second");
        v2.save().unwrap();
        assert_eq!(Vault::unlock(&p, "a long master password").unwrap().data.history["h"].len(), 2);
        // Back to DPAPI.
        v2.set_master_password(None, KdfParams::TEST).unwrap();
        assert!(matches!(Vault::open(&p).unwrap(), Opened::Ready(_)));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_keychain_that_cannot_be_opened_is_kept_when_starting_over() {
        let p = temp("damaged");
        std::fs::write(&p, b"HFV1\x01 not DPAPI data").unwrap();
        assert!(Vault::open(&p).is_err());
        let (mut v, aside) = Vault::start_over(&p).unwrap();
        assert_eq!(std::fs::read(&aside).unwrap(), b"HFV1\x01 not DPAPI data");
        v.data.record("h", "ls");
        v.save().unwrap();
        assert!(matches!(Vault::open(&p).unwrap(), Opened::Ready(_)));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_failed_password_change_is_undone() {
        let p = temp("pwfail");
        let mut v = Vault::new(&p);
        v.save().unwrap();
        // The temporary file cannot be created: a folder has its name.
        std::fs::create_dir_all(p.with_extension("tmp")).unwrap();
        assert!(v.set_master_password(Some("a long master password"), KdfParams::TEST).is_err());
        assert!(!v.has_master_password());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn short_master_password_refused() {
        let mut v = Vault::in_memory();
        assert!(v.set_master_password(Some("short"), KdfParams::TEST).is_err());
    }

    #[test]
    fn history_dedupes_and_caps() {
        let mut d = VaultData::default();
        d.record("h", "ls");
        d.record("h", "pwd");
        d.record("h", "ls");
        let cmds: Vec<_> = d.history["h"].iter().map(|e| (e.cmd.as_str(), e.count)).collect();
        assert_eq!(cmds, [("pwd", 1), ("ls", 2)]);
        for i in 0..HISTORY_LIMIT + 10 {
            d.record("h", &format!("c{i}"));
        }
        assert_eq!(d.history["h"].len(), HISTORY_LIMIT);
        d.clear_history(Some("h"));
        assert!(d.history.is_empty());
    }
}
