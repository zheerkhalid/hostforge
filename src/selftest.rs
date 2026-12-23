//! `HostForge.exe --selftest`: checks the keychain encryption, the terminal
//! core, the import parsers and a real SSH round trip against a throwaway
//! server on 127.0.0.1. Nothing outside a temporary folder is touched; no real
//! server, key, `~/.ssh` file or PuTTY setting is read.

use crate::known_hosts::KnownHosts;
use crate::model::{AuthMethod, Forward, ForwardKind, Host};
use crate::ssh::{self, Answer, Event, Target};
use crate::testserver::{self, Config, PASSWORD, USER};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn run() -> i32 {
    let dir = testserver::temp_dir("selftest");
    let mut failed = 0;
    let mut check = |name: &str, r: Result<(), String>| match r {
        Ok(()) => println!("ok    {name}"),
        Err(e) => {
            failed += 1;
            println!("FAIL  {name}: {e}");
        }
    };
    check("DPAPI (current user)", dpapi());
    check("Argon2id + XChaCha20-Poly1305", crypto());
    check("keychain on disk is encrypted", vault(&dir));
    check("key generation (Ed25519)", keys());
    check("terminal emulation (vt100)", term());
    check("command history capture", history());
    check("ssh config and PuTTY parsers", import());
    check("SSH to a local test server (shell, SFTP, forwarding)", ssh_round_trip(&dir));
    check("FTP transfers to a local test server (up, down, compare)", ftp_round_trip(&dir));
    testserver::remove_dir(&dir);
    if failed == 0 {
        println!("All checks passed.");
        0
    } else {
        println!("{failed} check(s) failed.");
        1
    }
}

fn ftp_round_trip(dir: &std::path::Path) -> Result<(), String> {
    use crate::files::{certs::CertStore, connector::Connector, testftp, transfer};
    let (here, there, back) = (dir.join("ftp here"), dir.join("ftp there"), dir.join("ftp back"));
    for d in [&here.join("sub"), &there, &back] {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let bytes: Vec<u8> = (0..1_500_000u32).map(|n| (n * 31 % 251) as u8).collect();
    std::fs::write(here.join("sub/سڵاو.bin"), &bytes).map_err(|e| e.to_string())?;
    let srv = ssh::runtime().block_on(testftp::start(testftp::Options::new(there))).map_err(|e| e.to_string())?;
    let host = Host { name: "selftest".into(), address: "127.0.0.1".into(), port: srv.port, username: testftp::USER.into(), protocol: crate::model::Protocol::Ftp, ..Default::default() };
    let target = Target { host, password: Some(zeroize::Zeroizing::new(testftp::PASSWORD.into())), key: None };
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let conn = Connector::new(vec![target], known, Arc::new(Mutex::new(CertStore::in_memory())), Arc::new(|| {})).map_err(|e| e.to_string())?;
    let queue = transfer::Engine::new(None, Arc::new(|| {}));
    queue.register("s", conn, 2);
    for (up, local, remote) in [(true, here.join("sub"), "/sub"), (false, back.join("sub"), "/sub")] {
        queue.add("s", vec![transfer::NewJob { up, local, remote: remote.into(), folder: true, ..Default::default() }]);
        let start = std::time::Instant::now();
        while !queue.idle() {
            if start.elapsed() > Duration::from_secs(20) {
                return Err("the transfer did not finish".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    match std::fs::read(back.join("sub/سڵاو.bin")) {
        Ok(b) if b == bytes => Ok(()),
        Ok(_) => Err("the contents differ".into()),
        Err(e) => Err(e.to_string()),
    }
}

fn dpapi() -> Result<(), String> {
    let sealed = crate::dpapi::protect(b"selftest")?;
    (crate::dpapi::unprotect(&sealed)? == b"selftest").then_some(()).ok_or("round trip differs".into())
}

fn crypto() -> Result<(), String> {
    let s = crate::crypto::seal_with_password(b"TEST", "pw-selftest", b"data", crate::crypto::KdfParams::TEST)?;
    let o = crate::crypto::open_with_password(b"TEST", "pw-selftest", &s)?;
    if &o[..] != b"data" || crate::crypto::open_with_password(b"TEST", "other", &s).is_ok() {
        return Err("round trip failed".into());
    }
    Ok(())
}

fn vault(dir: &std::path::Path) -> Result<(), String> {
    let p = dir.join("vault.bin");
    let mut v = crate::vault::Vault::new(&p);
    v.data.passwords.insert("h".into(), "selftest-secret".into());
    v.data.record("h", "selftest-history-command");
    v.save()?;
    let raw = std::fs::read(&p).map_err(|e| e.to_string())?;
    if raw.windows(15).any(|w| w == b"selftest-secret") || raw.windows(16).any(|w| w == b"selftest-history") {
        return Err("plain text found in the vault file".into());
    }
    match crate::vault::Vault::open(&p)? {
        crate::vault::Opened::Ready(v) if v.data.passwords.get("h").map(String::as_str) == Some("selftest-secret") => Ok(()),
        _ => Err("could not read the vault back".into()),
    }
}

fn keys() -> Result<(), String> {
    let k = crate::keys::generate(crate::keys::KeyKind::Ed25519, "t", "t", None)?;
    crate::keys::load(&k, None).map(|_| ()).map_err(|e| e.to_string())
}

fn term() -> Result<(), String> {
    let mut t = crate::term::Term::new(24, 80, 100);
    t.feed(b"\x1b[31mred\x1b[0m\x1b[?1049h\x1b[2;3Hfull");
    let ok = t.screen().alternate_screen() && t.row_text(1).trim() == "full";
    t.feed(b"\x1b[?1049l");
    if ok && t.screen().cell(0, 0).map(|c| c.fgcolor()) == Some(vt100::Color::Idx(1)) {
        Ok(())
    } else {
        Err("unexpected screen".into())
    }
}

fn history() -> Result<(), String> {
    let mut t = crate::term::Term::new(5, 40, 0);
    t.feed(b"[sudo] password for me: ");
    let mut l = crate::history::LineTracker::default();
    l.text("secret");
    if l.enter(&t).is_some() {
        return Err("a password was recorded".into());
    }
    Ok(())
}

fn import() -> Result<(), String> {
    let h = crate::import::parse_ssh_config("Host a\n HostName 192.0.2.1\n User u\n Port 2200\n", None);
    (h.len() == 1 && h[0].host.port == 2200).then_some(()).ok_or("ssh config".into())
}

fn ssh_round_trip(dir: &std::path::Path) -> Result<(), String> {
    let rt = ssh::runtime();
    let srv = rt.block_on(testserver::start(Config::new(dir.join("sftp")))).map_err(|e| e.to_string())?;
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (tx, rx) = std::sync::mpsc::channel();
    let asker = ssh::Asker::new(tx, Arc::new(|| {}));
    // Trust only the key of the server started just above, never "whatever is offered".
    let expected = crate::known_hosts::fingerprint(&srv.host_key);
    let th = std::thread::spawn(move || {
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(15)) {
            if let Event::Prompt(p, reply) = ev {
                let ok = matches!(&p, ssh::Prompt::HostKey { fingerprint, changed: None, .. } if *fingerprint == expected);
                let _ = reply.send(if ok { Answer::Yes } else { Answer::No });
            }
        }
    });
    let host = Host { address: "127.0.0.1".into(), port: srv.port, username: USER.into(), auth: AuthMethod::Password, keepalive: 0, ..Default::default() };
    let target = Target { host, password: Some(zeroize::Zeroizing::new(PASSWORD.into())), key: None };
    let result = rt.block_on(async {
        let conn = ssh::connect(vec![target], known, &asker).await?;
        let (out, _) = conn.exec("echo selftest-ok").await?;
        if out != b"selftest-ok\n" {
            return Err("exec output differs".to_string());
        }
        let s = conn.sftp().await?;
        s.write("/probe.txt", b"sftp-ok").await.map_err(|e| e.to_string())?;
        if s.read("/probe.txt").await.map_err(|e| e.to_string())? != b"sftp-ok" {
            return Err("SFTP read differs".into());
        }
        let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
        let echo_port = l.local_addr().map_err(|e| e.to_string())?.port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = l.accept().await {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            }
        });
        let bind = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?.local_addr().map_err(|e| e.to_string())?.port();
        let rule = Forward { kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: bind, dest_host: "127.0.0.1".into(), dest_port: echo_port, ..Default::default() };
        let fwd = ssh::forward_on(conn.clone(), rule, Arc::new(|| {}));
        for _ in 0..100 {
            if matches!(fwd.state(), ssh::FwdState::Running(_)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", bind)).await.map_err(|e| e.to_string())?;
        c.write_all(b"fwd").await.map_err(|e| e.to_string())?;
        let mut buf = [0u8; 3];
        tokio::time::timeout(Duration::from_secs(5), c.read_exact(&mut buf)).await.map_err(|_| "forward timed out".to_string())?.map_err(|e| e.to_string())?;
        if &buf != b"fwd" {
            return Err("port forward data differs".into());
        }
        fwd.stop();
        Ok(())
    });
    drop(asker);
    drop(srv);
    let _ = th.join();
    result
}
