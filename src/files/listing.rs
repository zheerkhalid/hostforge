//! Folder listings of FTP servers: `MLSD` lines, and the many shapes of `LIST`
//! output (Unix `ls -l` with and without a group, numeric ids, ACL marks and
//! localised or ISO dates; Windows/DOS; EPLF; and a few older systems).

use super::time::{civil, stamp};
use super::types::{parse_perms, Entry, FileKind};

/// `type=file;size=12;modify=20240102030405;UNIX.mode=0644; name.txt`
pub fn mlsd(line: &str) -> Option<Entry> {
    let (facts, name) = line.split_once(' ')?;
    if name.is_empty() || !facts.is_empty() && !facts.contains('=') {
        return None;
    }
    let mut e = Entry { name: name.to_string(), mtime_step: 1, ..Default::default() };
    for fact in facts.split(';') {
        let Some((k, v)) = fact.split_once('=') else { continue };
        match k.to_ascii_lowercase().as_str() {
            "type" => {
                let l = v.to_ascii_lowercase();
                match l.as_str() {
                    "file" => {}
                    "dir" => e.kind = FileKind::Dir,
                    // The folder itself and its parent.
                    "cdir" | "pdir" => return None,
                    _ if l.starts_with("os.unix=slink") || l.starts_with("os.unix=symlink") => {
                        e.kind = FileKind::Link;
                        e.link = v.split_once(':').map(|(_, t)| t.to_string()).filter(|t| !t.is_empty());
                    }
                    _ => e.kind = FileKind::Other,
                }
            }
            "size" | "sizd" => e.size = v.parse().unwrap_or(0),
            "modify" => e.mtime = super::time::parse_compact(v),
            "unix.mode" => e.perms = u32::from_str_radix(v, 8).ok().map(|m| m & 0o7777),
            "unix.ownername" => e.owner = v.to_string(),
            "unix.groupname" => e.group = v.to_string(),
            "unix.owner" | "unix.uid" if e.owner.is_empty() => e.owner = v.to_string(),
            "unix.group" | "unix.gid" if e.group.is_empty() => e.group = v.to_string(),
            _ => {}
        }
    }
    e.hidden = e.name.starts_with('.');
    Some(e)
}

/// The next word and where the text after it starts.
fn word(s: &str, from: usize) -> Option<(&str, usize)> {
    let rest = s.get(from..)?;
    let start = from + (rest.len() - rest.trim_start_matches([' ', '\t']).len());
    let rest = &s[start..];
    if rest.is_empty() {
        return None;
    }
    let len = rest.find([' ', '\t']).unwrap_or(rest.len());
    Some((&rest[..len], start + len))
}

fn month(s: &str) -> Option<u32> {
    // English first, then the short names servers with other languages send.
    const M: [&[&str]; 12] = [
        &["jan", "ene", "janv", "gen", "oca", "янв", "1月"],
        &["feb", "fév", "fev", "févr", "şub", "фев", "2月"],
        &["mar", "mär", "mrt", "mars", "мар", "3月", "mrz"],
        &["apr", "abr", "avr", "avril", "nis", "апр", "4月"],
        &["may", "mai", "mei", "mag", "май", "мая", "5月"],
        &["jun", "juin", "giu", "haz", "июн", "6月"],
        &["jul", "juil", "lug", "tem", "июл", "7月"],
        &["aug", "ago", "aoû", "août", "ağu", "авг", "8月"],
        &["sep", "set", "sept", "eyl", "сен", "9月"],
        &["oct", "okt", "out", "ott", "eki", "окт", "10月"],
        &["nov", "kas", "ноя", "11月"],
        &["dec", "dez", "dic", "déc", "ara", "дек", "12月"],
    ];
    let l = s.trim_end_matches(['.', ',']).to_lowercase();
    M.iter().position(|names| names.contains(&l.as_str())).map(|i| i as u32 + 1)
}

fn clock(s: &str) -> Option<(u32, u32, Option<u32>)> {
    let mut p = s.split(':');
    let h: u32 = p.next()?.parse().ok()?;
    let m: u32 = p.next().filter(|m| m.len() == 2)?.parse().ok()?;
    let sec = match p.next() {
        Some(x) => Some(x.split('.').next()?.parse().ok()?),
        None => None,
    };
    (h < 24 && m < 60).then_some((h, m, sec))
}

/// Reads a date at `from`. Returns (time as written, step, where the name begins).
/// `now` decides the year of dates like `Dec 24 13:05`.
fn unix_date(s: &str, from: usize, now: i64) -> Option<(i64, u32, usize)> {
    let (a, i) = word(s, from)?;
    let (b, j) = word(s, i)?;
    // 2024-01-02 03:04[:05.000] [+0100]
    if a.len() == 10 && a.as_bytes().get(4) == Some(&b'-') {
        let mut n = a.split('-').map(|x| x.parse::<u32>().ok());
        let (y, m, d) = (n.next()??, n.next()??, n.next()??);
        let (h, mi, sec) = clock(b)?;
        let mut end = j;
        let mut t = stamp(y as i64, m, d, h, mi, sec.unwrap_or(0))?;
        if let Some((z, k)) = word(s, j).filter(|(z, _)| z.len() == 5 && z.starts_with(['+', '-']) && z[1..].bytes().all(|c| c.is_ascii_digit())) {
            let off = z[1..3].parse::<i64>().ok()? * 3600 + z[3..5].parse::<i64>().ok()? * 60;
            t -= if z.starts_with('-') { -off } else { off };
            end = k;
        }
        return Some((t, if sec.is_some() { 1 } else { 60 }, end));
    }
    let (c, k) = word(s, j)?;
    let day = |x: &str| x.trim_end_matches(['.', ',', '日']).parse::<u32>().ok().filter(|d| (1..=31).contains(d));
    // Jan 2 or 2 Jan
    let (m, d) = match (month(a), day(b)) {
        (Some(m), Some(d)) => (m, d),
        _ => (month(b)?, day(a)?),
    };
    if let Some((h, mi, sec)) = clock(c) {
        // Full time: `Jan 2 03:04:05 2024`
        if let Some((y, e)) = word(s, k).and_then(|(y, e)| Some((y.parse::<i64>().ok().filter(|y| sec.is_some() && (1970..2200).contains(y))?, e))) {
            return Some((stamp(y, m, d, h, mi, sec.unwrap_or(0))?, 1, e));
        }
        let (y, ..) = civil(now);
        // No year: the last such day, with a day of slack for time zones.
        let t = match stamp(y, m, d, h, mi, 0) {
            Some(t) if t <= now + 86_400 => t,
            _ => stamp(y - 1, m, d, h, mi, 0).or_else(|| stamp(y - 2, m, d, h, mi, 0)).or_else(|| stamp(y - 3, m, d, h, mi, 0))?,
        };
        return Some((t, 60, k));
    }
    let y = c.trim_end_matches('年').parse::<i64>().ok().filter(|y| (1900..=9999).contains(y))?;
    Some((stamp(y, m, d, 0, 0, 0)?, 86_400, k))
}

/// The name after one separating space, so that leading spaces survive.
fn rest(s: &str, from: usize) -> Option<&str> {
    let r = s.get(from..)?;
    let r = r.strip_prefix(' ').unwrap_or(r);
    (!r.is_empty()).then_some(r)
}

fn unix(line: &str, now: i64) -> Option<Entry> {
    let (mode, mut i) = word(line, 0)?;
    let kind = match mode.chars().next()? {
        '-' => FileKind::File,
        'd' => FileKind::Dir,
        'l' => FileKind::Link,
        'b' | 'c' | 'p' | 's' | 'D' => FileKind::Other,
        _ => return None,
    };
    // 10 characters, sometimes with `+`, `.` or `@` for extra access rules.
    if mode.len() < 10 || !mode.is_ascii() {
        return None;
    }
    let perms = parse_perms(&mode[1..10]);
    perms?;
    // Between the mode and the date: links, owner, group, size (some missing).
    let mut words: Vec<&str> = Vec::new();
    let (time, step, end) = loop {
        if !words.is_empty() {
            if let Some(d) = unix_date(line, i, now) {
                // The word before the date has to be the size (or `8, 1` for devices).
                if words.last().is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit())) {
                    break d;
                }
            }
        }
        let (w, j) = word(line, i)?;
        words.push(w);
        i = j;
        if words.len() > 12 {
            return None;
        }
    };
    let size = words.pop()?.parse().ok()?;
    if words.last().is_some_and(|w| w.ends_with(',')) {
        words.pop();
    }
    if words.first().is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit())) && words.len() != 2 || words.len() == 1 && words[0].parse::<u32>().is_ok() {
        words.remove(0);
    } else if words.len() == 2 && words[0].bytes().all(|b| b.is_ascii_digit()) && words[1].parse::<u32>().is_err() {
        // `1 owner size`: a link count and an owner, no group.
        words.remove(0);
    }
    let (owner, group) = match words.len() {
        0 => (String::new(), String::new()),
        1 => (words[0].to_string(), String::new()),
        n => (words[..n - 1].join(" "), words[n - 1].to_string()),
    };
    let mut name = rest(line, end)?.to_string();
    let mut link = None;
    if kind == FileKind::Link {
        if let Some((n, t)) = name.clone().split_once(" -> ") {
            name = n.to_string();
            link = Some(t.to_string());
        }
    }
    Some(Entry { hidden: name.starts_with('.'), name, kind, link, size: if kind == FileKind::File || kind == FileKind::Link { size } else { 0 }, mtime: Some(time), mtime_step: step, perms, owner, group, to_dir: false })
}

/// `01-02-24  03:04PM       <DIR>          folder` and variants with a
/// four-digit year, slashes or a 24-hour clock.
fn dos(line: &str) -> Option<Entry> {
    let (date, i) = word(line, 0)?;
    let (time, mut j) = word(line, i)?;
    let sep = if date.contains('-') { '-' } else { '/' };
    let n: Vec<u32> = date.split(sep).map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [a, b, c] = n[..] else { return None };
    let (y, m, d) = if a > 31 { (a, b, c) } else { (if c < 70 { 2000 + c } else if c < 100 { 1900 + c } else { c }, a, b) };
    // Day first, when it cannot be month first.
    let (m, d) = if m > 12 { (d, m) } else { (m, d) };
    let up = time.to_ascii_uppercase();
    let mut half = if up.ends_with("PM") { Some(true) } else if up.ends_with("AM") { Some(false) } else { None };
    let digits = up.trim_end_matches(['A', 'P', 'M']);
    if half.is_none() {
        if let Some((w, k)) = word(line, j) {
            match w.to_ascii_uppercase().as_str() {
                "AM" => (half, j) = (Some(false), k),
                "PM" => (half, j) = (Some(true), k),
                _ => {}
            }
        }
    }
    let (mut h, mi, _) = clock(digits)?;
    match half {
        Some(true) if h < 12 => h += 12,
        Some(false) if h == 12 => h = 0,
        _ => {}
    }
    let (what, k) = word(line, j)?;
    let dir = what.eq_ignore_ascii_case("<DIR>") || what.eq_ignore_ascii_case("<JUNCTION>") || what.eq_ignore_ascii_case("<SYMLINKD>");
    let size = if dir { 0 } else { what.replace([',', '.'], "").parse().ok()? };
    // The name starts at a fixed column after <DIR>; one space after a size.
    let name = if dir { line.get(k..)?.trim_start_matches(' ') } else { rest(line, k)? };
    if name.is_empty() {
        return None;
    }
    Some(Entry { name: name.to_string(), kind: if dir { FileKind::Dir } else { FileKind::File }, size, mtime: stamp(y as i64, m, d, h, mi, 0), mtime_step: 60, hidden: name.starts_with('.'), ..Default::default() })
}

/// `+i8388621.29609,m824255902,/,\tdev`
fn eplf(line: &str) -> Option<Entry> {
    let (facts, name) = line.strip_prefix('+')?.split_once('\t')?;
    let mut e = Entry { name: name.to_string(), hidden: name.starts_with('.'), mtime_step: 1, ..Default::default() };
    for f in facts.split(',') {
        if f == "/" {
            e.kind = FileKind::Dir;
        } else if let Some(s) = f.strip_prefix('s') {
            e.size = s.parse().ok()?;
        } else if let Some(m) = f.strip_prefix('m') {
            e.mtime = m.parse().ok();
        } else if let Some(p) = f.strip_prefix("up") {
            e.perms = u32::from_str_radix(p, 8).ok();
        }
    }
    (!name.is_empty()).then_some(e)
}

/// `d [R----F--] supervisor 512 Jan 16 18:53 login`
fn netware(line: &str, now: i64) -> Option<Entry> {
    let (t, i) = word(line, 0)?;
    let (rights, mut i) = word(line, i)?;
    if !matches!(t, "d" | "-") || !rights.starts_with('[') {
        return None;
    }
    let (owner, j) = word(line, i)?;
    i = j;
    let (size, j) = word(line, i)?;
    let size: u64 = size.parse().ok()?;
    let (time, step, end) = unix_date(line, j, now)?;
    let name = rest(line, end)?.trim_start().to_string();
    let dir = t == "d";
    Some(Entry { kind: if dir { FileKind::Dir } else { FileKind::File }, size: if dir { 0 } else { size }, mtime: Some(time), mtime_step: step, owner: owner.into(), hidden: name.starts_with('.'), name, ..Default::default() })
}

/// One line of `LIST` output. `None` for headers (`total 12`), blank lines,
/// `.` and `..`, and anything unreadable.
pub fn list_line(line: &str, now: i64) -> Option<Entry> {
    let line = line.trim_end_matches(['\r', '\n']);
    let e = unix(line, now).or_else(|| dos(line)).or_else(|| eplf(line)).or_else(|| netware(line, now))?;
    (e.name != "." && e.name != "..").then_some(e)
}

/// A whole `LIST` reply: the entries, and how many lines could not be read.
pub fn list(text: &str, now: i64) -> (Vec<Entry>, usize) {
    let mut out = Vec::new();
    let mut bad = 0;
    for l in text.lines() {
        let t = l.trim();
        if t.is_empty() || t.to_ascii_lowercase().starts_with("total ") {
            continue;
        }
        match list_line(l, now) {
            Some(e) => out.push(e),
            None if unix(l, now).is_some() || dos(l).is_some() => {}
            None => bad += 1,
        }
    }
    (out, bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_766_500_000; // 2025-12-23

    fn one(l: &str) -> Entry {
        list_line(l, NOW).unwrap_or_else(|| panic!("not understood: {l}"))
    }

    #[test]
    fn mlsd_lines() {
        let e = mlsd("type=file;size=5368709120;modify=20240102030405.123;UNIX.mode=0644;UNIX.owner=1000;UNIX.ownername=web; my; file.txt").unwrap();
        assert_eq!((e.name.as_str(), e.size, e.perms, e.owner.as_str()), ("my; file.txt", 5_368_709_120, Some(0o644), "web"));
        assert_eq!(e.mtime, stamp(2024, 1, 2, 3, 4, 5));
        assert!(mlsd("Type=cdir;Modify=20240102030405; .").is_none());
        assert!(mlsd("type=pdir; ..").is_none());
        assert_eq!(mlsd("Type=dir; پەڕگە").unwrap().kind, FileKind::Dir);
        let l = mlsd("type=OS.unix=slink:/srv/data;size=9; data").unwrap();
        assert_eq!((l.kind, l.link.as_deref()), (FileKind::Link, Some("/srv/data")));
        assert_eq!(mlsd(" bare").unwrap().name, "bare");
        assert!(mlsd("garbage").is_none());
    }

    #[test]
    fn unix_lines() {
        let e = one("-rw-r--r--   1 deploy   www-data   3870 Dec 18 09:10 nginx.conf");
        assert_eq!((e.name.as_str(), e.size, e.owner.as_str(), e.group.as_str(), e.perms), ("nginx.conf", 3870, "deploy", "www-data", Some(0o644)));
        assert_eq!((e.mtime, e.mtime_step), (stamp(2025, 12, 18, 9, 10, 0), 60));
        // A date later in the year than today was last year.
        assert_eq!(one("-rw-r--r-- 1 a b 1 Dec 30 09:10 x").mtime, stamp(2024, 12, 30, 9, 10, 0));
        // Feb 29 without a year is the last leap year.
        assert_eq!(one("-rw-r--r-- 1 a b 1 Feb 29 09:10 x").mtime, stamp(2024, 2, 29, 9, 10, 0));
        assert_eq!(one("-rw-r--r-- 1 a b 1 Feb  9  2019 x").mtime, stamp(2019, 2, 9, 0, 0, 0));
        assert_eq!(one("-rw-rw-r--+ 1 a b 5368709120 Feb  9  2019  two  spaces ").name, " two  spaces ");
        let l = one("lrwxrwxrwx 1 root root 11 Jan 01  2020 www -> /srv/a -> b");
        assert_eq!((l.name.as_str(), l.link.as_deref(), l.kind), ("www", Some("/srv/a -> b"), FileKind::Link));
        // No group; numeric ids; no link count.
        let e = one("-rw-r--r--   1 ftp       1234 Jan 01  2020 no group");
        assert_eq!((e.owner.as_str(), e.size, e.name.as_str()), ("ftp", 1234, "no group"));
        let e = one("drwxr-xr-x 2 1000 1000 4096 Jan 01  2020 ids");
        assert_eq!((e.owner.as_str(), e.group.as_str(), e.kind), ("1000", "1000", FileKind::Dir));
        // An owner with a space, and a name that looks like a date.
        let e = one("-rwx------ 1 Domain Users staff 77 Mar  3 2021 Apr 12 10:30 notes");
        assert_eq!((e.owner.as_str(), e.group.as_str(), e.name.as_str()), ("Domain Users", "staff", "Apr 12 10:30 notes"));
        // ISO and full dates, day before month, other languages.
        assert_eq!(one("-rw-r--r-- 1 a b 9 2024-01-02 03:04 iso").mtime, stamp(2024, 1, 2, 3, 4, 0));
        assert_eq!(one("-rw-r--r-- 1 a b 9 2024-01-02 03:04:05.000000000 +0300 full").mtime, stamp(2024, 1, 2, 0, 4, 5));
        assert_eq!(one("-rw-r--r-- 1 a b 9 2 Jan 2020 x").mtime, stamp(2020, 1, 2, 0, 0, 0));
        assert_eq!(one("-rw-r--r-- 1 a b 9 Mär  2 2020 x").mtime, stamp(2020, 3, 2, 0, 0, 0));
        assert_eq!(one("-rw-r--r-- 1 a b 9 1月  2 2020 x").mtime, stamp(2020, 1, 2, 0, 0, 0));
        assert_eq!(one("crw-rw---- 1 root tty 4, 64 Jan 01 2020 ttyS0").kind, FileKind::Other);
        assert_eq!(one("drwxr-xr-x 5 a b 4096 Dec 18 09:10 کوردی").name, "کوردی");
        assert_eq!(one("-rwsr-xr-t 1 a b 1 Jan 01 2020 s").perms, Some(0o5755));
    }

    #[test]
    fn windows_lines() {
        let d = one("01-02-24  03:04PM       <DIR>          Program Files");
        assert_eq!((d.name.as_str(), d.kind, d.mtime), ("Program Files", FileKind::Dir, stamp(2024, 1, 2, 15, 4, 0)));
        let f = one("12-31-1999  12:05AM            5368709120 big file.iso");
        assert_eq!((f.name.as_str(), f.size, f.mtime), ("big file.iso", 5_368_709_120, stamp(1999, 12, 31, 0, 5, 0)));
        assert_eq!(one("2024-01-02  15:04    1,234 a.txt").size, 1234);
        assert_eq!(one("25/12/2023  15:04    7 a.txt").mtime, stamp(2023, 12, 25, 15, 4, 0));
        assert_eq!(one("01/02/2024  03:04 PM    7 a.txt").mtime, stamp(2024, 1, 2, 15, 4, 0));
    }

    #[test]
    fn other_systems() {
        let e = one("+i8388621.29609,m824255902,/,\tdev");
        assert_eq!((e.kind, e.mtime), (FileKind::Dir, Some(824_255_902)));
        assert_eq!(one("+m825718503,r,s280,\tdjb.html").size, 280);
        assert_eq!(one("d [R----F--] supervisor            512       Jan 16 18:53    login").name, "login");
    }

    #[test]
    fn whole_listing_and_garbage() {
        let (l, bad) = list("total 12\r\ndrwxr-xr-x 2 a b 4096 Jan 01 2020 .\r\ndrwxr-xr-x 2 a b 4096 Jan 01 2020 ..\r\n-rw-r--r-- 1 a b 1 Jan 01 2020 a\r\n\r\nwhat is this\r\n", NOW);
        assert_eq!((l.len(), bad), (1, 1));
        // Never panics on odd input.
        for s in ["", " ", "-", "d", "-rw-r--r--", "-rw-r--r-- 1", "drwxr-xr-x 1 a b 99999999999999999999999 Jan 01 2020 x", "+", "+\t", "99-99-99 99:99 <DIR> x", "-rw-r--r-- 1 a b 1 Jan 99 2020 x", "ｄrwxr-xr-x 1 a b 1 Jan 1 2020 x", "-rw-r--ü-- 1 a b 1 Jan 1 2020 x", "01-02-24  03:04PM", "l 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15"] {
            let _ = list_line(s, NOW);
            let _ = mlsd(s);
        }
    }
}
