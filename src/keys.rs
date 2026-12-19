//! SSH keys in the keychain: generate (Ed25519, RSA), import (OpenSSH, PEM,
//! PKCS#8, PuTTY .ppk), show the public key, and load for authentication.

use crate::vault::KeyEntry;
use russh::keys::ssh_key::private::{KeypairData, RsaKeypair};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, HashAlg, PrivateKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Ed25519,
    Rsa3072,
    Rsa4096,
}

impl KeyKind {
    pub fn label(self) -> &'static str {
        match self {
            KeyKind::Ed25519 => "Ed25519 (recommended)",
            KeyKind::Rsa3072 => "RSA 3072",
            KeyKind::Rsa4096 => "RSA 4096",
        }
    }
}

fn entry_from(key: &PrivateKey, name: &str, private: String, encrypted: bool) -> Result<KeyEntry, String> {
    let public = key.public_key().to_openssh().map_err(|e| e.to_string())?;
    Ok(KeyEntry {
        id: crate::model::new_id(),
        name: name.to_string(),
        private,
        public,
        algorithm: key.algorithm().as_str().to_string(),
        fingerprint: key.public_key().fingerprint(HashAlg::Sha256).to_string(),
        passphrase: None,
        encrypted,
        created: crate::model::now(),
    })
}

/// Makes a new key. With a passphrase, the stored private key is encrypted with it too.
pub fn generate(kind: KeyKind, name: &str, comment: &str, passphrase: Option<&str>) -> Result<KeyEntry, String> {
    let mut rng = rand::rng();
    let mut key = match kind {
        KeyKind::Ed25519 => PrivateKey::random(&mut rng, Algorithm::Ed25519).map_err(|e| e.to_string())?,
        KeyKind::Rsa3072 | KeyKind::Rsa4096 => {
            let bits = if kind == KeyKind::Rsa3072 { 3072 } else { 4096 };
            let pair = RsaKeypair::random(&mut rng, bits).map_err(|e| e.to_string())?;
            PrivateKey::new(KeypairData::from(pair), comment).map_err(|e| e.to_string())?
        }
    };
    key.set_comment(comment);
    let (stored, encrypted) = match passphrase.filter(|p| !p.is_empty()) {
        Some(p) => (key.encrypt(&mut rng, p).map_err(|e| e.to_string())?, true),
        None => (key.clone(), false),
    };
    let text = stored.to_openssh(LineEnding::LF).map_err(|e| e.to_string())?;
    entry_from(&key, name, text.to_string(), encrypted)
}

#[derive(Debug, PartialEq)]
pub enum ImportError {
    /// The key is protected and the passphrase is needed to read it.
    NeedsPassphrase,
    WrongPassphrase,
    Other(String),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportError::NeedsPassphrase => write!(f, "This key is protected by a passphrase."),
            ImportError::WrongPassphrase => write!(f, "Wrong passphrase."),
            ImportError::Other(e) => write!(f, "{e}"),
        }
    }
}

fn looks_encrypted(text: &str) -> bool {
    text.contains("ENCRYPTED") || text.contains("Encryption: aes") || {
        PrivateKey::from_openssh(text.trim()).map(|k| k.is_encrypted()).unwrap_or(false)
    }
}

/// Reads a private key file's text into a keychain entry. The text is stored as
/// given (still encrypted if it was); `passphrase` is only used to check it.
pub fn import(text: &str, name: &str, passphrase: Option<&str>) -> Result<KeyEntry, ImportError> {
    let text = text.replace("\r\n", "\n");
    if text.trim().starts_with("ssh-") || text.trim().starts_with("ecdsa-") {
        return Err(ImportError::Other("This is a public key. Choose the private key file (the one without .pub).".into()));
    }
    let encrypted = looks_encrypted(&text);
    // OpenSSH keys keep the public half in the clear: no passphrase needed to import.
    if let Ok(k) = PrivateKey::from_openssh(text.trim()) {
        if k.is_encrypted() {
            if let Some(p) = passphrase.filter(|p| !p.is_empty()) {
                k.decrypt(p).map_err(|_| ImportError::WrongPassphrase)?;
            }
        }
        return entry_from(&k, name, text, k.is_encrypted()).map_err(ImportError::Other);
    }
    match russh::keys::decode_secret_key(&text, passphrase.filter(|p| !p.is_empty())) {
        Ok(k) => entry_from(&k, name, text, encrypted).map_err(ImportError::Other),
        Err(_) if encrypted && passphrase.is_none_or(str::is_empty) => Err(ImportError::NeedsPassphrase),
        Err(_) if encrypted => Err(ImportError::WrongPassphrase),
        Err(e) => Err(ImportError::Other(format!("HostForge could not read this key ({e}). Supported: OpenSSH, PEM, PKCS#8 and PuTTY .ppk."))),
    }
}

/// Loads a key for authentication. `passphrase` falls back to the remembered one.
pub fn load(entry: &KeyEntry, passphrase: Option<&str>) -> Result<PrivateKey, ImportError> {
    let pass = passphrase.or(entry.passphrase.as_deref()).filter(|p| !p.is_empty());
    if entry.encrypted && pass.is_none() {
        return Err(ImportError::NeedsPassphrase);
    }
    let text = entry.private.trim();
    if let Ok(k) = PrivateKey::from_openssh(text) {
        if k.is_encrypted() {
            return k.decrypt(pass.unwrap_or_default()).map_err(|_| ImportError::WrongPassphrase);
        }
        return Ok(k);
    }
    russh::keys::decode_secret_key(&entry.private, pass).map_err(|e| if entry.encrypted { ImportError::WrongPassphrase } else { ImportError::Other(e.to_string()) })
}

/// The private key in OpenSSH format, for "Export private key…". Encrypted with
/// `passphrase` when one is given.
pub fn export_private(entry: &KeyEntry, current: Option<&str>, new_passphrase: Option<&str>) -> Result<String, ImportError> {
    let key = load(entry, current)?;
    let key = match new_passphrase.filter(|p| !p.is_empty()) {
        Some(p) => key.encrypt(&mut rand::rng(), p).map_err(|e| ImportError::Other(e.to_string()))?,
        None => key,
    };
    key.to_openssh(LineEnding::LF).map(|s| s.to_string()).map_err(|e| ImportError::Other(e.to_string()))
}

/// The command that installs a public key on a server (shown in the Keychain page).
pub fn install_command(public: &str) -> String {
    let p = public.trim().replace('\'', "");
    format!("mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo '{p}' >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_and_load_ed25519() {
        let e = generate(KeyKind::Ed25519, "laptop", "me@laptop", None).unwrap();
        assert!(e.public.starts_with("ssh-ed25519 "));
        assert!(e.fingerprint.starts_with("SHA256:"));
        assert!(!e.encrypted);
        let k = load(&e, None).unwrap();
        assert_eq!(k.public_key().to_openssh().unwrap(), e.public);
    }

    #[test]
    fn encrypted_key_needs_passphrase() {
        let e = generate(KeyKind::Ed25519, "k", "c", Some("pass phrase")).unwrap();
        assert!(e.encrypted);
        assert_eq!(load(&e, None).unwrap_err(), ImportError::NeedsPassphrase);
        assert_eq!(load(&e, Some("nope")).unwrap_err(), ImportError::WrongPassphrase);
        assert!(load(&e, Some("pass phrase")).is_ok());
        // Re-import of the encrypted text works without the passphrase (public half is clear).
        let again = import(&e.private, "k2", None).unwrap();
        assert_eq!(again.fingerprint, e.fingerprint);
        assert!(again.encrypted);
        assert_eq!(import(&e.private, "k3", Some("bad")).unwrap_err(), ImportError::WrongPassphrase);
    }

    #[test]
    fn export_reencrypts() {
        let e = generate(KeyKind::Ed25519, "k", "c", None).unwrap();
        let out = export_private(&e, None, Some("new pass")).unwrap();
        let imported = import(&out, "x", None).unwrap();
        assert!(imported.encrypted);
        assert!(load(&imported, Some("new pass")).is_ok());
    }

    #[test]
    fn public_key_file_rejected() {
        let e = generate(KeyKind::Ed25519, "k", "c", None).unwrap();
        assert!(matches!(import(&e.public, "x", None), Err(ImportError::Other(_))));
    }

    #[test]
    fn install_command_quotes() {
        assert!(install_command("ssh-ed25519 AAAA x").contains("'ssh-ed25519 AAAA x'"));
    }
}
