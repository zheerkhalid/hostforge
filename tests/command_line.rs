//! The built program, started with options that must never open the window.
//! Every run gets an empty data folder of its own.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Exit code, standard output, standard error.
fn run(name: &str, args: &[&str]) -> (i32, String, String) {
    let dir = std::env::temp_dir().join(format!("hostforge-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_HostForge"))
        .args(args)
        .env("LOCALAPPDATA", &dir)
        .env("APPDATA", &dir)
        .env("HOSTFORGE_HOME", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            panic!("{args:?} did not exit: it opened the window");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    let left = std::fs::read_dir(&dir).unwrap().count();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(left, 0, "{args:?} touched the data folder");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn version_and_help_answer_and_exit() {
    let (code, out, _) = run("version", &["--version"]);
    assert_eq!(code, 0);
    assert_eq!(
        out.trim(),
        format!("HostForge {}", env!("CARGO_PKG_VERSION"))
    );
    let (code, out, _) = run("help", &["--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("--selftest"));
}

#[test]
fn unknown_options_print_the_help_and_fail() {
    for (name, args) in [
        ("typo", &["--versoin"][..]),
        ("word", &["version"]),
        ("after-demo", &["--demo", "--nope"]),
        ("no-value", &["--view"]),
        ("after-selftest", &["--selftest", "--nope"]),
        ("shot", &["--screenshot", "x.png"]),
    ] {
        let (code, _, err) = run(name, args);
        assert_eq!(code, 2, "{args:?}");
        assert!(err.contains("--"), "{args:?}: {err}");
    }
}
