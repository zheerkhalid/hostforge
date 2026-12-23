//! The transfer queue, comparing folders and editing, end to end against
//! throwaway SFTP and FTP servers on 127.0.0.1.

mod files_common;
use files_common::*;
use hostforge::files::ops::Progress;
use hostforge::files::path::Masks;
use hostforge::files::sync::{self, Direction};
use hostforge::files::testftp::Options;
use hostforge::files::transfer::{Engine, Event as QEvent, NewJob, RowState, Rule, TaskOut, Work};
use hostforge::files::{edit, time};
use hostforge::model::Protocol;
use hostforge::testserver::{self, Config};
use std::path::Path;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::Duration;

const PART: &str = ".hfpart";

fn no_parts(root: &Path) {
    let left: Vec<_> = tree(root).into_iter().filter(|x| x.0.ends_with(PART) || x.0.ends_with(".hfold")).collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

#[test]
fn whole_folders_up_and_down() {
    let t = Tmp::new("q-tree");
    let src = t.dir("src");
    sample(&src);
    let want = tree(&src);
    let ssh = sshd(Config::new(t.dir("ssh")));
    let plain = ftp(Options::new(t.dir("ftp")));
    let mut o = Options::new(t.dir("tls"));
    (o.tls, o.require_reuse, o.strict_rename) = (Some(tls(false).0), true, true);
    let sec = ftp(o);
    for (n, s) in [("ssh", Setup::ssh(ssh.port)), ("ftp", Setup::ftp(plain.port, Protocol::Ftp)), ("tls", Setup::ftp(sec.port, Protocol::FtpsExplicit))] {
        let site = s.go();
        let e = queue(&site, 3);
        e.add("s", vec![up(&src, "/up")]);
        let f = finish(&e, 60);
        assert_eq!((f.ok, f.failed, f.skipped), (6, 0, 0), "{n}: {:?}", e.failed_rows(0, 9));
        assert_eq!(tree(&t.0.join(n).join("up")), want, "{n}");
        let back = t.dir(&format!("back-{n}"));
        e.add("s", vec![down("/up", &back.join("copy"), true)]);
        assert_eq!(finish(&e, 60).ok, 6);
        assert_eq!(tree(&back.join("copy")), want, "{n}");
        assert!(!site.conn.log.text().contains(testserver::PASSWORD));
    }
}

#[test]
fn conflicts() {
    let t = Tmp::new("q-conflict");
    let (src, root) = (t.dir("src"), t.dir("srv"));
    let srv = ftp(Options::new(root.clone()));
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 2);
    let put = |p: &Path, s: &str, ts| {
        std::fs::write(p, s).unwrap();
        age(p, ts);
    };
    let read = |p: &Path| std::fs::read_to_string(p).unwrap();
    let (l, r) = (src.join("f.txt"), root.join("f.txt"));
    let go = |rule_: Rule, here: (&str, i64), there: (&str, i64), upload: bool| {
        put(&l, here.0, here.1);
        put(&r, there.0, there.1);
        e.add("s", vec![rule(if upload { up(&l, "/f.txt") } else { down("/f.txt", &l, false) }, rule_)]);
        let f = finish(&e, 20);
        assert_eq!(f.failed, 0);
        (read(&l), read(&r), f.skipped)
    };
    let (old, new) = (1_600_000_000, 1_700_000_000);
    let s = |a: &str, b: &str, n: u64| (a.to_string(), b.to_string(), n);
    for upload in [true, false] {
        // From the source's point of view, whichever side that is.
        let t = |rule: Rule, from: (&str, i64), to: (&str, i64)| {
            let (a, b, k) = if upload { go(rule, from, to, true) } else { go(rule, to, from, false) };
            if upload { (a, b, k) } else { (b, a, k) }
        };
        assert_eq!(t(Rule::Overwrite, ("aa", old), ("bbb", new)), s("aa", "aa", 0));
        assert_eq!(t(Rule::Skip, ("aa", new), ("bbb", old)), s("aa", "bbb", 1));
        assert_eq!(t(Rule::IfNewer, ("aa", new), ("bbb", old)), s("aa", "aa", 0));
        assert_eq!(t(Rule::IfNewer, ("aa", old), ("bbb", new)), s("aa", "bbb", 1));
        assert_eq!(t(Rule::IfSizeDiffers, ("aaa", new), ("bbb", old)), s("aaa", "bbb", 1));
        assert_eq!(t(Rule::IfSizeDiffers, ("aa", old), ("bbb", new)), s("aa", "aa", 0));
        assert_eq!(t(Rule::Resume, ("123456", new), ("123", old)), s("123456", "123456", 0));
        assert_eq!(t(Rule::Resume, ("12", new), ("123", old)), s("12", "123", 1));
        assert_eq!(t(Rule::Rename, ("aa", new), ("bbb", old)), s("aa", "bbb", 0));
    }
    assert_eq!(read(&root.join("f (2).txt")), "aa");
    assert_eq!(read(&src.join("f (2).txt")), "aa");

    // Asking, and "do this for all".
    for i in 0..6 {
        put(&src.join(format!("m{i}")), "new", new);
        put(&root.join(format!("m{i}")), "o", old);
    }
    let jobs = |n: std::ops::Range<i32>| n.map(|i| up(&src.join(format!("m{i}")), &format!("/m{i}"))).collect::<Vec<_>>();
    e.add("s", jobs(0..6));
    wait("a question", 10, || e.first_ask().is_some());
    let a = e.first_ask().unwrap();
    assert_eq!((a.source.size, a.target.size, a.source.mtime, a.target.mtime), (3, 1, Some(new), Some(old)));
    e.answer(a.job.id, Some(Rule::Skip), false);
    wait("the next question", 10, || e.first_ask().is_some_and(|b| b.job.id != a.job.id));
    e.answer(e.first_ask().unwrap().job.id, Some(Rule::Overwrite), true);
    let f = finish(&e, 20);
    assert_eq!((f.ok, f.skipped), (5, 1));
    // Cancelling all.
    e.add("s", jobs(0..6));
    wait("a question", 10, || e.first_ask().is_some());
    e.answer(e.first_ask().unwrap().job.id, None, true);
    wait("empty", 10, || e.idle());
    // A folder in the way is never replaced.
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::write(src.join("dir"), "x").unwrap();
    e.add("s", vec![rule(up(&src.join("dir"), "/dir"), Rule::Overwrite)]);
    e.events();
    assert_eq!(finish(&e, 20).failed, 1);
    no_parts(&root);
    no_parts(&src);
}

#[test]
fn broken_connections_continue_where_they_stopped() {
    let t = Tmp::new("q-cut");
    let (src, root, back) = (t.dir("src"), t.dir("srv"), t.dir("back"));
    std::fs::write(src.join("big"), data(6_000_000, 3)).unwrap();
    for (appe, mlsd) in [(true, true), (false, false)] {
        let mut o = Options::new(root.clone());
        (o.appe, o.mlsd) = (appe, mlsd);
        let srv = ftp(o);
        let site = Setup::ftp(srv.port, Protocol::Ftp).go();
        let e = queue(&site, 1);
        srv.shared.cut_after.store(2_500_000, SeqCst);
        e.add("s", vec![rule(up(&src.join("big"), "/big"), Rule::Overwrite)]);
        let f = finish(&e, 60);
        assert_eq!((f.ok, f.failed), (1, 0), "{:?}", e.failed_rows(0, 3));
        assert_eq!(hash(&root.join("big")), hash(&src.join("big")));
        assert!(f.bytes < 9_000_000, "sent everything again: {}", f.bytes);
        srv.shared.cut_after.store(2_500_000, SeqCst);
        e.add("s", vec![rule(down("/big", &back.join("big"), false), Rule::Overwrite)]);
        let f = finish(&e, 60);
        assert_eq!(hash(&back.join("big")), hash(&src.join("big")));
        assert!(f.ok == 1 && f.bytes < 9_000_000, "{f:?}");
        assert!(srv.shared.commands.lock().unwrap().iter().any(|c| c.starts_with("REST ") && c != "REST 0"));
        no_parts(&back);
        no_parts(&root);
    }

    let ssh = sshd(Config::new(root.clone()));
    let proxy = block(testserver::cuttable_proxy(ssh.port)).unwrap();
    let site = Setup::ssh(proxy.port).go();
    let e = queue(&site, 1);
    e.limits(3_000_000, 3_000_000);
    for (job, to) in [(up(&src.join("big"), "/viassh"), root.join("viassh")), (down("/big", &back.join("viassh"), false), back.join("viassh"))] {
        e.add("s", vec![job]);
        wait("some data", 20, || e.queue_rows(0, 1).first().is_some_and(|r| r.done > 1_000_000));
        proxy.cut();
        wait("the break", 10, || proxy.open() == 0);
        proxy.mend();
        let f = finish(&e, 60);
        assert_eq!((f.ok, f.failed), (1, 0), "{:?}", e.failed_rows(0, 3));
        assert_eq!(hash(&to), hash(&src.join("big")));
        assert!(f.bytes < 9_000_000, "{f:?}");
    }
}

#[test]
fn an_unfinished_file_never_has_the_final_name() {
    let t = Tmp::new("q-part");
    let (src, root, back) = (t.dir("src"), t.dir("srv"), t.dir("back"));
    std::fs::write(src.join("big"), data(3_000_000, 3)).unwrap();
    std::fs::write(root.join("big"), "the old one").unwrap();
    let srv = ftp(Options { slow: 2_000_000, ..Options::new(root.clone()) });
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 1);
    e.add("s", vec![rule(up(&src.join("big"), "/big"), Rule::Overwrite)]);
    wait("some data", 20, || e.queue_rows(0, 1).first().is_some_and(|r| r.done > 500_000));
    assert_eq!(std::fs::read_to_string(root.join("big")).unwrap(), "the old one");
    // Pause keeps the part, going on uses it.
    let id = e.queue_rows(0, 1)[0].job.id;
    e.pause(&[id], true);
    wait("paused", 10, || e.queue_rows(0, 1).first().is_some_and(|r| r.state == RowState::Paused));
    wait("the part", 5, || root.join(format!("big{PART}")).exists());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(e.active(), 0);
    e.pause(&[id], false);
    let f = finish(&e, 60);
    assert!(f.ok == 1 && f.bytes < 3_000_000, "{f:?}");
    assert_eq!(hash(&root.join("big")), hash(&src.join("big")));
    // Cancelled in the middle, both ways: the parts are removed.
    for j in [rule(up(&src.join("big"), "/other"), Rule::Ask), down("/big", &back.join("big"), false)] {
        e.add("s", vec![j]);
        wait("some data", 20, || e.queue_rows(0, 1).first().is_some_and(|r| r.done > 500_000));
        e.cancel_all();
        wait("idle", 10, || e.idle());
        wait("cleaned up", 10, || tree(&back).is_empty() && !root.join(format!("other{PART}")).exists());
        assert!(!root.join("other").exists() && !back.join("big").exists());
    }
    // A source that changed starts again instead of mixing two versions.
    e.add("s", vec![rule(up(&src.join("big"), "/big2"), Rule::Ask)]);
    wait("some data", 20, || e.queue_rows(0, 1).first().is_some_and(|r| r.done > 500_000));
    e.pause_all(true);
    wait("stopped", 10, || e.active() == 0);
    std::fs::write(src.join("big"), data(2_900_000, 77)).unwrap();
    e.pause_all(false);
    assert_eq!(finish(&e, 60).ok, 1);
    assert_eq!(hash(&root.join("big2")), hash(&src.join("big")));
}

#[test]
fn cancel_at_any_moment() {
    let t = Tmp::new("q-cancel");
    let (src, back) = (t.dir("src"), t.dir("back"));
    sample(&src);
    let ssh = sshd(Config::new(t.dir("ssh")));
    let srv = ftp(Options::new(t.dir("ftp")));
    let sites = [Setup::ssh(ssh.port).go(), Setup::ftp(srv.port, Protocol::Ftp).go()];
    for (n, site) in sites.iter().enumerate() {
        let root = t.0.join(["ssh", "ftp"][n]);
        let e = queue(site, 3);
        for i in 0..25u64 {
            e.add("s", vec![rule(up(&src, "/x"), Rule::Overwrite), rule(down("/x", &back.join("y"), true), Rule::Overwrite)]);
            std::thread::sleep(Duration::from_micros(i * i * 300));
            e.cancel_all();
            // Folders may have added more in between.
            wait("idle", 20, || {
                e.cancel_all();
                e.idle()
            });
        }
        // Everything still works afterwards, and what is there is complete.
        e.cancel(&e.failed_rows(0, 99).iter().map(|r| r.job.id).collect::<Vec<_>>());
        e.events();
        e.add("s", vec![rule(up(&src, "/x"), Rule::Overwrite)]);
        let f = finish(&e, 60);
        assert_eq!(f.failed, 0, "{:?}", e.failed_rows(0, 9));
        let want = tree(&src);
        wait("no parts left", 20, || tree(&root.join("x")) == want);
    }
}

#[test]
fn limits_of_connections() {
    let t = Tmp::new("q-limit");
    let (src, root) = (t.dir("src"), t.dir("srv"));
    for i in 0..30 {
        std::fs::write(src.join(format!("{i}")), data(60_000, i)).unwrap();
    }
    let srv = ftp(Options { slow: 1_000_000, ..Options::new(root.clone()) });
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 3);
    e.add("s", vec![up(&src, "/a")]);
    finish(&e, 60);
    assert_eq!(srv.shared.most_transfers.load(SeqCst), 3);
    assert!(srv.shared.most_users.load(SeqCst) <= 4, "connections are used again");
    // The server allows fewer: goes on with those.
    let srv = ftp(Options { slow: 1_000_000, max_users: 2, ..Options::new(root.clone()) });
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 5);
    e.add("s", vec![up(&src, "/b")]);
    let f = finish(&e, 90);
    assert_eq!((f.ok, f.failed), (30, 0), "{:?}", e.failed_rows(0, 3));
    // A speed limit.
    let srv = ftp(Options::new(root));
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 3);
    e.limits(600_000, 0);
    let s = std::time::Instant::now();
    e.add("s", vec![up(&src, "/c")]);
    finish(&e, 60);
    let s = s.elapsed().as_secs_f64();
    assert!((2.4..12.0).contains(&s), "1.8 MB at 600 KB/s took {s} s");
}

#[test]
fn difficult_servers() {
    let t = Tmp::new("q-odd");
    let (src, root) = (t.dir("src"), t.dir("srv"));
    std::fs::write(src.join("f"), "new contents").unwrap();
    // Existing files can be written, but no new ones created.
    std::fs::write(root.join("f"), "old").unwrap();
    let srv = ftp(Options { no_new_files: true, ..Options::new(root.clone()) });
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 1);
    e.add("s", vec![rule(up(&src.join("f"), "/f"), Rule::Overwrite), up(&src.join("f"), "/g")]);
    let f = finish(&e, 20);
    assert_eq!((f.ok, f.failed), (1, 1));
    assert_eq!(std::fs::read_to_string(root.join("f")).unwrap(), "new contents");
    assert!(e.failed_rows(0, 1)[0].note.as_ref().unwrap().to_lowercase().contains("permission"));

    // Uploading onto a link changes the file behind it and keeps the link; permissions stay.
    std::fs::create_dir_all(root.join("releases")).unwrap();
    std::fs::write(root.join("releases/1"), "one").unwrap();
    let cfg = Config::new(root.clone());
    let shared = cfg.shared.clone();
    shared.links.lock().unwrap().insert("/current".into(), "releases/1".into());
    shared.modes.lock().unwrap().insert(root.join("f"), 0o755);
    let ssh = sshd(cfg);
    let site = Setup::ssh(ssh.port).go();
    let e = queue(&site, 1);
    e.add("s", vec![rule(up(&src.join("f"), "/current"), Rule::Overwrite), rule(up(&src.join("f"), "/f"), Rule::Overwrite)]);
    let f = finish(&e, 20);
    assert_eq!((f.ok, f.failed), (2, 0), "{:?}", e.failed_rows(0, 3));
    assert!(shared.links.lock().unwrap().contains_key("/current"));
    assert_eq!(std::fs::read_to_string(root.join("releases/1")).unwrap(), "new contents");
    let part = root.join(format!("f{PART}"));
    assert_eq!(shared.modes.lock().unwrap().get(&part).copied(), Some(0o755), "set on the new copy before it replaces the old one");

    // Files that are gone, and a folder the server does not show.
    e.add("s", vec![down("/nothing", &src.join("n"), false), up(&src.join("not here"), "/n")]);
    let f = finish(&e, 20);
    assert_eq!(f.failed, 2);
    assert!(e.failed_rows(0, 9).iter().all(|r| r.note.as_ref().is_some_and(|n| n.len() > 15)));
}

#[test]
fn hostile_names_stay_inside() {
    let t = Tmp::new("q-hostile");
    let root = t.dir("srv");
    std::fs::write(root.join("good.txt"), "ok").unwrap();
    let back = t.dir("outer").join("inner");
    let mut o = Options::new(root.clone());
    o.extra = ["..\\up.txt", "C:\\up.txt", "C:up.txt", "good.txt:stream", "CON", "aux.txt", "dot.", "space ", "a\\b", "NUL .txt", "COM¹", "x\u{202E}txt.exe"].iter().map(|n| format!("type=file;size=2;modify=20240101000000; {n}")).collect();
    let srv = ftp(o);
    let mut c = Config::new(root);
    c.hostile_names = true;
    let ssh = sshd(c);
    for s in [Setup::ftp(srv.port, Protocol::Ftp), Setup::ssh(ssh.port)] {
        let site = s.go();
        let e = queue(&site, 2);
        e.add("s", vec![rule(down("/", &back, true), Rule::Overwrite)]);
        let f = finish(&e, 60);
        assert!(f.ok == 1 && f.skipped >= 3, "{f:?}");
        let here: Vec<String> = tree(&t.0.join("outer")).into_iter().map(|x| x.0).collect();
        assert_eq!(here, ["inner/", "inner/good.txt"]);
        assert!(!Path::new("up.txt").exists() && !Path::new("b").exists());
        assert!(e.done_rows(0, 99).iter().any(|r| r.state == RowState::Skipped && r.note.as_ref().unwrap().contains("Windows does not allow")));
    }
}

#[test]
fn names_that_differ_only_in_case() {
    // A Windows folder cannot hold both, so the server shows them as links to two files.
    let t = Tmp::new("q-case");
    let root = t.dir("srv");
    std::fs::create_dir_all(root.join("d")).unwrap();
    std::fs::write(root.join("one"), "1").unwrap();
    std::fs::write(root.join("two"), "2").unwrap();
    let srv = ftp(Options::new(root));
    srv.shared.links.lock().unwrap().extend([("/d/README".to_string(), "/one".to_string()), ("/d/Readme".into(), "/two".into())]);
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 2);
    let back = t.dir("back");
    e.add("s", vec![down("/d", &back.join("d"), true)]);
    assert_eq!(finish(&e, 20).ok, 2);
    let mut both: Vec<String> = std::fs::read_dir(back.join("d")).unwrap().flatten().map(|f| std::fs::read_to_string(f.path()).unwrap()).collect();
    both.sort();
    assert_eq!(both, ["1", "2"]);
}

#[test]
fn the_queue_survives_a_restart() {
    let t = Tmp::new("q-save");
    let (src, root) = (t.dir("src"), t.dir("srv"));
    std::fs::write(src.join("big"), data(3_000_000, 5)).unwrap();
    std::fs::write(src.join("سڵاو"), "x").unwrap();
    let srv = ftp(Options { slow: 1_500_000, ..Options::new(root.clone()) });
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let file = t.0.join("transfers.json");
    {
        let e = Engine::new(Some(file.clone()), Arc::new(|| {}));
        e.register("s", site.conn.clone(), 1);
        e.add("s", vec![up(&src.join("big"), "/big"), up(&src.join("سڵاو"), "/سڵاو")]);
        wait("some data", 20, || e.queue_rows(0, 1).first().is_some_and(|r| r.done > 900_000));
        e.pause_all(true);
        wait("stopped", 10, || e.active() == 0);
        e.save();
    }
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(!saved.contains(hostforge::files::testftp::PASSWORD) && !saved.contains("127.0.0.1") && saved.contains("سڵاو"));
    let e = Engine::new(Some(file.clone()), Arc::new(|| {}));
    e.hurry(20);
    assert!(e.message.is_none());
    assert_eq!(e.queue_rows(0, 9).iter().map(|r| r.state).collect::<Vec<_>>(), [RowState::NoSite, RowState::NoSite]);
    assert_eq!(e.missing_sites(), ["s"]);
    e.register("s", site.conn.clone(), 1);
    let f = finish(&e, 60);
    assert!(f.ok == 2 && f.bytes < 2_600_000, "{f:?}");
    assert_eq!(hash(&root.join("big")), hash(&src.join("big")));
    e.save();
    // A damaged list is kept aside.
    std::fs::write(&file, "{ broken").unwrap();
    let e = Engine::new(Some(file.clone()), Arc::new(|| {}));
    assert!(e.message.is_some() && e.idle() && !file.exists());
}

#[test]
fn a_wrong_password_stops_the_site_and_not_the_queue() {
    let t = Tmp::new("q-auth");
    let (src, root) = (t.dir("src"), t.dir("srv"));
    std::fs::write(src.join("f"), "x").unwrap();
    let srv = ftp(Options::new(root.clone()));
    let mut s = Setup::ftp(srv.port, Protocol::Ftp);
    (s.password, s.typed) = (Some("bad".into()), "bad".into());
    let bad = s.go();
    let good = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&bad, 1);
    e.add("s", vec![up(&src.join("f"), "/f")]);
    wait("stopped", 20, || e.summary().sites.iter().any(|x| x.stopped.is_some()));
    let tries = srv.shared.said("PASS");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(srv.shared.said("PASS"), tries, "not tried on and on");
    // Another site goes on meanwhile.
    e.register("t", good.conn.clone(), 1);
    e.add("t", vec![up(&src.join("f"), "/g")]);
    wait("the other site", 20, || root.join("g").exists());
    // With the right password it goes on by itself.
    e.register("s", good.conn.clone(), 1);
    finish(&e, 20);
    assert!(root.join("f").exists());

    // A server that is away for a moment is only waited for.
    srv.shared.down.store(true, SeqCst);
    srv.shared.kill_all();
    e.add("t", vec![up(&src.join("f"), "/h")]);
    wait("a pause", 20, || e.summary().sites.iter().any(|x| x.retry_in.is_some()));
    srv.shared.down.store(false, SeqCst);
    assert_eq!(finish(&e, 60).ok, 1);
}

#[test]
fn order_and_retry() {
    let t = Tmp::new("q-order");
    let (src, root) = (t.dir("src"), t.dir("srv"));
    let srv = ftp(Options::new(root.clone()));
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 1);
    e.pause_all(true);
    let names = ["a", "b", "c", "d"];
    e.add("s", names.iter().map(|n| up(&src.join(n), &format!("/{n}"))).collect());
    let rows = || e.queue_rows(0, 9).iter().map(|r| r.job.name()).collect::<String>();
    let id = |n: &str| e.queue_rows(0, 9).iter().find(|r| r.job.name() == n).unwrap().job.id;
    assert_eq!(rows(), "abcd");
    e.shift(&[id("d")], i64::MIN);
    assert_eq!(rows(), "dabc");
    e.shift(&[id("a"), id("b")], 1);
    assert_eq!(rows(), "dcab");
    e.shift(&[id("a"), id("b")], -1);
    assert_eq!(rows(), "dabc");
    e.shift(&[id("d")], i64::MAX);
    assert_eq!(rows(), "abcd");
    // The same again is not queued twice.
    e.add("s", vec![up(&src.join("a"), "/a")]);
    assert_eq!(rows(), "abcd");
    e.pause_all(false);
    assert_eq!(finish(&e, 20).failed, 4, "the files are not there yet");
    for n in names {
        std::fs::write(src.join(n), n).unwrap();
    }
    e.retry(&[e.failed_rows(0, 1)[0].job.id]);
    assert_eq!(finish(&e, 20).ok, 1);
    e.retry(&[]);
    assert_eq!(finish(&e, 20).ok, 3);
    assert_eq!(e.summary().failed, 0);
}

fn scan(e: &Engine, root: &str, masks: &Masks) -> hostforge::files::ops::Tree {
    let h = e.task("s", Work::Scan { root: root.into(), masks: masks.clone() }).unwrap();
    match h.result.recv_timeout(Duration::from_secs(30)).unwrap().unwrap() {
        TaskOut::Tree(t) => t,
        _ => panic!(),
    }
}

#[test]
fn compare_and_synchronise() {
    let t = Tmp::new("q-sync");
    let (here, root) = (t.dir("here"), t.dir("srv"));
    sample(&here);
    std::fs::write(here.join("skip.log"), "x").unwrap();
    std::fs::create_dir_all(root.join("web/old/deep")).unwrap();
    std::fs::write(root.join("web/old/deep/gone.txt"), "x").unwrap();
    std::fs::write(root.join("web/server.log"), "keep").unwrap();
    std::fs::write(root.join("web/a.txt"), "different size").unwrap();
    age(&root.join("web/a.txt"), 1_500_000_000);
    let ssh = sshd(Config::new(root.clone()));
    let site = Setup::ssh(ssh.port).go();
    let e = queue(&site, 3);
    let masks = Masks::parse("*.log");
    let look = |o: &sync::Options| sync::plan(&sync::scan_local(&here, &masks, &Progress::default()).unwrap(), &scan(&e, "/web", &masks), o);
    let o = sync::Options { delete: true, ..Default::default() };
    let p = look(&o);
    assert!(p.notes.is_empty(), "{:?}", p.notes);
    let s = sync::steps(&p, &here, "/web");
    // Someone changes a file after the preview: the queue asks.
    std::fs::write(root.join("web/a.txt"), "changed meanwhile").unwrap();
    let removed = e.task("s", Work::Remove(s.delete_remote.clone())).unwrap();
    match removed.result.recv_timeout(Duration::from_secs(20)).unwrap().unwrap() {
        TaskOut::Outcome(o) => assert_eq!((o.done, o.failed.len()), (3, 0), "{o:?}"),
        _ => panic!(),
    }
    e.add("s", s.jobs);
    wait("a question", 20, || e.first_ask().is_some());
    let a = e.first_ask().unwrap();
    assert!(a.job.remote == "/web/a.txt" && a.why.as_ref().unwrap().contains("after the preview"), "{a:?}");
    e.answer(a.job.id, Some(Rule::Overwrite), false);
    let f = finish(&e, 60);
    assert_eq!(f.failed, 0, "{:?}", e.failed_rows(0, 5));
    // Equal now, except for what the masks leave out; the server's log is untouched.
    let p = look(&o);
    assert!(p.items.is_empty(), "{:?}", p.items);
    assert!(root.join("web/server.log").exists() && !root.join("web/skip.log").exists());
    let strip = |v: Vec<(String, String, i64)>| v.into_iter().filter(|x| !x.0.ends_with(".log")).collect::<Vec<_>>();
    assert_eq!(strip(tree(&here)), strip(tree(&root.join("web"))));
    // Both ways, files made on each side.
    std::fs::create_dir_all(root.join("web/fresh/x")).unwrap();
    std::fs::write(root.join("web/fresh/x/s.txt"), "s").unwrap();
    std::fs::write(here.join("l.txt"), "l").unwrap();
    let o = sync::Options { direction: Direction::Both, ..Default::default() };
    e.add("s", sync::steps(&look(&o), &here, "/web").jobs);
    assert_eq!(finish(&e, 60).failed, 0);
    assert!(here.join("fresh/x/s.txt").exists() && root.join("web/l.txt").exists());
    assert!(look(&o).items.is_empty());
}

#[test]
fn tasks_can_be_stopped_and_report_errors() {
    let t = Tmp::new("q-task");
    let root = t.dir("srv");
    sample(&root);
    let srv = ftp(Options::new(root.clone()));
    let site = Setup::ftp(srv.port, Protocol::Ftp).go();
    let e = queue(&site, 1);
    let h = e.task("s", Work::Find { root: "/".into(), what: "سڵاو".into() }).unwrap();
    assert!(h.result.recv_timeout(Duration::from_secs(20)).unwrap().is_ok());
    assert_eq!(h.found.lock().unwrap()[0].rel, "سڵاو جیهان.txt");
    let h = e.task("s", Work::Delete(vec!["/sub".into(), "/none".into()])).unwrap();
    match h.result.recv_timeout(Duration::from_secs(20)).unwrap().unwrap() {
        TaskOut::Outcome(o) => assert_eq!((o.done, o.failed.len()), (6, 1), "{o:?}"),
        _ => panic!(),
    }
    // The server closed the idle connection: noticed and opened again.
    srv.shared.kill_all();
    std::thread::sleep(Duration::from_millis(100));
    let h = e.task("s", Work::Find { root: "/".into(), what: "a".into() }).unwrap();
    assert!(h.result.recv_timeout(Duration::from_secs(20)).unwrap().is_ok());
    // Reading for a drag to Explorer.
    let mut r = e.reader("s", "/a.txt", 3);
    let got = block(async {
        let mut v = vec![];
        while let Some(x) = r.recv().await {
            v.extend(x.unwrap());
        }
        v
    });
    assert_eq!(got, std::fs::read(root.join("a.txt")).unwrap()[3..]);
    let mut r = e.reader("s", "/missing", 0);
    assert!(block(r.recv()).unwrap().is_err());
    assert!(e.task("unknown", Work::Delete(vec![])).is_err());
}

#[test]
fn editing_a_remote_file() {
    let t = Tmp::new("q-edit");
    let root = t.dir("srv");
    std::fs::write(root.join("site.conf"), "one").unwrap();
    age(&root.join("site.conf"), 1_700_000_000);
    let srv = sshd(Config::new(root.clone()));
    let site = Setup::ssh(srv.port).go();
    let e = queue(&site, 2);
    let (mut ed, _) = edit::Edits::new(t.dir("edit"));
    ed.launch = false;
    let apply = |d: edit::Do| {
        if let edit::Do::Queue(s, j) = d {
            e.add(&s, vec![NewJob { ..j }]);
        }
    };
    apply(ed.open("s", "/site.conf", edit::With::Program(String::new())).unwrap());
    let step = |ed: &mut edit::Edits, what: &str, until: &mut dyn FnMut(&edit::Edits) -> bool| {
        wait(what, 20, || {
            for ev in e.events() {
                if let QEvent::Edit(id, r) = ev {
                    ed.finished(id, r);
                }
            }
            for d in ed.poll() {
                if let edit::Do::Queue(s, j) = d {
                    e.add(&s, vec![j]);
                }
            }
            until(ed)
        })
    };
    step(&mut ed, "opened", &mut |x| x.list[0].state == edit::State::Watching);
    let copy = ed.list[0].copy.clone();
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "one");
    for (i, text) in ["two!", "three", "four"].iter().enumerate() {
        std::fs::write(&copy, text).unwrap();
        age(&copy, 1_700_000_100 + i as i64 * 100);
        step(&mut ed, text, &mut |x| std::fs::read_to_string(root.join("site.conf")).unwrap_or_default() == *text && x.list[0].state == edit::State::Watching);
    }
    // Someone else changed it: asked first.
    std::fs::write(root.join("site.conf"), "someone else's").unwrap();
    std::fs::write(&copy, "mine").unwrap();
    step(&mut ed, "a question", &mut |_| e.first_ask().is_some());
    let a = e.first_ask().unwrap();
    assert!(a.why.unwrap().contains("changed on the server") || e.first_ask().unwrap().why.unwrap().contains("on the server changed"));
    assert_eq!(std::fs::read_to_string(root.join("site.conf")).unwrap(), "someone else's");
    e.answer(a.job.id, None, false);
    step(&mut ed, "not sent", &mut |x| matches!(x.list[0].state, edit::State::NotSent(_)));
    assert_eq!(ed.unsent().len(), 1);
    let _ = time::show(0);
}
