//! Certificates of FTPS servers: which ones the user chose to trust, and the
//! check itself.
//!
//! A certificate that Windows trusts for that server name is accepted. Any
//! other one is shown to the user with its fingerprint, and is accepted only
//! after an explicit choice; from then on exactly that certificate is expected.
//! A different one stops the connection.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pin {
    pub host: String,
    pub port: u16,
    /// Lower-case hex SHA-256 of the certificate.
    pub sha256: String,
    pub subject: String,
    pub added: i64,
}

#[derive(Default)]
pub struct CertStore {
    pub pins: Vec<Pin>,
    path: PathBuf,
    /// The file is there but cannot be read: nothing is trusted or saved.
    pub load_error: Option<String>,
    /// The file was damaged and set aside; shown once.
    pub message: Option<String>,
}

impl CertStore {
    pub fn load(path: &Path) -> CertStore {
        let mut s = CertStore { path: path.to_path_buf(), ..Default::default() };
        match std::fs::read(path) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(p) => s.pins = p,
                Err(_) => match crate::paths::set_aside(path) {
                    Ok(a) => s.message = Some(format!("The list of trusted certificates could not be read. It was kept as {}. Servers with their own certificate will ask again.", a.display())),
                    Err(e) => s.load_error = Some(format!("The list of trusted certificates ({}) is damaged and could not be set aside: {e}.", path.display())),
                },
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => s.load_error = Some(format!("The list of trusted certificates ({}) could not be opened: {e}. HostForge does not connect with FTPS without it.", path.display())),
        }
        s
    }

    pub fn in_memory() -> CertStore {
        CertStore::default()
    }

    pub fn get(&self, host: &str, port: u16) -> Option<&Pin> {
        self.pins.iter().find(|p| p.host.eq_ignore_ascii_case(host) && p.port == port)
    }

    pub fn trust(&mut self, info: &CertInfo, host: &str, port: u16) -> Result<(), String> {
        self.pins.retain(|p| !(p.host.eq_ignore_ascii_case(host) && p.port == port));
        self.pins.push(Pin { host: host.to_lowercase(), port, sha256: info.sha256.clone(), subject: info.subject.clone(), added: crate::model::now() });
        self.save()
    }

    /// From a backup: servers known here keep what is trusted here.
    pub fn add_missing(&mut self, pins: &[Pin]) -> Result<(), String> {
        let new: Vec<Pin> = pins.iter().filter(|p| self.get(&p.host, p.port).is_none()).cloned().collect();
        if new.is_empty() {
            return Ok(());
        }
        self.pins.extend(new);
        self.save()
    }

    pub fn remove(&mut self, index: usize) -> Result<(), String> {
        if index < self.pins.len() {
            self.pins.remove(index);
        }
        self.save()
    }

    pub fn save(&self) -> Result<(), String> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        if let Some(e) = &self.load_error {
            return Err(e.clone());
        }
        let json = serde_json::to_vec_pretty(&self.pins).map_err(|e| e.to_string())?;
        crate::paths::write_atomic(&self.path, &json).map_err(|e| format!("Could not save the trusted certificates: {e}"))
    }
}

/// What the user sees before deciding.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CertInfo {
    pub sha256: String,
    pub subject: String,
    pub issuer: String,
    pub names: Vec<String>,
    pub from: i64,
    pub until: i64,
}

impl CertInfo {
    pub fn read(der: &[u8]) -> CertInfo {
        let mut i = parse(der).unwrap_or_default();
        i.sha256 = sha256(der);
        i
    }
    pub fn fingerprint(&self) -> String {
        show_fingerprint(&self.sha256)
    }
    pub fn self_signed(&self) -> bool {
        !self.subject.is_empty() && self.subject == self.issuer
    }
}

/// `AB:CD:…`, as other tools print it.
pub fn show_fingerprint(hex: &str) -> String {
    hex.to_uppercase().as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(":")
}

pub fn sha256(b: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, b).as_ref().iter().map(|x| format!("{x:02x}")).collect()
}

/// Reads the fields with the certificate code of Windows.
#[cfg(windows)]
fn parse(der: &[u8]) -> Option<CertInfo> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Security::Cryptography::*;
    let ft = |f: FILETIME| (((f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64) / 10_000_000) - 11_644_473_600;
    unsafe {
        let ctx = CertCreateCertificateContext(X509_ASN_ENCODING, der);
        if ctx.is_null() {
            return None;
        }
        let name = |kind: u32, flags: u32| -> String {
            let n = CertGetNameStringW(ctx, kind, flags, None, None);
            let mut buf = vec![0u16; n as usize];
            CertGetNameStringW(ctx, kind, flags, None, Some(&mut buf));
            String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string()
        };
        const ALL_NAMES: u32 = 2; // CERT_NAME_SEARCH_ALL_NAMES_FLAG
        let info = &*(*ctx).pCertInfo;
        let best = |flags: u32| {
            // The common name, or the whole name when there is none.
            let s = name(CERT_NAME_SIMPLE_DISPLAY_TYPE, flags);
            let full = name(CERT_NAME_RDN_TYPE, flags);
            if full.is_empty() { s } else { full }
        };
        let out = CertInfo {
            sha256: String::new(),
            subject: best(0),
            issuer: best(CERT_NAME_ISSUER_FLAG),
            names: name(CERT_NAME_DNS_TYPE, ALL_NAMES).split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect(),
            from: ft(info.NotBefore),
            until: ft(info.NotAfter),
        };
        let _ = CertFreeCertificateContext(Some(ctx));
        Some(out)
    }
}

#[cfg(not(windows))]
fn parse(_: &[u8]) -> Option<CertInfo> {
    None
}

/// Why a certificate was not accepted.
#[derive(Clone, Debug, PartialEq)]
pub struct CertProblem {
    pub info: CertInfo,
    pub reason: String,
    /// The fingerprint trusted until now, when it is a different one.
    pub changed_from: Option<String>,
    /// Windows trusts the new certificate (it was replaced by a public one).
    pub public: bool,
}

/// Checks the pinned certificate, or asks Windows. It never talks to the user:
/// a refusal is left in `problem` for the caller to show.
#[derive(Debug)]
pub struct Verifier {
    pub pinned: Option<String>,
    pub system: Arc<dyn ServerCertVerifier>,
    pub provider: Arc<CryptoProvider>,
    pub problem: Mutex<Option<CertProblem>>,
}

fn reason(e: &TlsError) -> String {
    let c = match e {
        TlsError::InvalidCertificate(c) => c,
        other => return format!("It could not be checked ({other})."),
    };
    match c {
        CertificateError::UnknownIssuer => "It was not issued by an authority that Windows trusts. Servers often make their own certificate.".into(),
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => "It has expired.".into(),
        CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => "It is not valid yet. Check the date of this PC.".into(),
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => "It was made for another server name.".into(),
        CertificateError::Revoked => "It was revoked by its issuer.".into(),
        other => format!("Windows does not accept it ({other:?})."),
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(&self, end: &CertificateDer<'_>, inter: &[CertificateDer<'_>], name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> Result<ServerCertVerified, TlsError> {
        let fp = sha256(end);
        if self.pinned.as_deref() == Some(fp.as_str()) {
            return Ok(ServerCertVerified::assertion());
        }
        let checked = self.system.verify_server_cert(end, inter, name, ocsp, now);
        let problem = match (&self.pinned, checked) {
            (None, Ok(ok)) => return Ok(ok),
            (None, Err(e)) => CertProblem { info: CertInfo::read(end), reason: reason(&e), changed_from: None, public: false },
            (Some(old), r) => CertProblem {
                info: CertInfo::read(end),
                reason: match &r {
                    Ok(_) => "The new certificate was issued by an authority that Windows trusts.".into(),
                    Err(e) => reason(e),
                },
                changed_from: Some(old.clone()),
                public: r.is_ok(),
            },
        };
        *self.problem.lock().unwrap() = Some(problem);
        Err(TlsError::InvalidCertificate(CertificateError::ApplicationVerificationFailure))
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The certificate check of Windows (its root store and policy).
pub fn system_verifier(provider: &Arc<CryptoProvider>) -> Result<Arc<dyn ServerCertVerifier>, String> {
    rustls_platform_verifier::Verifier::new(provider.clone()).map(|v| Arc::new(v) as _).map_err(|e| format!("Windows certificate checking is not available: {e}"))
}

// Deprecated only because it lacks post-quantum key exchange; the alternative
// needs a C toolchain. TLS 1.2 and 1.3 are complete with it.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_are_kept_and_damaged_files_set_aside() {
        let dir = std::env::temp_dir().join(format!("hostforge-certs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("certificates.json");
        let mut s = CertStore::load(&p);
        let info = CertInfo { sha256: "ab01".into(), subject: "CN=x".into(), ..Default::default() };
        s.trust(&info, "FTP.Example.test", 21).unwrap();
        s.trust(&CertInfo { sha256: "cd02".into(), ..info }, "ftp.example.test", 21).unwrap();
        let s = CertStore::load(&p);
        assert_eq!(s.pins.len(), 1);
        assert_eq!(s.get("ftp.example.TEST", 21).unwrap().sha256, "cd02");
        assert!(s.get("ftp.example.test", 990).is_none());
        std::fs::write(&p, "{ nope").unwrap();
        let s = CertStore::load(&p);
        assert!(s.pins.is_empty() && s.message.is_some() && s.load_error.is_none());
        assert!(dir.join("certificates.json.damaged").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fingerprints() {
        assert_eq!(show_fingerprint("ab01ff"), "AB:01:FF");
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
