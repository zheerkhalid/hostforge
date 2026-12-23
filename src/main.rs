#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use hostforge::ui::{self, Options};
use std::path::PathBuf;

const HELP: &str = "HostForge - SSH client and host manager

Usage: HostForge.exe [options]

  --demo                 Open with invented hosts; nothing is read or saved
  --screenshot <png>     (with --demo) Save a picture of the window and quit
  --view <name>          Page for --screenshot: hosts, terminal, split, sftp,
                         history, editor, keychain, snippets, forwarding,
                         known-hosts, settings, hostkey, find, locked
  --light                Light theme (for --screenshot)
  --selftest             Check encryption, keys, terminal and SSH against a
                         throwaway local server, then quit
  --home                 Print the data folder and quit
  --version              Print the version and quit
  --help                 Show this text";

fn attach_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    // Never print a panic payload: it could contain a secret.
    std::panic::set_hook(Box::new(|info| {
        let loc = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        eprintln!("HostForge stopped because of an internal error{loc}.");
    }));

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut options = Options::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--demo" => options.demo = true,
            "--light" => options.light = true,
            "--screenshot" => {
                i += 1;
                match args.get(i) {
                    Some(p) => options.screenshot = Some(PathBuf::from(p)),
                    None => fail("--screenshot needs a file name"),
                }
            }
            "--view" => {
                i += 1;
                options.view = args.get(i).cloned();
            }
            "--selftest" => {
                attach_console();
                std::process::exit(hostforge::selftest::run());
            }
            "--home" => {
                attach_console();
                println!("{}", hostforge::paths::data_dir().display());
                return;
            }
            "--version" | "-V" => {
                attach_console();
                println!("HostForge {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" | "/?" => {
                attach_console();
                println!("{HELP}");
                return;
            }
            other => fail(&format!("Unknown option: {other}\n\n{HELP}")),
        }
        i += 1;
    }
    if options.screenshot.is_some() && !options.demo {
        fail("--screenshot works only with --demo, so no real hosts appear in pictures.");
    }
    if let Err(e) = ui::run(options) {
        attach_console();
        eprintln!("HostForge could not open its window: {e}");
        std::process::exit(1);
    }
}

fn fail(msg: &str) -> ! {
    attach_console();
    eprintln!("{msg}");
    std::process::exit(2);
}
