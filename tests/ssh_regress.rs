//! Regression tests for problems found in review. Same rules as `ssh_e2e.rs`:
//! only the throwaway server on 127.0.0.1 is used.

use hostforge::keys::{self, KeyKind};
use hostforge::known_hosts::KnownHosts;
use hostforge::model::{AuthMethod, Forward, ForwardKind, Host};
use hostforge::ssh::{self, Answer, Event, FwdState, Prompt, Target};
use hostforge::term::Term;
use hostforge::testserver::{self, Config, CODE, PASSWORD, USER};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

fn notify() -> ssh::Notify {
    Arc::new(|| {})
}

fn start_server(cfg: Config) -> testserver::TestServer {
    ssh::runtime().block_on(testserver::start(cfg)).expect("test server")
}

/// A list that already trusts the server, so no test here depends on a prompt.
fn trusting(srv: &testserver::TestServer) -> Arc<Mutex<KnownHosts>> {
    let mut k = KnownHosts::in_memory();
    k.add("127.0.0.1", srv.port, &srv.host_key, false).unwrap();
    Arc::new(Mutex::new(k))
}

fn target(port: u16) -> Target {
    let host = Host { name: "t".into(), address: "127.0.0.1".into(), port, username: USER.into(), auth: AuthMethod::Password, keepalive: 0, ..Default::default() };
    Target { host, password: Some(Zeroizing::new(PASSWORD.into())), key: None }
}

fn connect(t: Target, known: Arc<Mutex<KnownHosts>>) -> Arc<ssh::Connection> {
    let (tx, _rx) = std::sync::mpsc::channel();
    ssh::runtime().block_on(ssh::connect(vec![t], known, &ssh::Asker::new(tx, notify()))).expect("connect")
}

fn open_shell(srv: &testserver::TestServer) -> (ssh::Session, Arc<Mutex<Term>>) {
    let term = Arc::new(Mutex::new(Term::new(24, 80, 1000)));
    let s = ssh::start_shell(ssh::ShellSpec { chain: vec![target(srv.port)], startup: String::new() }, trusting(srv), term.clone(), notify());
    assert!(wait(10, || term.lock().unwrap().contents().contains("Welcome")), "shell opened");
    (s, term)
}

fn wait(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn closed_reason(s: &ssh::Session) -> Option<Option<String>> {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) {
        if let Ok(Event::Closed(r)) = s.events.recv_timeout(Duration::from_millis(100)) {
            return Some(r);
        }
    }
    None
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()
}

async fn echo_server() -> u16 {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

async fn echoes(s: &mut tokio::net::TcpStream) -> bool {
    let mut buf = [0u8; 4];
    s.write_all(b"ping").await.is_ok() && matches!(tokio::time::timeout(Duration::from_secs(3), s.read_exact(&mut buf)).await, Ok(Ok(_))) && &buf == b"ping"
}

#[test]
fn a_big_paste_does_not_freeze_the_session() {
    let dir = testserver::temp_dir("reg-paste");
    let mut cfg = Config::new(dir.clone());
    cfg.window_size = Some(8 * 1024);
    let srv = start_server(cfg);
    let (s, term) = open_shell(&srv);
    // The server echoes every character, so output arrives while input is still being sent.
    let line = "x".repeat(79);
    for _ in 0..1500 {
        s.send(format!("{line}\x03").into_bytes());
    }
    s.send(b"echo paste-finished\r".to_vec());
    assert!(wait(60, || term.lock().unwrap().contents().contains("\npaste-finished")), "the terminal stopped responding");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn a_dropped_connection_says_so() {
    let dir = testserver::temp_dir("reg-lost");
    let srv = start_server(Config::new(dir.clone()));
    let proxy = ssh::runtime().block_on(testserver::cuttable_proxy(srv.port)).unwrap();
    let mut known = KnownHosts::in_memory();
    known.add("127.0.0.1", proxy.port, &srv.host_key, false).unwrap();
    let term = Arc::new(Mutex::new(Term::new(24, 80, 100)));
    let s = ssh::start_shell(ssh::ShellSpec { chain: vec![target(proxy.port)], startup: String::new() }, Arc::new(Mutex::new(known)), term.clone(), notify());
    assert!(wait(10, || term.lock().unwrap().contents().contains("Welcome")));
    proxy.cut();
    let r = closed_reason(&s).expect("a Closed event");
    assert!(r.as_deref().is_some_and(|r| r.contains("lost")), "{r:?}");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn a_refused_shell_is_reported() {
    let dir = testserver::temp_dir("reg-noshell");
    let mut cfg = Config::new(dir.clone());
    cfg.refuse_shell = true;
    let srv = start_server(cfg);
    let term = Arc::new(Mutex::new(Term::new(24, 80, 100)));
    let s = ssh::start_shell(ssh::ShellSpec { chain: vec![target(srv.port)], startup: String::new() }, trusting(&srv), term, notify());
    let r = closed_reason(&s).expect("a Closed event");
    assert!(r.as_deref().is_some_and(|r| r.contains("shell")), "{r:?}");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn stopping_a_remote_forward_stops_it_on_the_server() {
    let dir = testserver::temp_dir("reg-rfwd");
    let srv = start_server(Config::new(dir.clone()));
    let conn = connect(target(srv.port), trusting(&srv));
    let echo = ssh::runtime().block_on(echo_server());
    let port = free_port();
    let rule = Forward { kind: ForwardKind::Remote, bind_addr: "127.0.0.1".into(), bind_port: port, dest_host: "127.0.0.1".into(), dest_port: echo, ..Default::default() };
    let h = ssh::forward_on(conn.clone(), rule, notify());
    assert!(wait(10, || matches!(h.state(), FwdState::Running(_))));
    assert!(ssh::runtime().block_on(async { echoes(&mut tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await }));
    h.stop();
    assert!(wait(10, || std::net::TcpStream::connect(("127.0.0.1", port)).is_err()), "the server still listens after Stop");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn stopping_a_local_forward_ends_its_open_connections() {
    let dir = testserver::temp_dir("reg-lfwd");
    let srv = start_server(Config::new(dir.clone()));
    let conn = connect(target(srv.port), trusting(&srv));
    let echo = ssh::runtime().block_on(echo_server());
    let port = free_port();
    let rule = Forward { kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: port, dest_host: "127.0.0.1".into(), dest_port: echo, ..Default::default() };
    let h = ssh::forward_on(conn.clone(), rule, notify());
    assert!(wait(10, || matches!(h.state(), FwdState::Running(_))));
    ssh::runtime().block_on(async {
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert!(echoes(&mut c).await);
        h.stop();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!echoes(&mut c).await, "traffic still flows through a stopped tunnel");
    });
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn a_local_forward_notices_that_the_connection_died() {
    let dir = testserver::temp_dir("reg-lfwd-dead");
    let srv = start_server(Config::new(dir.clone()));
    let conn = connect(target(srv.port), trusting(&srv));
    let rule = Forward { kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: free_port(), dest_host: "127.0.0.1".into(), dest_port: 9, ..Default::default() };
    let h = ssh::forward_on(conn.clone(), rule, notify());
    assert!(wait(10, || matches!(h.state(), FwdState::Running(_))));
    ssh::runtime().block_on(conn.disconnect());
    assert!(wait(10, || matches!(h.state(), FwdState::Failed(_))), "still shown as {:?}", h.state());
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn key_then_one_time_code() {
    let dir = testserver::temp_dir("reg-2fa");
    let key = keys::generate(KeyKind::Ed25519, "k", "test", None).unwrap();
    let mut cfg = Config::new(dir.clone());
    cfg.authorized.push(russh::keys::parse_public_key_base64(key.public.split_whitespace().nth(1).unwrap()).unwrap());
    cfg.code_after_key = true;
    let srv = start_server(cfg);
    let mut t = target(srv.port);
    t.host.auth = AuthMethod::Key;
    t.password = None;
    t.key = Some(key);
    for (code, good) in [(CODE, true), ("000000", false)] {
        let (tx, rx) = std::sync::mpsc::channel();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let a2 = asked.clone();
        let th = std::thread::spawn(move || {
            while let Ok(ev) = rx.recv_timeout(Duration::from_secs(3)) {
                if let Event::Prompt(p, reply) = ev {
                    if let Prompt::Interactive { prompts, .. } = &p {
                        let _ = reply.send(Answer::Many(prompts.iter().map(|_| Zeroizing::new(code.to_string())).collect()));
                    }
                    a2.lock().unwrap().push(p);
                }
            }
        });
        let asker = ssh::Asker::new(tx, notify());
        let r = ssh::runtime().block_on(ssh::connect(vec![t.clone()], trusting(&srv), &asker));
        assert_eq!(r.is_ok(), good, "{:?}", r.err());
        drop(asker);
        th.join().unwrap();
        assert!(matches!(asked.lock().unwrap().first(), Some(Prompt::Interactive { prompts, .. }) if prompts[0].0.contains("code")));
    }
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn dynamic_forward_is_a_working_socks5_proxy() {
    let dir = testserver::temp_dir("reg-socks");
    let srv = start_server(Config::new(dir.clone()));
    let conn = connect(target(srv.port), trusting(&srv));
    let echo = ssh::runtime().block_on(echo_server());
    let port = free_port();
    let rule = Forward { kind: ForwardKind::Dynamic, bind_addr: "127.0.0.1".into(), bind_port: port, ..Default::default() };
    let h = ssh::forward_on(conn.clone(), rule, notify());
    assert!(wait(10, || matches!(h.state(), FwdState::Running(_))));
    ssh::runtime().block_on(async {
        // By name and by address; the last destination has nothing listening.
        for (host, to, ok) in [(&b"\x03\x09localhost"[..], echo, true), (b"\x01\x7f\x00\x00\x01", echo, true), (b"\x01\x7f\x00\x00\x01", free_port(), false)] {
            let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            c.write_all(&[5, 1, 0]).await.unwrap();
            let mut r = [0u8; 2];
            c.read_exact(&mut r).await.unwrap();
            assert_eq!(r, [5, 0]);
            let mut req = vec![5, 1, 0];
            req.extend(host);
            req.extend(to.to_be_bytes());
            c.write_all(&req).await.unwrap();
            let mut r = [0u8; 10];
            c.read_exact(&mut r).await.unwrap();
            assert_eq!(r[1] == 0, ok, "{r:?}");
            assert_eq!(echoes(&mut c).await, ok);
        }
    });
    assert_eq!(h.total.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert!(wait(5, || h.active.load(std::sync::atomic::Ordering::Relaxed) == 0), "closed connections are not counted as open");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn an_unreadable_trust_list_refuses_to_connect() {
    let dir = testserver::temp_dir("reg-kh");
    let srv = start_server(Config::new(dir.clone()));
    let known = trusting(&srv);
    known.lock().unwrap().load_error = Some("the list could not be opened".into());
    let (tx, rx) = std::sync::mpsc::channel();
    let r = ssh::runtime().block_on(ssh::connect(vec![target(srv.port)], known, &ssh::Asker::new(tx, notify())));
    assert!(r.unwrap_err().contains("could not be opened"));
    assert!(!rx.try_iter().any(|e| matches!(e, Event::Prompt(..))), "it must not look like a first connection");
    drop(srv);
    testserver::remove_dir(&dir);
}

#[test]
fn closing_a_connected_tab_ends_the_connection() {
    let dir = testserver::temp_dir("reg-close");
    let srv = start_server(Config::new(dir.clone()));
    let proxy = ssh::runtime().block_on(testserver::cuttable_proxy(srv.port)).unwrap();
    let mut known = KnownHosts::in_memory();
    known.add("127.0.0.1", proxy.port, &srv.host_key, false).unwrap();
    let term = Arc::new(Mutex::new(Term::new(24, 80, 100)));
    let s = ssh::start_shell(ssh::ShellSpec { chain: vec![target(proxy.port)], startup: String::new() }, Arc::new(Mutex::new(known)), term.clone(), notify());
    assert!(wait(10, || term.lock().unwrap().contents().contains("Welcome")));
    assert_eq!(proxy.open(), 1);
    drop(s);
    assert!(wait(10, || proxy.open() == 0), "the connection stays open");
    drop(srv);
    testserver::remove_dir(&dir);
}
