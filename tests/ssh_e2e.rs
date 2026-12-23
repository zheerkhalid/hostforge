//! End-to-end tests against the throwaway SSH server in `hostforge::testserver`
//! (127.0.0.1, random port, random host key, temporary folder).
//! No real servers, keys, `~/.ssh` or PuTTY registry are used.

use hostforge::keys::{self, KeyKind};
use hostforge::known_hosts::KnownHosts;
use hostforge::model::{AuthMethod, Forward, ForwardKind, Host};
use hostforge::ssh::{self, Answer, Event, FwdState, Prompt, Target};
use hostforge::term::Term;
use hostforge::testserver::{self, Config, PASSWORD, USER};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

fn host(port: u16, auth: AuthMethod) -> Host {
    Host { name: format!("test-{port}"), address: "127.0.0.1".into(), port, username: USER.into(), auth, keepalive: 0, ..Default::default() }
}

fn pw_target(port: u16, pw: Option<&str>) -> Target {
    Target { host: host(port, AuthMethod::Password), password: pw.map(|p| Zeroizing::new(p.to_string())), key: None }
}

fn notify() -> ssh::Notify {
    Arc::new(|| {})
}

/// Answers prompts the way a careful user would in a test: trusts unknown keys,
/// rejects changed ones, and gives `password` when asked.
fn answer(p: &Prompt, password: &str) -> Answer {
    match p {
        Prompt::HostKey { changed: None, .. } => Answer::Yes,
        Prompt::HostKey { changed: Some(_), .. } | Prompt::Certificate { .. } => Answer::No,
        Prompt::Username { .. } => Answer::Secret { value: Zeroizing::new(USER.into()), remember: false },
        Prompt::Password { .. } | Prompt::Passphrase { .. } => Answer::Secret { value: Zeroizing::new(password.into()), remember: true },
        Prompt::Interactive { prompts, .. } => Answer::Many(prompts.iter().map(|_| Zeroizing::new(password.to_string())).collect()),
    }
}

/// Runs `connect` with an auto-answering prompt thread. Returns the result and every prompt seen.
fn connect_with(chain: Vec<Target>, known: Arc<Mutex<KnownHosts>>, password: &'static str) -> (Result<Arc<ssh::Connection>, String>, Vec<Prompt>, Vec<ssh::Remember>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let asker = ssh::Asker::new(tx, notify());
    let seen = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let s2 = seen.clone();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d2 = done.clone();
    // The connection's handler keeps a sender, so stop on a flag rather than on disconnect.
    let th = std::thread::spawn(move || {
        while !d2.load(std::sync::atomic::Ordering::SeqCst) {
            let Ok(ev) = rx.recv_timeout(Duration::from_millis(20)) else { continue };
            match ev {
                Event::Prompt(p, reply) => {
                    let _ = reply.send(answer(&p, password));
                    s2.lock().unwrap().0.push(p);
                }
                Event::Remember(r) => s2.lock().unwrap().1.push(r),
                _ => {}
            }
        }
    });
    let res = ssh::runtime().block_on(ssh::connect(chain, known, &asker));
    drop(asker);
    std::thread::sleep(Duration::from_millis(50));
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    th.join().unwrap();
    let (p, r) = std::mem::take(&mut *seen.lock().unwrap());
    (res, p, r)
}

fn start_server(cfg: Config) -> testserver::TestServer {
    ssh::runtime().block_on(testserver::start(cfg)).expect("test server")
}

fn wait_for(term: &Arc<Mutex<Term>>, what: &str) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) {
        if term.lock().unwrap().contents().contains(what) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn password_shell_session_with_vt100() {
    let dir = testserver::temp_dir("e2e-shell");
    let srv = start_server(Config::new(dir.clone()));
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let term = Arc::new(Mutex::new(Term::new(24, 80, 1000)));
    let session = ssh::start_shell(ssh::ShellSpec { chain: vec![pw_target(srv.port, Some(PASSWORD))], startup: "echo started-by-startup".into() }, known.clone(), term.clone(), notify());

    // First connection: the host-key prompt shows the real fingerprint.
    let mut connected = false;
    let t0 = Instant::now();
    while !connected && t0.elapsed() < Duration::from_secs(10) {
        match session.events.recv_timeout(Duration::from_secs(10)).expect("event") {
            Event::Prompt(Prompt::HostKey { fingerprint, changed, .. }, reply) => {
                assert!(changed.is_none());
                assert_eq!(fingerprint, hostforge::known_hosts::fingerprint(&srv.host_key));
                reply.send(Answer::Yes).ok();
            }
            Event::Prompt(p, _) => panic!("unexpected prompt {p:?}"),
            Event::Connected(_) => connected = true,
            Event::Closed(e) => panic!("closed: {e:?}"),
            _ => {}
        }
    }
    assert!(connected);
    assert!(wait_for(&term, "started-by-startup"), "startup command ran");
    session.send(b"echo hello from hostforge\r".to_vec());
    assert!(wait_for(&term, "hello from hostforge\n"), "echo output: {}", term.lock().unwrap().contents());

    session.send(b"colors\r".to_vec());
    assert!(wait_for(&term, "red green orange rgb"));
    {
        let t = term.lock().unwrap();
        let s = t.screen();
        let (rows, cols) = t.size();
        let mut found = false;
        for r in 0..rows {
            if t.row_text(r).starts_with("red green") {
                assert_eq!(s.cell(r, 0).unwrap().fgcolor(), vt100::Color::Idx(1));
                assert!(s.cell(r, 4).unwrap().bold());
                assert_eq!(s.cell(r, 10).unwrap().fgcolor(), vt100::Color::Idx(208));
                assert_eq!(s.cell(r, 17).unwrap().fgcolor(), vt100::Color::Rgb(10, 200, 30));
                found = true;
            }
        }
        assert!(found && cols == 80);
    }

    // Resize reaches the server.
    term.lock().unwrap().resize(30, 100);
    session.resize(100, 30);
    std::thread::sleep(Duration::from_millis(200));
    session.send(b"size\r".to_vec());
    assert!(wait_for(&term, "100x30"));

    // Full-screen programs switch to the alternate screen and back.
    session.send(b"fullscreen\r".to_vec());
    let t0 = Instant::now();
    while !term.lock().unwrap().screen().alternate_screen() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(term.lock().unwrap().screen().alternate_screen());
    assert!(wait_for(&term, "FULLSCREEN APP"));
    session.send(b"q".to_vec());
    let t0 = Instant::now();
    while term.lock().unwrap().screen().alternate_screen() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!term.lock().unwrap().screen().alternate_screen());
    assert!(wait_for(&term, "hello from hostforge"), "main screen restored");

    // The key is now trusted: a second connection asks nothing.
    let (res, prompts, _) = connect_with(vec![pw_target(srv.port, Some(PASSWORD))], known.clone(), "unused");
    assert!(res.is_ok());
    assert!(prompts.is_empty(), "no prompt for a trusted key");

    session.send(b"exit\r".to_vec());
    let t0 = Instant::now();
    loop {
        match session.events.recv_timeout(Duration::from_secs(5)) {
            Ok(Event::Closed(reason)) => {
                assert_eq!(reason, None, "a normal exit is not an error");
                break;
            }
            Ok(_) => {}
            Err(_) => panic!("no Closed event"),
        }
        assert!(t0.elapsed() < Duration::from_secs(10));
    }
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn wrong_password_prompts_and_remembers_only_after_success() {
    let dir = testserver::temp_dir("e2e-pw");
    let srv = start_server(Config::new(dir.clone()));
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (res, prompts, remembered) = connect_with(vec![pw_target(srv.port, Some("not the password"))], known.clone(), PASSWORD);
    assert!(res.is_ok(), "{:?}", res.err());
    assert!(prompts.iter().any(|p| matches!(p, Prompt::Password { retry: true, .. })));
    assert!(matches!(remembered.as_slice(), [ssh::Remember::Password { value, .. }] if value.as_str() == PASSWORD));

    let (res, _, remembered) = connect_with(vec![pw_target(srv.port, None)], known.clone(), "always wrong");
    assert!(res.unwrap_err().contains("wrong user name or password"));
    assert!(remembered.is_empty(), "a wrong password is never saved");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn keyboard_interactive_password() {
    let dir = testserver::temp_dir("e2e-kbd");
    let mut cfg = Config::new(dir.clone());
    cfg.keyboard_interactive_only = true;
    let srv = start_server(cfg);
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (res, _, _) = connect_with(vec![pw_target(srv.port, Some(PASSWORD))], known, PASSWORD);
    assert!(res.is_ok(), "{:?}", res.err());
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn key_auth_plain_and_with_passphrase() {
    let dir = testserver::temp_dir("e2e-key");
    let plain = keys::generate(KeyKind::Ed25519, "plain", "test", None).unwrap();
    let locked = keys::generate(KeyKind::Ed25519, "locked", "test", Some("secret phrase")).unwrap();
    let rsa = keys::generate(KeyKind::Rsa3072, "rsa", "test", None).unwrap();
    let other = keys::generate(KeyKind::Ed25519, "other", "test", None).unwrap();
    let mut cfg = Config::new(dir.clone());
    for k in [&plain, &locked, &rsa] {
        cfg.authorized.push(russh::keys::parse_public_key_base64(k.public.split_whitespace().nth(1).unwrap()).unwrap());
    }
    let srv = start_server(cfg);
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let t = |k: &hostforge::vault::KeyEntry| Target { host: host(srv.port, AuthMethod::Key), password: None, key: Some(k.clone()) };

    let (res, _, _) = connect_with(vec![t(&plain)], known.clone(), "");
    let conn = res.expect("ed25519 key auth");
    let (out, code) = ssh::runtime().block_on(conn.exec("echo key-auth-ok")).unwrap();
    assert_eq!(String::from_utf8_lossy(&out), "key-auth-ok\n");
    assert_eq!(code, Some(0));

    let (res, prompts, remembered) = connect_with(vec![t(&locked)], known.clone(), "secret phrase");
    assert!(res.is_ok());
    assert!(prompts.iter().any(|p| matches!(p, Prompt::Passphrase { .. })));
    assert!(matches!(remembered.as_slice(), [ssh::Remember::Passphrase { .. }]));

    let (res, _, _) = connect_with(vec![t(&rsa)], known.clone(), "");
    assert!(res.is_ok(), "rsa: {:?}", res.err());

    let (res, _, _) = connect_with(vec![t(&other)], known.clone(), "");
    assert!(res.unwrap_err().contains("refused the key"));
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn changed_host_key_is_never_accepted_automatically() {
    let dir = testserver::temp_dir("e2e-hostkey");
    let srv = start_server(Config::new(dir.clone()));
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    // Pretend we trusted a different key for this address and port before.
    let old = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
    known.lock().unwrap().add("127.0.0.1", srv.port, old.public_key(), false).unwrap();

    let (res, prompts, _) = connect_with(vec![pw_target(srv.port, Some(PASSWORD))], known.clone(), PASSWORD);
    let err = res.expect_err("must not connect");
    assert!(err.contains("CHANGED"), "{err}");
    match &prompts[..] {
        [Prompt::HostKey { changed: Some(stored), fingerprint, .. }] => {
            assert_eq!(stored[0].1, hostforge::known_hosts::fingerprint(old.public_key()));
            assert_eq!(fingerprint, &hostforge::known_hosts::fingerprint(&srv.host_key));
        }
        p => panic!("expected one changed-key prompt, got {p:?}"),
    }
    // The stored key was not replaced.
    assert!(matches!(known.lock().unwrap().check("127.0.0.1", srv.port, &srv.host_key), hostforge::known_hosts::Status::Changed { .. }));

    // If nobody answers (prompt dropped), the connection fails too.
    let (tx, rx) = std::sync::mpsc::channel();
    let asker = ssh::Asker::new(tx, notify());
    let th = std::thread::spawn(move || while rx.recv_timeout(Duration::from_secs(2)).is_ok() {});
    let r = ssh::runtime().block_on(ssh::connect(vec![pw_target(srv.port, Some(PASSWORD))], known.clone(), &asker));
    assert!(r.is_err());
    drop(asker);
    th.join().unwrap();
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn sftp_operations() {
    let dir = testserver::temp_dir("e2e-sftp");
    let root = dir.join("remote");
    let srv = start_server(Config::new(root.clone()));
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (res, _, _) = connect_with(vec![pw_target(srv.port, Some(PASSWORD))], known, PASSWORD);
    let conn = res.unwrap();
    let local = dir.join("local");
    std::fs::create_dir_all(local.join("folder/sub")).unwrap();
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(local.join("big.bin"), &big).unwrap();
    std::fs::write(local.join("folder/sub/a.txt"), "nested").unwrap();

    ssh::runtime().block_on(async {
        use hostforge::sftp;
        let s = conn.sftp().await.unwrap();
        assert_eq!(sftp::home(&s).await, "/");
        s.create_dir("/docs").await.unwrap();
        let pr = sftp::Progress::default();
        sftp::upload(&s, &local.join("big.bin"), "/docs", &pr).await.unwrap();
        assert_eq!(pr.done.load(std::sync::atomic::Ordering::Relaxed), big.len() as u64);
        assert_eq!(pr.fraction(), 1.0);
        sftp::upload(&s, &local.join("folder"), "/", &sftp::Progress::default()).await.unwrap();
        assert_eq!(std::fs::read_to_string(root.join("folder/sub/a.txt")).unwrap(), "nested");

        let list = sftp::list(&s, "/").await.unwrap();
        assert_eq!(list.iter().map(|e| (e.name.as_str(), e.is_dir)).collect::<Vec<_>>(), [("docs", true), ("folder", true)]);
        let docs = sftp::list(&s, "/docs").await.unwrap();
        assert_eq!(docs[0].size, big.len() as u64);

        s.rename("/docs/big.bin", "/docs/renamed.bin").await.unwrap();
        let dl = dir.join("downloads");
        std::fs::create_dir_all(&dl).unwrap();
        let got = sftp::download(&s, "/docs/renamed.bin", &dl, &sftp::Progress::default()).await.unwrap();
        assert_eq!(std::fs::read(got).unwrap(), big);
        sftp::download(&s, "/folder", &dl, &sftp::Progress::default()).await.unwrap();
        assert_eq!(std::fs::read_to_string(dl.join("folder/sub/a.txt")).unwrap(), "nested");

        // Cancel leaves no partial file behind.
        let pr = sftp::Progress::default();
        pr.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let dl2 = dir.join("dl2");
        std::fs::create_dir_all(&dl2).unwrap();
        assert!(sftp::download(&s, "/docs/renamed.bin", &dl2, &pr).await.is_err());
        assert_eq!(std::fs::read_dir(&dl2).unwrap().count(), 0);

        sftp::remove(&s, "/folder", 0).await.unwrap();
        s.remove_file("/docs/renamed.bin").await.unwrap();
        assert_eq!(sftp::list(&s, "/docs").await.unwrap().len(), 0);
        assert!(!root.join("folder").exists());
    });
    drop(srv);
    testserver::remove_dir(&dir);
}

/// A TCP echo server on 127.0.0.1 for the forwarding tests.
async fn echo_server() -> u16 {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()
}

async fn ping(port: u16) -> String {
    let mut s = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(("127.0.0.1", port))).await.unwrap().unwrap();
    s.write_all(b"ping through ssh").await.unwrap();
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await.unwrap().unwrap();
    String::from_utf8_lossy(&buf[..n]).to_string()
}

fn wait_running(h: &ssh::ForwardHandle) {
    let t0 = Instant::now();
    loop {
        match h.state() {
            FwdState::Running(_) => return,
            FwdState::Failed(e) => panic!("forward failed: {e}"),
            _ => {}
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "forward did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn local_and_remote_port_forwarding() {
    let dir = testserver::temp_dir("e2e-fwd");
    let srv = start_server(Config::new(dir.clone()));
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (res, _, _) = connect_with(vec![pw_target(srv.port, Some(PASSWORD))], known.clone(), PASSWORD);
    let conn = res.unwrap();
    let echo = ssh::runtime().block_on(echo_server());

    let lport = free_port();
    let local = Forward { kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: lport, dest_host: "127.0.0.1".into(), dest_port: echo, ..Default::default() };
    let lh = ssh::forward_on(conn.clone(), local, notify());
    wait_running(&lh);
    assert_eq!(ssh::runtime().block_on(ping(lport)), "ping through ssh");
    assert_eq!(lh.total.load(std::sync::atomic::Ordering::Relaxed), 1);
    lh.stop();

    let rport = free_port();
    let remote = Forward { kind: ForwardKind::Remote, bind_addr: "127.0.0.1".into(), bind_port: rport, dest_host: "127.0.0.1".into(), dest_port: echo, ..Default::default() };
    let rh = ssh::forward_on(conn.clone(), remote, notify());
    wait_running(&rh);
    assert_eq!(ssh::runtime().block_on(ping(rport)), "ping through ssh");

    // A standalone forward makes its own connection (Port forwarding page).
    let sport = free_port();
    let rule = Forward { kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: sport, dest_host: "127.0.0.1".into(), dest_port: echo, ..Default::default() };
    let sh = ssh::forward_standalone(vec![pw_target(srv.port, Some(PASSWORD))], rule, known.clone(), notify());
    wait_running(&sh);
    assert_eq!(ssh::runtime().block_on(ping(sport)), "ping through ssh");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn jump_host_chain() {
    let dir = testserver::temp_dir("e2e-jump");
    let jump = start_server(Config::new(dir.join("j")));
    let target = start_server(Config::new(dir.join("t")));
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (res, prompts, _) = connect_with(vec![pw_target(jump.port, Some(PASSWORD)), pw_target(target.port, Some(PASSWORD))], known.clone(), PASSWORD);
    let conn = res.expect("through the jump host");
    // Both host keys were checked.
    assert_eq!(prompts.iter().filter(|p| matches!(p, Prompt::HostKey { .. })).count(), 2);
    let (out, _) = ssh::runtime().block_on(conn.exec("echo via-jump")).unwrap();
    assert_eq!(String::from_utf8_lossy(&out), "via-jump\n");
    drop((jump, target));
    testserver::remove_dir(&dir);
}

#[test]
fn unreachable_port_gives_a_clear_error() {
    let port = free_port();
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (res, _, _) = connect_with(vec![pw_target(port, Some("x"))], known, "x");
    assert!(res.unwrap_err().contains("refused the connection"));
}

#[test]
fn trust_is_kept_across_reconnects_and_restarts_and_jump_hops_are_checked() {
    let dir = testserver::temp_dir("e2e-trust");
    let jump = start_server(Config::new(dir.join("j")));
    let target = start_server(Config::new(dir.join("t")));
    let kh_path = dir.join("known_hosts");
    let known = Arc::new(Mutex::new(KnownHosts::load(&kh_path)));
    let (res, prompts, _) = connect_with(vec![pw_target(target.port, Some(PASSWORD))], known.clone(), PASSWORD);
    res.expect("first connection");
    assert_eq!(prompts.len(), 1, "the first connection asks");
    // Reconnect / duplicate tab: same list, no question.
    let (res, prompts, _) = connect_with(vec![pw_target(target.port, Some(PASSWORD))], known.clone(), PASSWORD);
    res.expect("reconnect");
    assert!(prompts.is_empty(), "{prompts:?}");
    // After a restart the list is read back from the file.
    let reloaded = Arc::new(Mutex::new(KnownHosts::load(&kh_path)));
    let (res, prompts, _) = connect_with(vec![pw_target(target.port, Some(PASSWORD))], reloaded, PASSWORD);
    res.expect("after restart");
    assert!(prompts.is_empty(), "{prompts:?}");

    // Through a jump host, the target's key is still checked against the list:
    // a different stored key for the target stops the chain after the jump hop.
    let fresh = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let other = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
    fresh.lock().unwrap().add("127.0.0.1", target.port, other.public_key(), false).unwrap();
    let (res, prompts, _) = connect_with(vec![pw_target(jump.port, Some(PASSWORD)), pw_target(target.port, Some(PASSWORD))], fresh.clone(), PASSWORD);
    assert!(res.expect_err("changed key behind the jump host").contains("CHANGED"));
    match &prompts[..] {
        [Prompt::HostKey { port: p1, changed: None, .. }, Prompt::HostKey { port: p2, changed: Some(_), fingerprint, .. }] => {
            assert_eq!((*p1, *p2), (jump.port, target.port));
            assert_eq!(fingerprint, &hostforge::known_hosts::fingerprint(&target.host_key), "the fingerprint shown is the key offered");
        }
        p => panic!("unexpected prompts {p:?}"),
    }
    assert!(matches!(fresh.lock().unwrap().check("127.0.0.1", target.port, &target.host_key), hostforge::known_hosts::Status::Changed { .. }));
    drop((jump, target));
    testserver::remove_dir(&dir);
}

#[test]
fn standalone_forward_with_changed_key_never_listens() {
    let dir = testserver::temp_dir("e2e-fwd-key");
    let srv = start_server(Config::new(dir.clone()));
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let other = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
    known.lock().unwrap().add("127.0.0.1", srv.port, other.public_key(), false).unwrap();
    let port = free_port();
    let rule = Forward { kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: port, dest_host: "127.0.0.1".into(), dest_port: 9, ..Default::default() };
    let h = ssh::forward_standalone(vec![pw_target(srv.port, Some(PASSWORD))], rule, known, notify());
    let t0 = Instant::now();
    let mut asked = 0;
    loop {
        while let Ok(ev) = h.events.as_ref().unwrap().try_recv() {
            if let Event::Prompt(p, reply) = ev {
                assert!(matches!(p, Prompt::HostKey { changed: Some(_), .. }), "{p:?}");
                asked += 1;
                let _ = reply.send(answer(&p, PASSWORD));
            }
        }
        if let FwdState::Failed(e) = h.state() {
            assert!(e.contains("CHANGED"), "{e}");
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "no failure: {:?}", h.state());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(asked, 1);
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err(), "nothing listens");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn addresses_that_could_confuse_known_hosts_are_refused() {
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    for bad in ["evil.test,127.0.0.1", "[127.0.0.1]:22", "127.0.0.1 x"] {
        let mut t = pw_target(22, Some("x"));
        t.host.address = bad.into();
        let (res, prompts, _) = connect_with(vec![t], known.clone(), "x");
        assert!(res.unwrap_err().contains("not a valid host name"), "{bad}");
        assert!(prompts.is_empty());
    }
}

#[test]
fn sftp_download_never_writes_outside_the_chosen_folder() {
    let dir = testserver::temp_dir("e2e-sftp-hostile");
    let root = dir.join("remote");
    std::fs::create_dir_all(root.join("pack")).unwrap();
    std::fs::write(root.join("pack/ok.txt"), "fine").unwrap();
    let mut cfg = Config::new(root.clone());
    cfg.hostile_names = true;
    let srv = start_server(cfg);
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let (res, _, _) = connect_with(vec![pw_target(srv.port, Some(PASSWORD))], known, PASSWORD);
    let conn = res.unwrap();
    let dl = dir.join("box").join("dl");
    std::fs::create_dir_all(&dl).unwrap();
    ssh::runtime().block_on(async {
        use hostforge::sftp;
        let s = conn.sftp().await.unwrap();
        let names: Vec<String> = sftp::list(&s, "/pack").await.unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.iter().any(|n| n == "..\\escaped.txt"), "the server really sends hostile names: {names:?}");
        let pr = sftp::Progress::default();
        let got = sftp::download(&s, "/pack", &dl, &pr).await.expect("the folder downloads, hostile names skipped");
        assert_eq!(got, dl.join("pack"));
        assert_eq!(std::fs::read_to_string(dl.join("pack/ok.txt")).unwrap(), "fine");
        let inside: Vec<String> = std::fs::read_dir(dl.join("pack")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(inside, ["ok.txt"]);
        // "..", which the listing drops, is not counted; the other five are.
        assert_eq!(pr.skipped.load(std::sync::atomic::Ordering::Relaxed), (testserver::HOSTILE_NAMES.len() - 1) as u64);
        // A hostile name asked for directly is refused, not written.
        assert!(sftp::download(&s, "/pack/..\\escaped.txt", &dl, &sftp::Progress::default()).await.is_err());
    });
    for p in [dir.join("box").join("escaped.txt"), dir.join("escaped.txt"), dl.join("escaped.txt"), dl.join("a")] {
        assert!(!p.exists(), "{} was written", p.display());
    }
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn closing_a_tab_that_is_still_connecting_drops_the_connection() {
    // A "server" that accepts and then says nothing (a stalled network).
    let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = l.local_addr().unwrap().port();
    let known = Arc::new(Mutex::new(KnownHosts::in_memory()));
    let term = Arc::new(Mutex::new(Term::new(24, 80, 100)));
    let session = ssh::start_shell(ssh::ShellSpec { chain: vec![pw_target(port, Some(PASSWORD))], startup: String::new() }, known, term, notify());
    let (mut sock, _) = l.accept().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let t0 = Instant::now();
    drop(session); // the tab is closed
    sock.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut buf = [0u8; 256];
    use std::io::Read;
    loop {
        match sock.read(&mut buf) {
            Ok(0) | Err(_) => break, // closed by the client
            Ok(_) => continue,       // its SSH banner
        }
    }
    assert!(t0.elapsed() < Duration::from_secs(5), "the connection lingered for {:?}", t0.elapsed());
}
