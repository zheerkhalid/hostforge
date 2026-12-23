//! In a file (and so a process) of its own, because it shortens the handshake timeout.

use hostforge::known_hosts::KnownHosts;
use hostforge::model::Host;
use hostforge::ssh::{self, Answer, Event, Prompt, Target};
use hostforge::testserver::{self, Config, PASSWORD, USER};
use std::sync::{atomic::Ordering, Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

#[test]
fn comparing_a_fingerprint_may_take_longer_than_the_handshake_timeout() {
    ssh::HANDSHAKE_TIMEOUT_MS.store(1500, Ordering::Relaxed);
    let dir = testserver::temp_dir("prompt-time");
    let srv = ssh::runtime().block_on(testserver::start(Config::new(dir.clone()))).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let th = std::thread::spawn(move || {
        let mut asked_name = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(8)) {
            match ev {
                Event::Prompt(Prompt::HostKey { .. }, reply) => {
                    std::thread::sleep(Duration::from_millis(3000));
                    let _ = reply.send(Answer::Yes);
                }
                Event::Prompt(Prompt::Username { .. }, reply) => {
                    asked_name = true;
                    let _ = reply.send(Answer::Secret { value: Zeroizing::new(USER.into()), remember: false });
                }
                _ => {}
            }
        }
        asked_name
    });
    // No user name saved, as with a quick connection to a bare address: it is asked.
    let host = Host { address: "127.0.0.1".into(), port: srv.port, keepalive: 0, ..Default::default() };
    let t = Target { host, password: Some(Zeroizing::new(PASSWORD.into())), key: None };
    let asker = ssh::Asker::new(tx, Arc::new(|| {}));
    let r = ssh::runtime().block_on(ssh::connect(vec![t], Arc::new(Mutex::new(KnownHosts::in_memory())), &asker));
    assert!(r.is_ok(), "{:?}", r.err());
    drop(r);
    drop(asker);
    assert!(th.join().unwrap(), "the user name was asked for");

    // A server that says nothing still runs into the timeout.
    let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let host = Host { address: "127.0.0.1".into(), port: l.local_addr().unwrap().port(), username: USER.into(), keepalive: 0, ..Default::default() };
    let (tx, _rx) = std::sync::mpsc::channel();
    let r = ssh::runtime().block_on(ssh::connect(vec![Target { host, password: None, key: None }], Arc::new(Mutex::new(KnownHosts::in_memory())), &ssh::Asker::new(tx, Arc::new(|| {}))));
    assert!(r.unwrap_err().contains("took too long"));
    drop(srv);
    testserver::remove_dir(&dir);
}
