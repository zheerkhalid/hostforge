//! Remote paths (always `/`), and turning names from a server into names that
//! are safe on this PC.

use std::path::{Path, PathBuf};

pub use crate::sftp::{join, parent, safe_name};

/// The last part of a remote path.
pub fn name_of(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// Cleans a typed path: relative to `base`, `.` and `..` resolved, one slash
/// between parts. `~` alone means the sign-in folder and is left to the caller.
pub fn resolve(base: &str, typed: &str) -> String {
    let typed = typed.trim().replace('\\', "/");
    let full = if typed.starts_with('/') { typed } else { join(base, &typed) };
    normalize(&full)
}

pub fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Whether `path` is `folder` or lies inside it.
pub fn is_inside(folder: &str, path: &str) -> bool {
    let f = folder.trim_end_matches('/');
    path == f || path.trim_end_matches('/') == f || path.starts_with(&format!("{f}/"))
}

/// A name the server may be asked to create: no slashes, no control characters.
pub fn valid_remote_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.chars().any(|c| c == '/' || c.is_control())
}

/// Names a listing may show at all. A name with a slash or a line break cannot
/// be a real entry of one folder, so it is never used to build a path.
pub fn listable(name: &str) -> bool {
    valid_remote_name(name) || (name.len() > 255 && !name.chars().any(|c| c == '/' || c.is_control()))
}

/// Joins a name from a server to a local folder. `None` when Windows would
/// read the name as something else (another folder, a device, a drive…).
pub fn local_child(folder: &Path, name: &str) -> Option<PathBuf> {
    safe_name(name).then(|| folder.join(name))
}

/// Paths longer than 260 characters work with the `\\?\` prefix.
pub fn long(p: &Path) -> PathBuf {
    let s = p.as_os_str().to_string_lossy();
    if s.len() < 240 || s.starts_with("\\\\?\\") || !p.is_absolute() {
        return p.to_path_buf();
    }
    let s = s.replace('/', "\\");
    match s.strip_prefix("\\\\") {
        Some(rest) => PathBuf::from(format!("\\\\?\\UNC\\{rest}")),
        None => PathBuf::from(format!("\\\\?\\{s}")),
    }
}

/// The name of an unfinished copy of `name`, next to it.
pub fn partial_name(name: &str) -> String {
    // Room for the suffix within the usual 255-byte limit.
    let mut n = name.to_string();
    while n.len() > 240 {
        n.pop();
    }
    format!("{n}{PART}")
}

pub const PART: &str = ".hfpart";

/// `report.pdf` → `report (2).pdf`, the first that `taken` says is free.
pub fn free_name(name: &str, mut taken: impl FnMut(&str) -> bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    (2..100_000).map(|i| format!("{stem} ({i}){ext}")).find(|n| !taken(n)).unwrap_or_else(|| format!("{stem} ({}){ext}", crate::model::new_id()))
}

/// Matches `*` and `?` without regard to case.
pub fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    // Iterative, so that a long pattern cannot take exponential time.
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < t.len() {
        if i < p.len() && (p[i] == '?' || p[i] == t[j]) && p[i] != '*' {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// Exclude masks: `*.tmp; node_modules/; .git`. A mask ending in `/` matches
/// folders only; one with a `/` inside matches the path from the top.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Masks(Vec<(String, bool, bool)>);

impl Masks {
    pub fn parse(text: &str) -> Masks {
        Masks(
            text.split([';', ',', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let s = s.replace('\\', "/");
                    let dir = s.ends_with('/');
                    let s = s.trim_end_matches('/').to_string();
                    let whole = s.contains('/');
                    (s.trim_start_matches('/').to_string(), dir, whole)
                })
                .filter(|m| !m.0.is_empty())
                .collect(),
        )
    }
    /// `rel` uses `/` and starts below the compared folder.
    pub fn excludes(&self, rel: &str, is_dir: bool) -> bool {
        let name = name_of(rel);
        self.0.iter().any(|(m, dir, whole)| (!dir || is_dir) && glob(m, if *whole { rel } else { name }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_paths() {
        assert_eq!(resolve("/srv/www", "logs"), "/srv/www/logs");
        assert_eq!(resolve("/srv/www", "../db/./x//y"), "/srv/db/x/y");
        assert_eq!(resolve("/srv", "/etc/"), "/etc");
        assert_eq!(resolve("/", "../../.."), "/");
        assert!(is_inside("/srv/a", "/srv/a/b"));
        assert!(is_inside("/", "/x"));
        assert!(!is_inside("/srv/a", "/srv/ab"));
    }

    #[test]
    fn server_names_never_leave_the_folder() {
        let d = Path::new("C:\\dl");
        for bad in ["..", "a/b", "a\\b", "C:evil", "\\\\srv\\share", "NUL", "com1.txt", "x.", "x ", "a:b", "", "a\0b"] {
            assert_eq!(local_child(d, bad), None, "{bad:?}");
        }
        for good in ["ڕاپۆرت.docx", "تقرير.pdf", "日本", "a b.txt"] {
            assert_eq!(local_child(d, good), Some(d.join(good)));
        }
        assert!(!listable("a/b") && !listable("..") && !listable("a\nb"));
        assert!(listable("CON"), "fine on the server");
    }

    #[test]
    fn free_names_and_long_paths() {
        assert_eq!(free_name("a.tar.gz", |n| n == "a.tar (2).gz"), "a.tar (3).gz");
        assert_eq!(free_name(".env", |_| false), ".env (2)");
        assert!(partial_name(&"ü".repeat(127)).len() <= 255);
        let l = long(Path::new(&format!("C:\\{}", "x\\".repeat(200))));
        assert!(l.to_string_lossy().starts_with("\\\\?\\C:\\x"));
        assert_eq!(long(Path::new("C:\\a")), Path::new("C:\\a"));
    }

    #[test]
    fn masks() {
        let m = Masks::parse("*.TMP; node_modules/ ;build/out, .git");
        assert!(m.excludes("a/b.tmp", false));
        assert!(m.excludes("web/node_modules", true));
        assert!(!m.excludes("web/node_modules", false));
        assert!(m.excludes("build/out", true) && !m.excludes("x/build/out", true));
        assert!(m.excludes(".git", true));
        assert!(!Masks::parse(" ; ").excludes("a", false));
        assert!(glob("*a*b*c", "xxaxxbxxc") && !glob("a?c", "ac"));
        assert!(!glob(&"*a".repeat(40), &"a".repeat(39)));
    }
}
