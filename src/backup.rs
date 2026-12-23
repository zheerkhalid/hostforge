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
    /// Certificates of FTPS servers the user chose to trust.
    pub certificates: Vec<crate::files::certs::Pin>,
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

/// Adds everything from `b` to the current data. Items with the same id are
/// replaced. Returns how many hosts and keys are new.
pub fn merge(store: &mut Store, vault: &mut VaultData, b: &Backup) -> (usize, usize) {
    // A key that is already here under another id: the restored hosts must use that one.
    let mut same_key: std::collections::HashMap<&str, String> = Default::default();
    let mut keys = 0;
    for k in &b.vault.keys {
        if vault.keys.iter().any(|x| x.id == k.id) {
            continue;
        }
        match vault.keys.iter().find(|x| x.fingerprint == k.fingerprint) {
            Some(x) => {
                same_key.insert(&k.id, x.id.clone());
            }
            None => {
                vault.keys.push(k.clone());
                keys += 1;
            }
        }
    }
    let mut hosts = 0;
    for h in &b.store.hosts {
        let mut h = h.clone();
        if let Some(id) = h.key_id.as_deref().and_then(|k| same_key.get(k)) {
            h.key_id = Some(id.clone());
        }
        match store.hosts.iter_mut().find(|x| x.id == h.id) {
            Some(x) => *x = h,
            None => {
                store.hosts.push(h);
                hosts += 1;
            }
        }
    }
    for f in &b.store.forwards {
        match store.forwards.iter_mut().find(|x| x.id == f.id) {
            Some(x) => *x = f.clone(),
            None => store.forwards.push(f.clone()),
        }
    }
    for g in &b.store.groups {
        if !store.groups.contains(g) {
            store.groups.push(g.clone());
        }
    }
    for (id, pw) in &b.vault.passwords {
        vault.passwords.insert(id.clone(), pw.clone());
    }
    for s in &b.vault.snippets {
        match vault.snippets.iter_mut().find(|x| x.id == s.id) {
            Some(x) => *x = s.clone(),
            None => vault.snippets.push(s.clone()),
        }
    }
    for (id, list) in &b.vault.history {
        vault.merge_history(id, list);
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
        // The time and the count of a command survive.
        assert_eq!(vault.history["h1"], b.vault.history["h1"]);
        // Merging again adds nothing new.
        assert_eq!(merge(&mut store, &mut vault, &back), (0, 0));
        assert!(export(&b, "short", KdfParams::TEST).is_err());
        assert_eq!(vault.history["h1"], b.vault.history["h1"]);
    }

    #[test]
    fn restored_hosts_use_the_key_that_is_already_here() {
        let key = |id: &str| {
            let mut k = crate::vault::KeyEntry::default();
            k.id = id.into();
            k.fingerprint = "SHA256:same".into();
            k
        };
        let mut b = Backup::default();
        b.vault.keys.push(key("old-id"));
        b.store.hosts.push(Host { id: "h".into(), key_id: Some("old-id".into()), ..Default::default() });
        let (mut store, mut vault) = (Store::default(), VaultData::default());
        vault.keys.push(key("new-id"));
        assert_eq!(merge(&mut store, &mut vault, &b), (1, 0));
        assert!(vault.key(store.hosts[0].key_id.as_deref().unwrap()).is_some(), "the host points at a key that does not exist");
    }

    #[test]
    fn older_history_from_a_backup_goes_below_newer_commands() {
        let e = |cmd: &str, last: i64, count: u32| crate::vault::HistoryEntry { cmd: cmd.into(), last, count };
        let mut b = Backup::default();
        b.vault.history.insert("h".into(), vec![e("old", 10, 1), e("both", 20, 7)]);
        let mut vault = VaultData::default();
        vault.history.insert("h".into(), vec![e("both", 50, 2), e("new", 60, 1)]);
        merge(&mut Store::default(), &mut vault, &b);
        assert_eq!(vault.history["h"], [e("old", 10, 1), e("both", 50, 7), e("new", 60, 1)]);
    }
}
