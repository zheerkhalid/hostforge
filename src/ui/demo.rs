//! Invented data for `--demo` and screenshots. Nothing here touches the
//! network or the disk. Addresses are from the documentation ranges
//! (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24) and `.example` names.

use crate::model::{AuthMethod, Forward, ForwardKind, Host, Protocol, Store};
use crate::term::Term;
use crate::vault::{KeyEntry, Snippet, VaultData};
use std::sync::{Arc, Mutex};

fn host(id: &str, name: &str, group: &str, addr: &str, user: &str, auth: AuthMethod, tags: &[&str], color: Option<u8>) -> Host {
    Host {
        id: id.into(),
        name: name.into(),
        group: group.into(),
        address: addr.into(),
        username: user.into(),
        auth,
        key_id: (auth == AuthMethod::Key).then(|| "k1".into()),
        tags: tags.iter().map(|s| s.to_string()).collect(),
        color,
        last_used: 1_766_000_000,
        ..Default::default()
    }
}

pub fn store() -> Store {
    let mut hosts = vec![
        host("bastion", "bastion", "Production", "203.0.113.5", "ops", AuthMethod::Key, &["prod", "jump"], Some(0)),
        host("web1", "web-01", "Production", "203.0.113.10", "deploy", AuthMethod::Key, &["prod", "nginx"], Some(3)),
        host("web2", "web-02", "Production", "203.0.113.11", "deploy", AuthMethod::Key, &["prod", "nginx"], Some(3)),
        host("db1", "db-primary", "Production", "10.20.0.15", "postgres", AuthMethod::Key, &["prod", "postgres"], Some(5)),
        host("stage", "staging-app", "Staging", "198.51.100.42", "deploy", AuthMethod::Password, &["staging"], Some(1)),
        host("ci", "ci-runner", "Staging", "198.51.100.60", "runner", AuthMethod::Agent, &["ci"], Some(6)),
        host("nas", "home-nas", "Home", "nas.home.example", "admin", AuthMethod::Password, &["home"], Some(4)),
        host("pi", "raspberry-pi", "Home", "pi.home.example", "pi", AuthMethod::Key, &["home", "arm"], Some(7)),
    ];
    let mut shop = host("shop", "shop-uploads", "Hosting", "ftp.shop.example", "webmaster", AuthMethod::Password, &["ftps"], Some(2));
    shop.protocol = Protocol::FtpsExplicit;
    shop.port = 21;
    let mut old = host("scanner", "office-scanner", "Hosting", "192.0.2.80", "scan", AuthMethod::Password, &["ftp"], None);
    old.protocol = Protocol::Ftp;
    old.port = 21;
    hosts.extend([shop, old]);
    hosts[3].jump = Some("bastion".into());
    hosts[3].port = 22;
    hosts[5].port = 2222;
    Store {
        hosts,
        forwards: vec![
            Forward { id: "f1".into(), name: "Postgres".into(), host_id: "db1".into(), kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: 15432, dest_host: "127.0.0.1".into(), dest_port: 5432, with_terminal: false },
            Forward { id: "f2".into(), name: "Grafana".into(), host_id: "web1".into(), kind: ForwardKind::Local, bind_addr: "127.0.0.1".into(), bind_port: 3000, dest_host: "10.20.0.30".into(), dest_port: 3000, with_terminal: true },
            Forward { id: "f3".into(), name: "Webhook tunnel".into(), host_id: "stage".into(), kind: ForwardKind::Remote, bind_addr: "127.0.0.1".into(), bind_port: 9000, dest_host: "127.0.0.1".into(), dest_port: 8080, with_terminal: false },
        ],
        groups: vec!["Production".into(), "Staging".into(), "Home".into(), "Hosting".into()],
    }
}

pub fn vault() -> VaultData {
    let mut v = VaultData::default();
    let key = |id: &str, name: &str, public: &str, algorithm: &str, fingerprint: &str, encrypted: bool, created: i64| {
        let mut k = KeyEntry::default();
        k.id = id.into();
        k.name = name.into();
        k.public = public.into();
        k.algorithm = algorithm.into();
        k.fingerprint = fingerprint.into();
        k.encrypted = encrypted;
        k.created = created;
        k
    };
    v.keys = vec![
        key("k1", "laptop-ed25519", "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHdlbW9rZXlfZm9yX3NjcmVlbnNob3RzX29ubHlfX18 laptop", "ssh-ed25519", "SHA256:q3vZ0Yt1xD3moKeyFingerPrintOnlyForDemo00aBc", false, 1_765_000_000),
        key("k2", "ci-deploy-rsa", "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQDdemo ci", "ssh-rsa", "SHA256:Lm8demoRsaFingerprintForScreenshots0000xYz12", true, 1_764_000_000),
    ];
    for cmd in ["sudo systemctl status nginx", "df -h", "docker ps", "tail -f /var/log/nginx/access.log", "git pull --rebase", "sudo systemctl reload nginx", "htop", "journalctl -u app -n 100"] {
        v.record("web1", cmd);
    }
    for cmd in ["psql -c 'select now()'", "pg_lsclusters", "du -sh /var/lib/postgresql"] {
        v.record("db1", cmd);
    }
    v.snippets = vec![
        Snippet { id: "s1".into(), name: "Update packages".into(), body: "sudo apt update && sudo apt upgrade -y".into() },
        Snippet { id: "s2".into(), name: "Disk and memory".into(), body: "df -h\nfree -m".into() },
        Snippet { id: "s3".into(), name: "Restart app".into(), body: "sudo systemctl restart app\nsudo systemctl status app --no-pager".into() },
    ];
    v
}

const PROMPT: &str = "\x1b[1;32mdeploy@web-01\x1b[0m:\x1b[1;34m~\x1b[0m$ ";

/// A pretend shell: it answers a few commands with canned output.
pub struct DemoShell {
    line: String,
    prompt: String,
}

impl DemoShell {
    pub fn start(term: &Arc<Mutex<Term>>, host: &Host) -> DemoShell {
        let prompt = PROMPT.replace("deploy@web-01", &format!("{}@{}", host.username, host.name));
        let mut t = term.lock().unwrap();
        t.feed(b"\x1b[2J\x1b[H");
        let motd = format!(
            "Welcome to Ubuntu 24.04.1 LTS (GNU/Linux 6.8.0-49-generic x86_64)\r\n\r\n  System load:  0.18               Processes:             142\r\n  Usage of /:   41.7% of 77.35GB   Users logged in:       1\r\n  Memory usage: 38%                IPv4 address for eth0: {}\r\n\r\n",
            host.address
        );
        t.feed(motd.as_bytes());
        let p = prompt.clone();
        t.feed(format!("{p}sudo systemctl status nginx --no-pager\r\n").as_bytes());
        t.feed("\x1b[1;32m●\x1b[0m nginx.service - A high performance web server and a reverse proxy server\r\n     Loaded: loaded (/lib/systemd/system/nginx.service; \x1b[1;32menabled\x1b[0m)\r\n     Active: \x1b[1;32mactive (running)\x1b[0m since Fri 2026-12-18 09:12:44 UTC; 1 day 3h ago\r\n   Main PID: 1042 (nginx)\r\n      Tasks: 5 (limit: 4558)\r\n     Memory: 9.8M (peak: 12.1M)\r\n\r\n".as_bytes());
        t.feed(format!("{p}ls -la /var/www\r\n").as_bytes());
        t.feed(b"total 20\r\ndrwxr-xr-x  5 deploy www-data 4096 Dec 18 09:10 \x1b[1;34m.\x1b[0m\r\ndrwxr-xr-x 14 root   root     4096 Nov  2 14:03 \x1b[1;34m..\x1b[0m\r\ndrwxr-xr-x  8 deploy www-data 4096 Dec 18 09:10 \x1b[1;34mapp\x1b[0m\r\n-rwxr-xr-x  1 deploy www-data  612 Dec 12 16:44 \x1b[1;32mdeploy.sh\x1b[0m\r\nlrwxrwxrwx  1 deploy www-data   19 Dec 18 09:10 \x1b[1;36mcurrent\x1b[0m -> /var/www/app/rel42\r\n\r\n");
        t.feed(format!("{p}docker ps --format 'table {{{{.Names}}}}\\t{{{{.Status}}}}'\r\n").as_bytes());
        t.feed("NAMES          STATUS\r\napp-web-1      Up 27 hours (\x1b[32mhealthy\x1b[0m)\r\napp-worker-1   Up 27 hours\r\nredis          Up 3 days\r\n\r\n".as_bytes());
        t.feed(p.as_bytes());
        drop(t);
        DemoShell { line: String::new(), prompt }
    }

    pub fn input(&mut self, term: &Arc<Mutex<Term>>, bytes: &[u8]) {
        let mut t = term.lock().unwrap();
        for c in String::from_utf8_lossy(bytes).chars() {
            match c {
                '\r' => {
                    let cmd = std::mem::take(&mut self.line);
                    let out = match cmd.trim() {
                        "" => String::new(),
                        "uptime" => " 12:31:07 up 1 day,  3:18,  1 user,  load average: 0.18, 0.21, 0.19\r\n".into(),
                        "whoami" => "deploy\r\n".into(),
                        "df -h" => "Filesystem      Size  Used Avail Use% Mounted on\r\n/dev/sda1        78G   33G   45G  42% /\r\ntmpfs           2.0G     0  2.0G   0% /dev/shm\r\n".into(),
                        "ls" => "\x1b[1;34mapp\x1b[0m  \x1b[1;32mdeploy.sh\x1b[0m  \x1b[1;36mcurrent\x1b[0m  notes.txt\r\n".into(),
                        "clear" => {
                            t.feed(b"\x1b[2J\x1b[H");
                            String::new()
                        }
                        c => format!("(demo) {c}: this is the demo mode, nothing runs\r\n"),
                    };
                    t.feed(format!("\r\n{out}{}", self.prompt).as_bytes());
                }
                '\x7f' => {
                    if self.line.pop().is_some() {
                        t.feed(b"\x08 \x08");
                    }
                }
                '\x03' => {
                    self.line.clear();
                    t.feed(format!("^C\r\n{}", self.prompt).as_bytes());
                }
                c if !c.is_control() => {
                    self.line.push(c);
                    t.feed(c.to_string().as_bytes());
                }
                _ => {}
            }
        }
    }
}

/// A full-screen, htop-like view for the split-pane screenshot.
/// Cuts a line with colour codes to `cols` visible characters.
fn clip(line: &str, cols: usize) -> String {
    let mut out = String::new();
    let mut seen = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            for d in chars.by_ref() {
                out.push(d);
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else if seen < cols {
            out.push(c);
            seen += 1;
        }
    }
    out.push_str("\x1b[0m");
    out
}

pub fn fill_monitor(term: &Arc<Mutex<Term>>) {
    let mut t = term.lock().unwrap();
    let (rows, cols) = t.size();
    let mut s = String::from("\x1b[?1049h\x1b[2J\x1b[H");
    let bar = |label: &str, frac: f32, w: usize| -> String {
        let n = ((w as f32) * frac) as usize;
        format!("\x1b[1;36m{label}\x1b[0m[\x1b[32m{}\x1b[31m{}\x1b[0m{}\x1b[0m] {:>4.1}%", "|".repeat(n * 2 / 3), "|".repeat(n - n * 2 / 3), " ".repeat(w.saturating_sub(n)), frac * 100.0)
    };
    let w = (cols as usize).saturating_sub(16).clamp(10, 60);
    for (i, f) in [0.31f32, 0.18, 0.57, 0.12].iter().enumerate() {
        s.push_str(&format!("  {}\r\n", bar(&format!("{i:>2}"), *f, w)));
    }
    s.push_str(&format!("  {}\r\n", bar("Mem", 0.38, w)));
    s.push_str(&format!("  {}\r\n\r\n", bar("Swp", 0.02, w)));
    s.push_str("  \x1b[1mTasks:\x1b[0m 142, 312 thr; \x1b[1;32m1 running\x1b[0m   \x1b[1mLoad average:\x1b[0m 0.18 0.21 0.19   \x1b[1mUptime:\x1b[0m 1 day, 03:18:52\r\n\r\n");
    s.push_str("\x1b[30;42m    PID USER      PRI  NI  VIRT   RES   SHR S CPU% MEM%   TIME+  Command                                   \x1b[0m\r\n");
    let procs = [
        (1042, "www-data", "0.7", "0.4", "nginx: worker process"),
        (2210, "deploy", "4.1", "6.2", "node /var/www/app/current/server.js"),
        (2245, "deploy", "1.3", "3.9", "node /var/www/app/current/worker.js"),
        (801, "redis", "0.3", "1.1", "redis-server 127.0.0.1:6379"),
        (1, "root", "0.0", "0.3", "/sbin/init"),
        (612, "root", "0.0", "0.2", "sshd: /usr/sbin/sshd -D"),
    ];
    for (pid, user, cpu, mem, cmd) in procs {
        s.push_str(&format!("{pid:>7} {user:<9}  20   0  812M  64M  12M S {cpu:>4} {mem:>4}  2:11.40 {cmd}\r\n"));
    }
    let last = rows.max(2);
    s.push_str(&format!("\x1b[{last};1H\x1b[30;46mF1\x1b[0mHelp  \x1b[30;46mF2\x1b[0mSetup \x1b[30;46mF3\x1b[0mSearch\x1b[30;46mF5\x1b[0mTree  \x1b[30;46mF9\x1b[0mKill  \x1b[30;46mF10\x1b[0mQuit"));
    let clipped: Vec<String> = s.split("\r\n").map(|l| clip(l, cols as usize)).collect();
    t.feed(clipped.join("\r\n").as_bytes());
}
