//! Files written by the published versions 1.0.1 and 1.1.0 (tests/fixtures,
//! invented data) must open unchanged.

use hostforge::backup;
use hostforge::model::{AuthMethod, Protocol, Settings, Store};
use hostforge::vault::{Opened, Vault, VaultData};
use std::path::{Path, PathBuf};

fn check_store(s: &Store) {
    assert_eq!((s.hosts.len(), s.forwards.len(), &s.groups[..]), (2, 1, &["Production".to_string()][..]));
    let h = s.host("h-web").unwrap();
    assert_eq!((h.name.as_str(), h.address.as_str(), h.port, h.username.as_str(), h.auth, h.keepalive), ("web-01", "203.0.113.10", 2222, "deploy", AuthMethod::Password, 45));
    assert_eq!((h.tags[1].as_str(), h.color, h.jump.as_deref(), h.startup_command.as_str()), ("سێرڤەر", Some(3), Some("h-jump"), "ls"));
    // New fields get values that change nothing for an SSH host.
    assert_eq!(h.protocol, Protocol::Ssh);
    assert_eq!(h.files, Default::default());
    assert_eq!((s.forwards[0].bind_port, s.forwards[0].dest_port, s.forwards[0].with_terminal), (15432, 5432, true));
}

fn check_vault(v: &VaultData) {
    assert_eq!(v.passwords.get("h-web").map(String::as_str), Some("invented pässword"));
    assert_eq!((v.keys[0].id.as_str(), v.keys[0].private.as_str(), v.snippets[0].body.as_str()), ("k1", "not a real key", "df -h"));
    assert_eq!(v.history["h-web"].len(), 1);
}

#[test]
fn data_of_published_versions_opens_unchanged() {
    for version in ["v1.0.1", "v1.1.0"] {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(version);
        // Work on a copy: opening must not need to write, but may.
        let dir: PathBuf = hostforge::testserver::temp_dir("old-data");
        for f in ["hosts.json", "settings.json", "vault.bin", "old.hfbackup"] {
            std::fs::copy(from.join(f), dir.join(f)).unwrap();
        }
        let s = Store::load_checked(&dir.join("hosts.json"));
        assert!(s.message.is_none() && !s.keep_file, "{version}");
        check_store(&s.value);
        // Saved by this version and read again: nothing is lost.
        s.value.save(&dir.join("hosts.json")).unwrap();
        check_store(&Store::load_checked(&dir.join("hosts.json")).value);

        let set = Settings::load_checked(&dir.join("settings.json"));
        assert!(set.message.is_none(), "{version}");
        assert_eq!((set.value.font_size, set.value.scrollback, set.value.privacy, set.value.welcomed), (17.0, 4321, true, true));
        assert_eq!((set.value.transfers_per_site, set.value.limit_up, set.value.transfer_notice), (Settings::default().transfers_per_site, 0, true));

        assert!(matches!(Vault::open(&dir.join("vault.bin")).unwrap(), Opened::NeedsPassword));
        assert!(Vault::unlock(&dir.join("vault.bin"), "wrong").is_err());
        let v = Vault::unlock(&dir.join("vault.bin"), "fixture master").unwrap();
        check_vault(&v.data);
        v.save().unwrap();
        check_vault(&Vault::unlock(&dir.join("vault.bin"), "fixture master").unwrap().data);

        let b = backup::import(&std::fs::read(dir.join("old.hfbackup")).unwrap(), "fixture backup").unwrap();
        check_store(&b.store);
        check_vault(&b.vault);
        assert!(b.certificates.is_empty());
        hostforge::testserver::remove_dir(&dir);
    }
}
