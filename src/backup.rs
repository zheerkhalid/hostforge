//! Encrypted export / backup: hosts, forwarding rules, settings and the whole
//! keychain in one file, sealed with a password the user chooses
//! (Argon2id + XChaCha20-Poly1305). It can be opened on another PC.

use crate::crypto::{self, KdfParams};
use crate::model::{Settings, Store};
use crate::vault::VaultData;
use serde::{Deserialize, Serialize};

const MAGIC: &[u8; 4] = b"HFBK";
pub const EXTENSION: &str = "hfbackup";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Backup {
    pub format: u32,
    pub app_version: String,
    pub created: i64,
    pub store: Store,
    pub settings: Settings,
    pub vault: VaultData,
    pub known_hosts: String,
}

pub fn export(b: &Backup, password: &str, kdf: KdfParams) -> Result<Vec<u8>, String> {
    if password.chars().count() < 8 {
        return Err("Use at least 8 characters for the backup password.".into());
    }
    let json = zeroize::Zeroizing::new(serde_json::to_vec(b).map_err(|e| e.to_string())?);
    crypto::seal_with_password(MAGIC, password, &json, kdf)
}

pub fn import(bytes: &[u8], password: &str) -> Result<Backup, String> {
    let plain = crypto::open_with_password(MAGIC, password, bytes)?;
    serde_json::from_slice(&plain).map_err(|_| "The backup is damaged.".to_string())
}

/// Adds everything from `b` to the current data. Items with the same id are replaced.
pub fn merge(store: &mut Store, vault: &mut VaultData, b: &Backup) -> (usize, usize) {
    let mut hosts = 0;
    for h in &b.store.hosts {
        match store.hosts.iter_mut().find(|x| x.id == h.id) {
            Some(x) => *x = h.clone(),
            None => {
                store.hosts.push(h.clone());
                hosts += 1;
            }
        }
    }
    for f in &b.store.forwards {
        if !store.forwards.iter().any(|x| x.id == f.id) {
            store.forwards.push(f.clone());
        }
    }
    for g in &b.store.groups {
        if !store.groups.contains(g) {
            store.groups.push(g.clone());
        }
    }
    let mut keys = 0;
    for k in &b.vault.keys {
        if !vault.keys.iter().any(|x| x.id == k.id || x.fingerprint == k.fingerprint) {
            vault.keys.push(k.clone());
            keys += 1;
        }
    }
    for (id, pw) in &b.vault.passwords {
        vault.passwords.insert(id.clone(), pw.clone());
    }
    for s in &b.vault.snippets {
        if !vault.snippets.iter().any(|x| x.id == s.id) {
            vault.snippets.push(s.clone());
        }
    }
    for (id, list) in &b.vault.history {
        for e in list {
            vault.record(id, &e.cmd);
        }
    }
    (hosts, keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Host;

    #[test]
    fn export_import_merge() {
        let mut b = Backup { format: 1, ..Default::default() };
        b.store.hosts.push(Host { id: "h1".into(), name: "web".into(), ..Default::default() });
        b.vault.passwords.insert("h1".into(), "backup-secret-pw".into());
        b.vault.record("h1", "uptime");
        let bytes = export(&b, "backup password", KdfParams::TEST).unwrap();
        assert!(!bytes.windows(16).any(|w| w == b"backup-secret-pw"));
        assert!(import(&bytes, "wrong password").is_err());
        let back = import(&bytes, "backup password").unwrap();
        assert_eq!(back, b);
        let mut store = Store::default();
        let mut vault = VaultData::default();
        assert_eq!(merge(&mut store, &mut vault, &back), (1, 0));
        assert_eq!(vault.passwords["h1"], "backup-secret-pw");
        assert_eq!(vault.history["h1"][0].cmd, "uptime");
        // Merging again adds nothing new.
        assert_eq!(merge(&mut store, &mut vault, &back), (0, 0));
        assert!(export(&b, "short", KdfParams::TEST).is_err());
    }
}
