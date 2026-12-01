//! Looks for log files under /var/log, up to 4 levels deep.
//!
//! Keeps readable regular text files. Skips:
//! - rotated and compressed copies (`syslog.1`, `app.log.gz`, `auth.log-20260101`)
//! - binary files (`wtmp`, `btmp`, `lastlog`, anything with a NUL in the first 4 KiB)
//! - the `journal`, `private` and `sa` directories, hidden names, README files
//! - empty files, unless the name is a well-known log name

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;

// every source costs a thread, and /var/log can hold thousands of files
// (container logs, for example), so stop at some point
pub const MAX_FILES: usize = 300;
const MAX_DEPTH: usize = 4;
const SNIFF_BYTES: usize = 4096;

static ROTATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\.(gz|xz|bz2|zst|lz4|zip|old|bak|orig|tmp|swp)|\.\d+|-\d{6,8}|~)$")
        .expect("rotated-name regex is valid")
});

const SKIP_DIRS: &[&str] = &["journal", "private", "sa"];
const BINARY_NAMES: &[&str] = &["wtmp", "btmp", "utmp", "lastlog", "faillog", "tallylog"];
const KNOWN_NAMES: &[&str] = &[
    "syslog", "messages", "auth", "authlog", "kern", "daemon", "cron", "secure", "maillog", "mail",
    "dmesg", "debug", "user", "boot",
];

#[derive(Debug, Default)]
pub struct Discovery {
    pub files: Vec<PathBuf>,
    /// Files that looked like logs but couldn't be opened.
    pub unreadable: usize,
    /// The scan hit `MAX_FILES` and stopped early.
    pub truncated: bool,
}

fn is_excluded_name(name: &str) -> bool {
    name.starts_with('.')
        || BINARY_NAMES.contains(&name)
        || name.to_ascii_lowercase().starts_with("readme")
        || ROTATED.is_match(name)
}

fn is_known_log_name(name: &str) -> bool {
    name.ends_with(".log") || KNOWN_NAMES.contains(&name)
}

enum Kind {
    Dir,
    File,
    Other,
}

/// The order is stable: sorted by name, files before subdirectories.
pub fn discover(roots: &[PathBuf]) -> Discovery {
    let mut out = Discovery::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().rev().map(|r| (r.clone(), 0)).collect();

    while let Some((dir, depth)) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();

        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let kind = if file_type.is_dir() {
                Kind::Dir
            } else if file_type.is_file() {
                Kind::File
            } else if file_type.is_symlink() {
                // links to files are fine; links to directories could loop, so skip them
                match fs::metadata(&path) {
                    Ok(m) if m.is_file() => Kind::File,
                    _ => Kind::Other,
                }
            } else {
                Kind::Other
            };

            match kind {
                Kind::Dir => {
                    if depth < MAX_DEPTH && !SKIP_DIRS.contains(&name.as_str()) {
                        subdirs.push((path, depth + 1));
                    }
                }
                Kind::File => {
                    if is_excluded_name(&name) {
                        continue;
                    }
                    let opened = File::open(&path);
                    match opened {
                        Ok(mut file) => {
                            let mut buf = [0u8; SNIFF_BYTES];
                            let n = file.read(&mut buf).unwrap_or(0);
                            if buf[..n].contains(&0) {
                                continue;
                            }
                            if n == 0 && !is_known_log_name(&name) {
                                continue;
                            }
                            let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                            if seen.insert(key) {
                                if out.files.len() >= MAX_FILES {
                                    out.truncated = true;
                                    return out;
                                }
                                out.files.push(path);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                            out.unreadable += 1;
                        }
                        Err(_) => {}
                    }
                }
                Kind::Other => {}
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(d: &Discovery, root: &std::path::Path) -> Vec<String> {
        d.files
            .iter()
            .map(|p| {
                // forward slashes, so the expected values read the same on Windows
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    #[test]
    fn keeps_text_logs_and_skips_rotated_compressed_and_binary_files() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let text = "line\n";
        fs::write(r.join("syslog"), text).unwrap();
        fs::write(r.join("syslog.1"), text).unwrap();
        fs::write(r.join("syslog.2.gz"), [0x1f, 0x8b, 0, 0]).unwrap();
        fs::write(r.join("auth.log"), text).unwrap();
        fs::write(r.join("auth.log-20260101"), text).unwrap();
        fs::write(r.join("kern.log.old"), text).unwrap();
        fs::write(r.join("wtmp"), text).unwrap();
        fs::write(r.join("mystery"), [b'a', 0, b'b']).unwrap();
        fs::write(r.join("empty.log"), "").unwrap();
        fs::write(r.join("empty-unknown"), "").unwrap();
        fs::write(r.join(".hidden.log"), text).unwrap();
        fs::write(r.join("README"), text).unwrap();
        fs::create_dir(r.join("nginx")).unwrap();
        fs::write(r.join("nginx/error.log"), text).unwrap();
        fs::create_dir(r.join("journal")).unwrap();
        fs::write(r.join("journal/system.log"), text).unwrap();

        let d = discover(&[r.to_path_buf()]);
        assert_eq!(
            names(&d, r),
            ["auth.log", "empty.log", "syslog", "nginx/error.log"]
        );
        assert_eq!(d.unreadable, 0);
        assert!(!d.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn follows_file_links_once_and_skips_directory_links() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::write(r.join("real.log"), "x\n").unwrap();
        std::os::unix::fs::symlink(r.join("real.log"), r.join("alias.log")).unwrap();
        fs::create_dir(r.join("sub")).unwrap();
        fs::write(r.join("sub/in.log"), "x\n").unwrap();
        std::os::unix::fs::symlink(r.join("sub"), r.join("subalias")).unwrap();

        let d = discover(&[r.to_path_buf()]);
        let n = names(&d, r);
        assert_eq!(n.len(), 2, "{n:?}");
        assert!(n.contains(&"sub/in.log".to_string()));
        assert!(n.iter().any(|x| x == "alias.log" || x == "real.log"));
    }

    #[test]
    fn respects_the_depth_limit() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let deep = r.join("a/b/c/d/e");
        fs::create_dir_all(&deep).unwrap();
        fs::write(r.join("a/b/c/d/ok.log"), "x\n").unwrap();
        fs::write(deep.join("too-deep.log"), "x\n").unwrap();
        let d = discover(&[r.to_path_buf()]);
        assert_eq!(names(&d, r), ["a/b/c/d/ok.log"]);
    }

    #[test]
    fn stops_at_the_file_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..(MAX_FILES + 5) {
            fs::write(dir.path().join(format!("f{i:04}.log")), "x\n").unwrap();
        }
        let d = discover(&[dir.path().to_path_buf()]);
        assert_eq!(d.files.len(), MAX_FILES);
        assert!(d.truncated);
    }

    #[test]
    fn missing_root_gives_empty_result() {
        let d = discover(&[PathBuf::from("/nonexistent-root-for-logtui")]);
        assert!(d.files.is_empty());
    }
}
