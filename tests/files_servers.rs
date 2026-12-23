//! SFTP, FTP and FTPS connections against throwaway servers on 127.0.0.1 that
//! behave like the many kinds found in practice.

mod files_common;
use files_common::*;
use hostforge::files::connector::Purpose;
use hostforge::files::error::{FsError, Kind};
use hostforge::files::ops::{self, Progress};
use hostforge::files::testftp::{self, Options, Style};
use hostforge::files::types::{FileKind, Fut, RemoteFs, Sink, Source};
use hostforge::model::Protocol;
use hostforge::ssh::Prompt;
use hostforge::testserver::{self, Config};
use std::sync::atomic::Ordering::SeqCst;

struct Get(Vec<u8>);
impl Sink for Get {
    fn put<'a>(&'a mut self, d: &'a [u8]) -> Fut<'a, Result<(), FsError>> {
        self.0.extend_from_slice(d);
        Box::pin(async { Ok(()) })
    }
}
struct Put(Vec<u8>, usize);
impl Source for Put {
    fn fill<'a>(&'a mut self, b: &'a mut [u8]) -> Fut<'a, Result<usize, FsError>> {
        // Odd sizes, as a slow disk would give them.
        let n = b.len().min(self.0.len() - self.1).min(30_011);
        b[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
        self.1 += n;
        Box::pin(async move { Ok(n) })
    }
}

fn open(s: &Site) -> Result<Box<dyn RemoteFs>, FsError> {
    block(s.conn.open(Purpose::Transfer))
}

/// Everything a connection has to do, on any server.
fn everything(fs: &mut dyn RemoteFs, base: &str, resume: bool) {
    block(async {
        assert!(fs.list(base).await.unwrap().is_empty());
        let dir = format!("{base}/پەڕگەکان  و more");
        fs.mkdir(&dir).await.unwrap();
        assert!(fs.mkdir(&dir).await.is_err());
        let file = format!("{dir}/ملف 1.bin");
        let bytes = data(2_345_678, 9);
        fs.write(&file, 0, &mut Put(bytes.clone(), 0)).await.unwrap();
        let e = fs.stat(&file, true).await.unwrap().unwrap();
        assert_eq!((e.size, e.kind), (2_345_678, FileKind::File));
        assert!(fs.stat(&format!("{dir}/no"), true).await.unwrap().is_none());
        assert_eq!(fs.stat(&dir, true).await.unwrap().unwrap().kind, FileKind::Dir);
        let mut g = Get(vec![]);
        fs.read(&file, 0, &mut g).await.unwrap();
        assert!(g.0 == bytes, "contents differ");
        if resume {
            let mut g = Get(vec![]);
            fs.read(&file, 2_000_001, &mut g).await.unwrap();
            assert!(g.0 == bytes[2_000_001..], "the rest differs");
            let part = format!("{dir}/part");
            fs.write(&part, 0, &mut Put(bytes[..1_000_003].to_vec(), 0)).await.unwrap();
            fs.write(&part, 1_000_003, &mut Put(bytes[1_000_003..].to_vec(), 0)).await.unwrap();
            let mut g = Get(vec![]);
            fs.read(&part, 0, &mut g).await.unwrap();
            assert!(g.0 == bytes, "appended contents differ");
            fs.unlink(&part).await.unwrap();
        }
        if fs.caps().set_mtime {
            fs.set_mtime(&file, 1_600_000_123).await.unwrap();
            assert_eq!(fs.stat(&file, true).await.unwrap().unwrap().mtime, Some(1_600_000_123));
        }
        if fs.caps().chmod {
            fs.chmod(&file, 0o750).await.unwrap();
            let l = fs.list(&dir).await.unwrap();
            assert_eq!(l[0].perms, Some(0o750), "{l:?}");
        }
        fs.write(&format!("{dir}/none"), 0, &mut Put(vec![], 0)).await.unwrap();
        let mut g = Get(vec![]);
        fs.read(&format!("{dir}/none"), 0, &mut g).await.unwrap();
        assert!(g.0.is_empty());
        let l = fs.list(&dir).await.unwrap();
        let mut names: Vec<_> = l.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["none", "ملف 1.bin"]);
        fs.rename(&file, &format!("{base}/moved.bin")).await.unwrap();
        assert_eq!(fs.stat(&format!("{base}/moved.bin"), true).await.unwrap().unwrap().size, 2_345_678);
        // After an error the connection still works.
        assert_eq!(fs.read(&file, 0, &mut Get(vec![])).await.unwrap_err().kind, Kind::NotFound);
        assert!(fs.rmdir(&dir).await.is_err(), "not empty");
        assert!(fs.list(&format!("{base}/no such folder")).await.is_err());
        let o = ops::delete(fs, &[dir, format!("{base}/moved.bin")], &Progress::default()).await.unwrap();
        assert_eq!((o.done, o.failed.len()), (3, 0));
        assert!(fs.list(base).await.unwrap().is_empty());
        fs.ping().await.unwrap();
        assert!(fs.usable());
        fs.close().await;
    });
}

fn run_ftp(tag: &str, p: Protocol, change: impl FnOnce(&mut Options, &mut Setup)) -> (Tmp, testftp::TestFtp, Site) {
    let t = Tmp::new(tag);
    let mut o = Options::new(t.dir("srv"));
    std::fs::create_dir_all(o.root.join("base")).unwrap();
    let mut s = Setup::ftp(0, p);
    change(&mut o, &mut s);
    let resume = o.rest;
    let srv = ftp(o);
    s.host.port = srv.port;
    let site = s.go();
    let mut fs = open(&site).unwrap();
    everything(fs.as_mut(), "/base", resume);
    drop(fs);
    (t, srv, site)
}

#[test]
fn sftp() {
    let t = Tmp::new("fs-sftp");
    std::fs::create_dir_all(t.dir("srv").join("base")).unwrap();
    let srv = sshd(Config::new(t.dir("srv")));
    let site = Setup::ssh(srv.port).go();
    everything(open(&site).unwrap().as_mut(), "/base", true);
    assert!(matches!(site.prompts.lock().unwrap()[..], [Prompt::HostKey { .. }]));
}

#[test]
fn ftp_modern() {
    let (_t, srv, site) = run_ftp("fs-ftp", Protocol::Ftp, |_, _| {});
    assert!(srv.shared.said("MLSD") > 0 && srv.shared.said("EPSV") > 0 && srv.shared.said("PASV") == 0);
    let log = site.conn.log.text();
    assert!(!log.contains(testftp::PASSWORD) && log.contains("PASS"), "{log}");
    assert!(site.prompts.lock().unwrap().is_empty());
}

#[test]
fn ftp_old_unix() {
    let (_t, srv, _) = run_ftp("fs-unix", Protocol::Ftp, |o, _| {
        (o.mlsd, o.epsv, o.mfmt, o.appe, o.pasv_ip, o.zone) = (false, false, false, false, [10, 1, 2, 3], 3 * 3600);
    });
    // The private address of PASV is not used, or nothing would have arrived.
    assert!(srv.shared.said("LIST") > 0 && srv.shared.said("PASV") > 0);
}

#[test]
fn ftp_dos_without_resume_or_size() {
    run_ftp("fs-dos", Protocol::Ftp, |o, _| {
        (o.mlsd, o.rest, o.appe, o.size, o.mfmt, o.style) = (false, false, false, false, false, Style::Dos);
    });
}

#[test]
fn ftp_active() {
    let (_t, srv, _) = run_ftp("fs-active", Protocol::Ftp, |_, s| s.host.files.active = true);
    assert!(srv.shared.said("PORT") + srv.shared.said("EPRT") > 0 && srv.shared.said("EPSV") == 0);
}

#[test]
fn ftp_other_encoding() {
    let (_t, srv, _) = run_ftp("fs-enc", Protocol::Ftp, |o, s| {
        (o.utf8, o.encoding) = (false, encoding_rs::Encoding::for_label(b"windows-1256"));
        s.host.files.encoding = "windows-1256".into();
    });
    assert!(srv.shared.commands.lock().unwrap().iter().any(|c| c.contains("ملف 1.bin")), "arrived in the server's encoding");
}

#[test]
fn ftps_with_session_reuse_required() {
    for only12 in [false, true] {
        let (_t, srv, site) = run_ftp("fs-tls", Protocol::FtpsExplicit, |o, _| {
            (o.tls, o.require_reuse, o.require_tls) = (Some(tls(only12).0), true, true);
        });
        assert!(srv.shared.reused.load(SeqCst) > 5);
        let c = srv.shared.commands.lock().unwrap();
        assert!(c.iter().any(|x| x == "PROT P") && !c.iter().any(|x| x == "PROT C"));
        assert!(matches!(site.prompts.lock().unwrap()[..], [Prompt::Certificate { .. }]));
    }
}

#[test]
fn ftps_implicit() {
    run_ftp("fs-implicit", Protocol::FtpsImplicit, |o, _| (o.tls, o.implicit) = (Some(tls(false).0), true));
}

#[test]
fn never_falls_back_to_plain_ftp() {
    let t = Tmp::new("fs-nodown");
    let srv = ftp(Options::new(t.dir("srv")));
    let site = Setup::ftp(srv.port, Protocol::FtpsExplicit).go();
    let e = open(&site).err().unwrap();
    assert!(e.message.to_lowercase().contains("encrypt"), "{}", e.message);
    assert_eq!((srv.shared.said("USER"), srv.shared.said("PASS")), (0, 0));
}

#[test]
fn plain_ftp_to_a_server_that_wants_tls_says_so() {
    let t = Tmp::new("fs-wanttls");
    let mut o = Options::new(t.dir("srv"));
    (o.tls, o.require_tls) = (Some(tls(false).0), true);
    let srv = ftp(o);
    let e = open(&Setup::ftp(srv.port, Protocol::Ftp).go()).err().unwrap();
    assert!(e.message.contains("FTPS"), "{}", e.message);
}

#[test]
fn certificate_is_pinned_and_a_change_stops() {
    let t = Tmp::new("fs-cert");
    let mut o = Options::new(t.dir("srv"));
    let (conf, der) = tls(false);
    o.tls = Some(conf);
    let srv = ftp(o);
    // Refused: nothing secret was sent.
    let mut s = Setup::ftp(srv.port, Protocol::FtpsExplicit);
    s.trust = false;
    let site = s.go();
    assert_eq!(open(&site).err().unwrap().kind, Kind::Certificate);
    assert_eq!((srv.shared.said("USER"), srv.shared.said("PASS")), (0, 0));
    match &site.prompts.lock().unwrap()[..] {
        [Prompt::Certificate { problem, .. }] => {
            assert_eq!(problem.info.sha256, hostforge::files::certs::sha256(&der));
            assert!(problem.info.names.iter().any(|n| n == "ftp.test") && problem.info.self_signed() && problem.changed_from.is_none());
        }
        p => panic!("{p:?}"),
    }
    // Trusted: pinned, and not asked again.
    let site = Setup::ftp(srv.port, Protocol::FtpsExplicit).go();
    open(&site).unwrap();
    open(&site).unwrap();
    assert_eq!(site.prompts.lock().unwrap().len(), 1);
    let pin = site.certs.lock().unwrap().get("127.0.0.1", srv.port).unwrap().sha256.clone();
    assert_eq!(pin, hostforge::files::certs::sha256(&der));

    // Another certificate was trusted before: stops, also when Windows likes the new one.
    for public in [false, true] {
        let mut s = Setup::ftp(srv.port, Protocol::FtpsExplicit);
        s.trust = false;
        let old = hostforge::files::certs::CertInfo::read(&tls(false).1);
        s.certs.trust(&old, "127.0.0.1", srv.port).unwrap();
        s.windows = FakeWindows(public.then(|| der.clone()));
        srv.shared.commands.lock().unwrap().clear();
        let site = s.go();
        let e = open(&site).err().unwrap();
        assert!(e.kind == Kind::Certificate && e.message.contains("CHANGED"), "{}", e.message);
        assert_eq!(srv.shared.said("USER"), 0);
        assert!(matches!(&site.prompts.lock().unwrap()[..], [Prompt::Certificate { problem, .. }] if problem.changed_from.as_deref() == Some(old.sha256.as_str()) && problem.public == public));
    }
    // A certificate Windows trusts needs no question.
    let mut s = Setup::ftp(srv.port, Protocol::FtpsExplicit);
    s.windows = FakeWindows(Some(der));
    let site = s.go();
    open(&site).unwrap();
    assert!(site.prompts.lock().unwrap().is_empty() && site.certs.lock().unwrap().pins.is_empty());
}

#[test]
fn windows_refuses_a_self_signed_certificate() {
    // The real check of Windows, which only looks at the certificate it is given.
    let t = Tmp::new("fs-win");
    let mut o = Options::new(t.dir("srv"));
    o.tls = Some(tls(false).0);
    let srv = ftp(o);
    let mut s = Setup::ftp(srv.port, Protocol::FtpsExplicit);
    s.trust = false;
    let (host, pw) = (s.host.clone(), s.password.clone());
    let known = std::sync::Arc::new(std::sync::Mutex::new(hostforge::known_hosts::KnownHosts::in_memory()));
    let certs = std::sync::Arc::new(std::sync::Mutex::new(hostforge::files::certs::CertStore::in_memory()));
    let c = hostforge::files::connector::Connector::new(vec![hostforge::ssh::Target { host, password: pw.map(zeroize::Zeroizing::new), key: None }], known, certs, std::sync::Arc::new(|| {})).unwrap();
    let c2 = c.clone();
    let asked = std::thread::spawn(move || loop {
        for e in c2.poll() {
            if let hostforge::ssh::Event::Prompt(p, r) = e {
                let _ = r.send(hostforge::ssh::Answer::No);
                return matches!(p, Prompt::Certificate { .. });
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    });
    assert_eq!(block(c.open(Purpose::Browse)).err().unwrap().kind, Kind::Certificate);
    assert!(asked.join().unwrap());
}

#[test]
fn wrong_password_is_asked_again_and_the_right_one_kept() {
    let t = Tmp::new("fs-pw");
    let srv = ftp(Options::new(t.dir("srv")));
    let mut s = Setup::ftp(srv.port, Protocol::Ftp);
    s.password = Some("old secret".into());
    let site = s.go();
    open(&site).unwrap();
    assert!(matches!(site.prompts.lock().unwrap()[..], [Prompt::Password { retry: true, .. }]));
    wait("the password is kept", 5, || !site.remembered.lock().unwrap().is_empty());
    assert_eq!(*site.remembered.lock().unwrap(), [testftp::PASSWORD]);
    // The next connection knows it.
    open(&site).unwrap();
    assert_eq!(site.prompts.lock().unwrap().len(), 1);
    let log = site.conn.log.text();
    assert!(!log.contains("old secret") && !log.contains(testftp::PASSWORD));

    let mut s = Setup::ftp(srv.port, Protocol::Ftp);
    (s.password, s.typed) = (Some("a".into()), "b".into());
    let site = s.go();
    assert_eq!(open(&site).err().unwrap().kind, Kind::Auth);
    assert_eq!(site.prompts.lock().unwrap().len(), 2, "gives up before the account gets locked");
    assert!(site.remembered.lock().unwrap().is_empty());

    let mut s = Setup::ftp(srv.port, Protocol::Ftp);
    (s.password, s.host.files.anonymous) = (None, true);
    open(&s.go()).unwrap();

    let srv = sshd(Config::new(t.dir("ssh")));
    let mut s = Setup::ssh(srv.port);
    (s.password, s.typed) = (Some("a".into()), "b".into());
    let site = s.go();
    assert_eq!(open(&site).err().unwrap().kind, Kind::Auth);
}

#[test]
fn hostile_names_are_not_listed() {
    let t = Tmp::new("fs-hostile");
    let evil = ["../up.txt", "..", ".", "a/b", "/etc/passwd", "nul\0x"];
    for mlsd in [true, false] {
        let mut o = Options::new(t.dir("srv"));
        o.mlsd = mlsd;
        o.extra = evil.iter().map(|n| if mlsd { format!("type=file;size=3; {n}") } else { format!("-rw-r--r-- 1 a a 3 Jan 01 2024 {n}") }).collect();
        let srv = ftp(o);
        let mut fs = open(&Setup::ftp(srv.port, Protocol::Ftp).go()).unwrap();
        let l = block(fs.list("/")).unwrap();
        assert!(l.iter().all(|e| !e.name.contains('/') && !e.name.contains('\0') && e.name != ".."), "{l:?}");
    }
    let mut c = Config::new(t.dir("srv"));
    c.hostile_names = true;
    let srv = sshd(c);
    let mut fs = open(&Setup::ssh(srv.port).go()).unwrap();
    let l = block(fs.list("/")).unwrap();
    assert!(l.iter().all(|e| !e.name.contains('/') && e.name != ".."), "{l:?}");
}

#[test]
fn deleting_does_not_follow_links() {
    let t = Tmp::new("fs-links");
    let root = t.dir("srv");
    std::fs::create_dir_all(root.join("precious")).unwrap();
    std::fs::write(root.join("precious/keep.txt"), "x").unwrap();
    std::fs::create_dir_all(root.join("trash/in")).unwrap();
    std::fs::write(root.join("trash/in/a"), "x").unwrap();
    let ftpd = ftp(Options::new(root.clone()));
    let mut old = Options::new(root.clone());
    old.mlsd = false;
    let oldd = ftp(old);
    let mut hide = Options::new(root.clone());
    hide.hide_links = true;
    let hided = ftp(hide);
    let cfg = Config::new(root.clone());
    let shared = cfg.shared.clone();
    let ssh = sshd(cfg);
    for (n, site) in [Setup::ftp(ftpd.port, Protocol::Ftp).go(), Setup::ftp(oldd.port, Protocol::Ftp).go(), Setup::ssh(ssh.port).go(), Setup::ftp(hided.port, Protocol::Ftp).go()].iter().enumerate() {
        std::fs::create_dir_all(root.join("trash/in")).unwrap();
        for l in [&ftpd.shared.links, &oldd.shared.links, &shared.links, &hided.shared.links] {
            let mut l = l.lock().unwrap();
            l.insert("/trash/link".into(), "/precious".into());
            l.insert("/top".into(), "/precious".into());
        }
        let mut fs = open(site).unwrap();
        let l = block(fs.list("/trash")).unwrap();
        let link = l.iter().find(|e| e.name == "link").unwrap();
        // The last one hides that it is a link.
        assert!(n == 3 || link.is_link() && !link.is_dir(), "server {n}");
        // Opens as a folder, though.
        assert_eq!(block(fs.list("/trash/link")).unwrap().len(), 1, "server {n}");
        let o = block(ops::delete(fs.as_mut(), &["/trash".into(), "/top".into()], &Progress::default())).unwrap();
        assert!(o.failed.is_empty(), "server {n}: {:?}", o.failed);
        assert!(!root.join("trash").exists() && root.join("precious/keep.txt").exists(), "server {n}");
        assert!(block(ops::delete(fs.as_mut(), &["/".into()], &Progress::default())).is_err());
    }
}

#[test]
fn recursive_permissions_find_and_move() {
    let t = Tmp::new("fs-ops");
    let root = t.dir("srv");
    sample(&root);
    let srv = ftp(Options::new(root.clone()));
    let mut fs = open(&Setup::ftp(srv.port, Protocol::Ftp).go()).unwrap();
    let f = fs.as_mut();
    block(async {
        let pr = Progress::default();
        let o = ops::chmod(f, &["/sub".into()], 0o640, 0o750, true, &pr).await.unwrap();
        assert!(o.failed.is_empty() && o.done == 6, "{o:?}");
        assert_eq!(f.stat("/sub/deep er", true).await.unwrap().unwrap().perms, Some(0o750));
        assert_eq!(f.stat("/sub/deep er/big file.bin", true).await.unwrap().unwrap().perms, Some(0o640));
        let found = std::sync::Mutex::new(vec![]);
        ops::find(f, "/", "*.BIN", &pr, &found).await.unwrap();
        let mut n: Vec<_> = found.lock().unwrap().iter().map(|x| x.rel.clone()).collect();
        n.sort();
        assert_eq!(n, ["sub/deep er/big file.bin", "sub/العربية.bin"]);
        let o = ops::move_into(f, &["/a.txt".into(), "/sub".into()], "/sub/deep er", &pr).await.unwrap();
        assert_eq!((o.done, o.failed.len()), (1, 1), "a folder does not go into itself");
        // One folder refuses: the rest is done, and the reason is reported.
        srv.shared.denied.lock().unwrap().insert("/sub/العربية.bin".into());
        let o = ops::delete(f, &["/sub".into()], &pr).await.unwrap();
        assert!(o.failed.iter().any(|x| x.0 == "/sub/العربية.bin" && x.1.contains("not allowed") || x.1.contains("ermission")), "{o:?}");
        assert!(root.join("sub/العربية.bin").exists() && !root.join("sub/deep er").exists());
        pr.cancel.store(true, SeqCst);
        assert_eq!(ops::delete(f, &["/sub".into()], &pr).await.unwrap_err().kind, Kind::Cancelled);
    });
}

#[test]
fn large_folders() {
    let t = Tmp::new("fs-many");
    let root = t.dir("srv");
    for i in 0..5000 {
        std::fs::write(root.join(format!("file number {i:05}.txt")), "x").unwrap();
    }
    let mut unix = Options::new(root.clone());
    unix.mlsd = false;
    let (a, b, c) = (ftp(Options::new(root.clone())), ftp(unix), sshd(Config::new(root)));
    for s in [Setup::ftp(a.port, Protocol::Ftp), Setup::ftp(b.port, Protocol::Ftp), Setup::ssh(c.port)] {
        let mut fs = open(&s.go()).unwrap();
        assert_eq!(block(fs.list("/")).unwrap().len(), 5000);
    }
}

#[test]
fn beyond_four_gigabytes() {
    let t = Tmp::new("fs-4g");
    let root = t.dir("srv");
    let f = root.join("huge.bin");
    std::fs::write(&f, "").unwrap();
    // A sparse file: it takes no real space.
    let ok = std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&f).output().is_ok_and(|o| o.status.success());
    assert!(ok, "needs NTFS");
    const AT: u64 = 5 * 1024 * 1024 * 1024 + 123;
    let tail = data(300_000, 4);
    {
        use std::io::{Seek, Write};
        let mut h = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
        h.seek(std::io::SeekFrom::Start(AT)).unwrap();
        h.write_all(&tail).unwrap();
    }
    let total = AT + tail.len() as u64;
    let mut unix = Options::new(root.clone());
    (unix.mlsd, unix.appe) = (false, false);
    let (a, b, c) = (ftp(Options::new(root.clone())), ftp(unix), sshd(Config::new(root)));
    for s in [Setup::ftp(a.port, Protocol::Ftp), Setup::ftp(b.port, Protocol::Ftp), Setup::ssh(c.port)] {
        let mut fs = open(&s.go()).unwrap();
        block(async {
            assert_eq!(fs.list("/").await.unwrap()[0].size, total);
            assert_eq!(fs.stat("/huge.bin", true).await.unwrap().unwrap().size, total);
            let mut g = Get(vec![]);
            fs.read("/huge.bin", AT, &mut g).await.unwrap();
            assert!(g.0 == tail);
            fs.write("/huge.bin", total, &mut Put(b"more".to_vec(), 0)).await.unwrap();
            let mut g = Get(vec![]);
            fs.read("/huge.bin", total, &mut g).await.unwrap();
            assert_eq!(g.0, b"more");
        });
        std::fs::OpenOptions::new().write(true).open(&f).unwrap().set_len(total).unwrap();
    }
}

#[test]
fn a_silent_or_strange_server_does_not_hang() {
    use std::io::Write;
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for (i, s) in l.incoming().enumerate() {
            let Ok(mut s) = s else { break };
            // An SSH server, then one that never stops talking.
            if i == 0 {
                let _ = s.write_all(b"SSH-2.0-OpenSSH_9.6\r\n");
                std::thread::sleep(std::time::Duration::from_millis(300));
            } else {
                while s.write_all(&[b'x'; 65536]).is_ok() {}
            }
        }
    });
    for _ in 0..2 {
        let e = open(&Setup::ftp(port, Protocol::Ftp).go()).err().unwrap();
        assert!(!e.message.is_empty());
    }
    let e = open(&Setup::ftp(1, Protocol::Ftp).go()).err().unwrap();
    assert!(e.message.contains("refused"), "{}", e.message);
    let _ = testserver::USER;
}
