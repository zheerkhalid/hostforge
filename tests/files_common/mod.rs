//! What the file-transfer tests share: throwaway servers on 127.0.0.1, a site
//! that answers questions, and a queue.
#![allow(dead_code)]

use hostforge::files::certs::CertStore;
use hostforge::files::connector::Connector;
use hostforge::files::testftp::{self, Options, TestFtp};
use hostforge::files::transfer::{Engine, Event as QEvent, Finished, NewJob, Rule};
use hostforge::known_hosts::KnownHosts;
use hostforge::model::{Host, Protocol};
use hostforge::ssh::{runtime, Answer, Event, Prompt, Remember, Target};
use hostforge::testserver::{self, TestServer};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub fn block<F: std::future::Future>(f: F) -> F::Output {
    runtime().block_on(f)
}

pub struct Tmp(pub PathBuf);
impl Tmp {
    pub fn new(tag: &str) -> Tmp {
        Tmp(testserver::temp_dir(tag))
    }
    pub fn dir(&self, n: &str) -> PathBuf {
        let d = self.0.join(n);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        testserver::remove_dir(&self.0);
    }
}

/// Stands in for Windows: knows one certificate at most.
#[derive(Debug, Default)]
pub struct FakeWindows(pub Option<Vec<u8>>);

impl ServerCertVerifier for FakeWindows {
    fn verify_server_cert(&self, end: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        if self.0.as_deref() == Some(end.as_ref()) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer))
        }
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &hostforge::files::certs::provider().signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &hostforge::files::certs::provider().signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        hostforge::files::certs::provider().signature_verification_algorithms.supported_schemes()
    }
}

/// A new self-signed certificate and a server that uses it.
pub fn tls(only12: bool) -> (Arc<rustls::ServerConfig>, Vec<u8>) {
    let c = rcgen::generate_simple_self_signed(vec!["ftp.test".to_string(), "127.0.0.1".to_string()]).unwrap();
    let der = c.cert.der().to_vec();
    let key = PrivateKeyDer::try_from(c.key_pair.serialize_der()).unwrap();
    let versions: &[&rustls::SupportedProtocolVersion] = if only12 { &[&rustls::version::TLS12] } else { rustls::ALL_VERSIONS };
    let mut s = rustls::ServerConfig::builder_with_provider(hostforge::files::certs::provider()).with_protocol_versions(versions).unwrap().with_no_client_auth().with_single_cert(vec![CertificateDer::from(der.clone())], key).unwrap();
    s.session_storage = rustls::server::ServerSessionMemoryCache::new(256);
    (Arc::new(s), der)
}

pub fn ftp(o: Options) -> TestFtp {
    block(testftp::start(o)).unwrap()
}

pub fn sshd(cfg: testserver::Config) -> TestServer {
    block(testserver::start(cfg)).unwrap()
}

/// A site with someone who answers its questions.
pub struct Site {
    pub conn: Arc<Connector>,
    pub certs: Arc<Mutex<CertStore>>,
    pub prompts: Arc<Mutex<Vec<Prompt>>>,
    pub remembered: Arc<Mutex<Vec<String>>>,
    pub notices: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

pub struct Setup {
    pub host: Host,
    pub password: Option<String>,
    /// Typed when asked.
    pub typed: String,
    pub trust: bool,
    pub windows: FakeWindows,
    pub certs: CertStore,
}

impl Setup {
    pub fn ftp(port: u16, p: Protocol) -> Setup {
        let host = Host { name: "ftp".into(), address: "127.0.0.1".into(), port, username: testftp::USER.into(), protocol: p, keepalive: 0, ..Default::default() };
        Setup { host, password: Some(testftp::PASSWORD.into()), typed: testftp::PASSWORD.into(), trust: true, windows: FakeWindows(None), certs: CertStore::in_memory() }
    }
    pub fn ssh(port: u16) -> Setup {
        let host = Host { name: "ssh".into(), address: "127.0.0.1".into(), port, username: testserver::USER.into(), keepalive: 0, ..Default::default() };
        Setup { host, password: Some(testserver::PASSWORD.into()), typed: testserver::PASSWORD.into(), trust: true, windows: FakeWindows(None), certs: CertStore::in_memory() }
    }
    pub fn go(self) -> Site {
        let certs = Arc::new(Mutex::new(self.certs));
        let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
        let t = Target { host: self.host, password: self.password.map(Zeroizing::new), key: None };
        let conn = Connector::with_verifier(vec![t], known, certs.clone(), Arc::new(|| {}), Arc::new(self.windows)).unwrap();
        let s = Site { conn: conn.clone(), certs, prompts: Default::default(), remembered: Default::default(), notices: Default::default(), stop: Default::default() };
        let (prompts, remembered, notices, stop) = (s.prompts.clone(), s.remembered.clone(), s.notices.clone(), s.stop.clone());
        let (typed, trust) = (self.typed, self.trust);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                for e in conn.poll() {
                    match e {
                        Event::Prompt(p, reply) => {
                            let a = match &p {
                                Prompt::HostKey { changed: None, .. } => Answer::Yes,
                                Prompt::Certificate { .. } if trust => Answer::Yes,
                                Prompt::HostKey { .. } | Prompt::Certificate { .. } => Answer::No,
                                Prompt::Interactive { prompts, .. } => Answer::Many(prompts.iter().map(|_| Zeroizing::new(typed.clone())).collect()),
                                _ => Answer::Secret { value: Zeroizing::new(typed.clone()), remember: true },
                            };
                            prompts.lock().unwrap().push(p);
                            let _ = reply.send(a);
                        }
                        Event::Remember(Remember::Password { value, .. }) => remembered.lock().unwrap().push(value.to_string()),
                        Event::Notice(n) => notices.lock().unwrap().push(n),
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        s
    }
}

pub fn queue(site: &Site, max: usize) -> Engine {
    let e = Engine::new(None, Arc::new(|| {}));
    e.hurry(20);
    e.register("s", site.conn.clone(), max);
    e
}

pub fn wait(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(secs), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until the queue is empty; returns what it did.
pub fn finish(e: &Engine, secs: u64) -> Finished {
    let mut done = None;
    let t = Instant::now();
    while done.is_none() {
        for ev in e.events() {
            if let QEvent::AllDone(f) = ev {
                done = Some(f);
            }
        }
        if t.elapsed() > Duration::from_secs(secs) {
            panic!("the queue did not finish: {:#?}\nqueue {:#?}\nfailed {:#?}\nask {:#?}", e.summary(), e.queue_rows(0, 5), e.failed_rows(0, 5), e.first_ask());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done.unwrap()
}

pub fn up(local: &Path, remote: &str) -> NewJob {
    NewJob { up: true, local: local.into(), remote: remote.into(), folder: local.is_dir(), ..Default::default() }
}
pub fn down(remote: &str, local: &Path, folder: bool) -> NewJob {
    NewJob { up: false, local: local.into(), remote: remote.into(), folder, ..Default::default() }
}
pub fn rule(j: NewJob, r: Rule) -> NewJob {
    NewJob { rule: r, ..j }
}

/// Bytes that do not repeat, so that a piece in the wrong place is noticed.
pub fn data(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut v = Vec::with_capacity(len + 8);
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(len);
    v
}

pub fn hash(p: &Path) -> String {
    hostforge::files::certs::sha256(&std::fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
}

/// Relative paths, contents and times (seconds) of a folder.
pub fn tree(root: &Path) -> Vec<(String, String, i64)> {
    fn walk(d: &Path, rel: &str, out: &mut Vec<(String, String, i64)>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { n } else { format!("{rel}/{n}") };
            let m = e.metadata().unwrap();
            if m.is_dir() {
                out.push((format!("{r}/"), String::new(), 0));
                walk(&e.path(), &r, out);
            } else {
                out.push((r, hash(&e.path()), hostforge::files::time::unix(m.modified().unwrap())));
            }
        }
    }
    let mut out = vec![];
    walk(root, "", &mut out);
    out.sort();
    out
}

pub fn age(p: &Path, ts: i64) {
    std::fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(hostforge::files::time::system(ts)).unwrap();
}

/// Folders, an empty folder, an empty file, Kurdish and Arabic names, spaces.
pub fn sample(root: &Path) {
    for (i, (n, len)) in [("a.txt", 11), ("empty", 0), ("سڵاو جیهان.txt", 700), ("sub/العربية.bin", 70_000), ("sub/deep er/big file.bin", 3_000_001), ("sub/deep er/#1 & [x] %20.txt", 5)].into_iter().enumerate() {
        let p = root.join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data(len, i as u64 + 1)).unwrap();
        age(&p, 1_700_000_000 + i as i64 * 86_400 + 7);
    }
    std::fs::create_dir_all(root.join("sub/nothing here")).unwrap();
}
