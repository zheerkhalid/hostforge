//! Password-based encryption: Argon2id derives a 256-bit key, XChaCha20-Poly1305
//! seals the data. Used for the optional master password and for backups.
//!
//! Layout: `magic(4) | version(1) | m_kib(4) | t(4) | p(4) | salt(16) | nonce(24) | ciphertext+tag`.
//! Everything before the ciphertext is authenticated as associated data, so the
//! parameters cannot be changed without the tag failing.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

pub const HEADER_LEN: usize = 4 + 1 + 12 + 16 + 24;
/// Largest Argon2 memory cost accepted from a file (1 GiB).
const MAX_M_KIB: u32 = 1024 * 1024;
/// Largest Argon2 pass count accepted from a file.
const MAX_T: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfParams {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl KdfParams {
    /// 64 MiB, 3 passes: about half a second on a typical PC.
    pub const STRONG: KdfParams = KdfParams { m_kib: 64 * 1024, t: 3, p: 1 };
    /// Small parameters, for tests only.
    pub const TEST: KdfParams = KdfParams { m_kib: 1024, t: 1, p: 1 };
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("the system random generator failed");
    b
}

/// Derives a 32-byte key from a password with Argon2id.
pub fn derive_key(password: &str, salt: &[u8], kdf: KdfParams) -> Result<Zeroizing<[u8; 32]>, String> {
    let params = Params::new(kdf.m_kib, kdf.t, kdf.p, Some(32)).map_err(|e| format!("Argon2 parameters: {e}"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon.hash_password_into(password.as_bytes(), salt, key.as_mut()).map_err(|e| format!("Argon2: {e}"))?;
    Ok(key)
}

fn header(magic: &[u8; 4], kdf: KdfParams, salt: &[u8; 16], nonce: &[u8; 24]) -> Vec<u8> {
    let mut h = Vec::with_capacity(HEADER_LEN);
    h.extend_from_slice(magic);
    h.push(1);
    h.extend_from_slice(&kdf.m_kib.to_le_bytes());
    h.extend_from_slice(&kdf.t.to_le_bytes());
    h.extend_from_slice(&kdf.p.to_le_bytes());
    h.extend_from_slice(salt);
    h.extend_from_slice(nonce);
    h
}

/// Seals `plain` with a key derived from `password`.
pub fn seal_with_password(magic: &[u8; 4], password: &str, plain: &[u8], kdf: KdfParams) -> Result<Vec<u8>, String> {
    let salt: [u8; 16] = random_bytes();
    let key = derive_key(password, &salt, kdf)?;
    seal_with_key(magic, &key, &salt, kdf, plain)
}

/// Seals with an already derived key (the unlocked vault keeps its key and salt).
pub fn seal_with_key(magic: &[u8; 4], key: &[u8; 32], salt: &[u8; 16], kdf: KdfParams, plain: &[u8]) -> Result<Vec<u8>, String> {
    let nonce: [u8; 24] = random_bytes();
    let mut out = header(magic, kdf, salt, &nonce);
    let cipher = XChaCha20Poly1305::new(key.into());
    let ct = cipher.encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad: &out }).map_err(|_| "encryption failed".to_string())?;
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Reads the KDF parameters and salt of a sealed blob.
pub fn read_header(magic: &[u8; 4], data: &[u8]) -> Result<(KdfParams, [u8; 16]), String> {
    if data.len() < HEADER_LEN + 16 || &data[..4] != magic {
        return Err("This is not a HostForge encrypted file, or it is damaged.".into());
    }
    if data[4] != 1 {
        return Err("This file was made by a newer HostForge.".into());
    }
    let u = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    let kdf = KdfParams { m_kib: u(5), t: u(9), p: u(13) };
    // Refuse absurd parameters: a crafted backup could otherwise ask for
    // gigabytes of memory or minutes of work and hang the window. HostForge
    // itself writes 64 MiB, 3 passes.
    if kdf.m_kib > MAX_M_KIB || kdf.t == 0 || kdf.t > MAX_T || kdf.p == 0 || kdf.p > 16 {
        return Err("The file asks for unreasonable key-derivation settings.".into());
    }
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&data[17..33]);
    Ok((kdf, salt))
}

/// Opens a blob sealed by [`seal_with_password`].
pub fn open_with_password(magic: &[u8; 4], password: &str, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let (kdf, salt) = read_header(magic, data)?;
    let key = derive_key(password, &salt, kdf)?;
    open_with_key(magic, &key, data)
}

pub fn open_with_key(magic: &[u8; 4], key: &[u8; 32], data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    read_header(magic, data)?;
    let (head, ct) = data.split_at(HEADER_LEN);
    let nonce = &head[33..57];
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: head })
        .map(Zeroizing::new)
        .map_err(|_| "Wrong password, or the file is damaged.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_wrong_password() {
        let sealed = seal_with_password(b"TEST", "correct horse", b"secret data", KdfParams::TEST).unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        assert_eq!(&open_with_password(b"TEST", "correct horse", &sealed).unwrap()[..], b"secret data");
        assert!(open_with_password(b"TEST", "wrong", &sealed).is_err());
    }

    #[test]
    fn tampered_header_fails() {
        let mut sealed = seal_with_password(b"TEST", "pw", b"abc", KdfParams::TEST).unwrap();
        sealed[9] ^= 1; // t parameter
        assert!(open_with_password(b"TEST", "pw", &sealed).is_err());
        let mut sealed = seal_with_password(b"TEST", "pw", b"abc", KdfParams::TEST).unwrap();
        let n = sealed.len() - 1;
        sealed[n] ^= 1;
        assert!(open_with_password(b"TEST", "pw", &sealed).is_err());
    }

    #[test]
    fn absurd_params_rejected() {
        let mut sealed = seal_with_password(b"TEST", "pw", b"abc", KdfParams::TEST).unwrap();
        sealed[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_header(b"TEST", &sealed).is_err());
        // 4 GiB was accepted before 1.0.1; now 1 GiB is the limit.
        sealed[5..9].copy_from_slice(&(4 * 1024 * 1024u32).to_le_bytes());
        assert!(read_header(b"TEST", &sealed).is_err());
        let mut sealed = seal_with_password(b"TEST", "pw", b"abc", KdfParams::TEST).unwrap();
        sealed[9..13].copy_from_slice(&64u32.to_le_bytes());
        assert!(read_header(b"TEST", &sealed).is_err());
        let sealed = seal_with_password(b"TEST", "pw", b"abc", KdfParams::STRONG).unwrap();
        assert_eq!(read_header(b"TEST", &sealed).unwrap().0, KdfParams::STRONG);
    }
}
