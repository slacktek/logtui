//! Saved sources live in a plain text file next to the binary: one path per
//! line, `#` for comments.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const HEADER: &str = "\
# logtui saved sources. One log file path per line.
# logtui rewrites this file when you add or remove a saved source.
# Comments are not kept.
";

/// `logtui.conf` in the directory of the binary.
pub fn default_path() -> PathBuf {
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    dir.join("logtui.conf")
}

/// Absolute path without resolving symlinks. A link like current.log can point
/// somewhere else tomorrow, so we keep the path as given.
pub fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// What we compare to spot duplicates: the canonical path when the file exists,
/// so two paths to the same file get the same key.
pub fn path_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn expand_home(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

pub struct Config {
    path: Option<PathBuf>,
    files: Vec<PathBuf>,
    dirty: bool,
    /// Set when the file exists but couldn't be read. We never write in that case,
    /// because that would wipe the user's list.
    locked: bool,
}

impl Config {
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Config {
            path: None,
            files: Vec::new(),
            dirty: false,
            locked: false,
        }
    }

    /// A missing file is fine and gives an empty list.
    ///
    /// Reading is forgiving: invalid UTF-8 is replaced, a BOM is skipped, CRLF
    /// works, and relative paths are relative to the config file's directory.
    /// If the file exists but can't be read, we return a warning and lock saving
    /// (see `locked`).
    pub fn load(path: PathBuf) -> (Self, Option<String>) {
        let mut config = Config {
            path: Some(path.clone()),
            files: Vec::new(),
            dirty: false,
            locked: false,
        };
        match fs::read(&path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let text = text.trim_start_matches('\u{feff}');
                let base = absolute(&path)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                for line in text.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    let entry = expand_home(line);
                    let entry = if entry.is_relative() {
                        base.join(entry)
                    } else {
                        entry
                    };
                    config.insert(absolute(&entry));
                }
                config.dirty = false;
                (config, None)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (config, None),
            Err(e) => {
                config.locked = true;
                let warning = format!(
                    "Could not read {}: {e}. logtui will not change this file.",
                    path.display()
                );
                (config, Some(warning))
            }
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn insert(&mut self, path: PathBuf) -> bool {
        let key = path_key(&path);
        if self.files.iter().any(|f| path_key(f) == key) {
            return false;
        }
        self.files.push(path);
        self.dirty = true;
        true
    }

    /// False if the file was already listed.
    pub fn add(&mut self, path: PathBuf) -> bool {
        self.insert(absolute(&path))
    }

    /// False if the file wasn't listed.
    pub fn remove(&mut self, path: &Path) -> bool {
        let key = path_key(&absolute(path));
        let before = self.files.len();
        self.files.retain(|f| path_key(f) != key);
        let changed = self.files.len() != before;
        self.dirty |= changed;
        changed
    }

    /// Writes a temp file next to the real one and renames it, so a crash can't
    /// leave a half-written config.
    pub fn save(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            self.dirty = false;
            return Ok(());
        };
        if self.locked {
            return Err(io::Error::other(
                "the file could not be read, so logtui does not overwrite it",
            ));
        }
        let mut text = String::from(HEADER);
        for file in &self.files {
            if let Some(s) = file.to_str() {
                text.push_str(s);
                text.push('\n');
            }
        }
        let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(".tmp");
        let tmp = path.with_file_name(tmp_name);
        fs::write(&tmp, text)?;
        fs::rename(&tmp, path)?;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_path_is_next_to_the_binary() {
        let p = default_path();
        assert_eq!(p.file_name().unwrap(), "logtui.conf");
        let exe = std::env::current_exe().unwrap();
        assert_eq!(p.parent(), exe.parent());
    }

    #[test]
    fn load_ignores_comments_blank_lines_and_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("logtui.conf");
        fs::write(
            &p,
            "# c\n\n/var/log/a.log\n  /var/log/b.log  \n/var/log/a.log\n",
        )
        .unwrap();
        let (c, warn) = Config::load(p);
        assert!(warn.is_none());
        assert_eq!(
            c.files(),
            [
                PathBuf::from("/var/log/a.log"),
                PathBuf::from("/var/log/b.log")
            ]
        );
        assert!(!c.is_dirty());
    }

    #[test]
    fn load_accepts_bytes_that_are_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("logtui.conf");
        let mut bytes = b"# caf\xe9 comment\n/var/log/a.log\n".to_vec();
        bytes.extend_from_slice(b"/var/log/caf\xc3\xa9.log\n");
        fs::write(&p, bytes).unwrap();
        let (c, warn) = Config::load(p);
        assert!(warn.is_none());
        assert_eq!(
            c.files(),
            [
                PathBuf::from("/var/log/a.log"),
                PathBuf::from("/var/log/café.log")
            ]
        );
    }

    #[test]
    fn load_ignores_a_byte_order_mark_and_accepts_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("logtui.conf");
        fs::write(&p, b"\xef\xbb\xbf/var/log/a.log\r\n/var/log/b.log\r\n").unwrap();
        let (c, _) = Config::load(p);
        assert_eq!(
            c.files(),
            [
                PathBuf::from("/var/log/a.log"),
                PathBuf::from("/var/log/b.log")
            ]
        );
    }

    #[test]
    fn relative_paths_are_relative_to_the_config_directory() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("logtui.conf");
        fs::write(&p, "app.log\nsub/db.log\n").unwrap();
        let (c, _) = Config::load(p);
        assert_eq!(
            c.files(),
            [dir.path().join("app.log"), dir.path().join("sub/db.log")]
        );
    }

    #[test]
    fn unreadable_config_is_never_overwritten() {
        // a directory at that path: the read fails, but not with "not found"
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("logtui.conf");
        fs::create_dir(&p).unwrap();
        let (mut c, warn) = Config::load(p.clone());
        let warn = warn.expect("a read error gives a warning");
        assert!(warn.contains("will not change"), "{warn}");
        c.add("/var/log/a.log".into());
        let err = c.save().unwrap_err();
        assert!(err.to_string().contains("does not overwrite"), "{err}");
        assert!(p.is_dir());
    }

    #[test]
    fn missing_file_gives_empty_config_without_warning() {
        let dir = tempfile::tempdir().unwrap();
        let (c, warn) = Config::load(dir.path().join("none.conf"));
        assert!(warn.is_none());
        assert!(c.files().is_empty());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("logtui.conf");
        let (mut c, _) = Config::load(p.clone());
        assert!(c.add("/var/log/x.log".into()));
        assert!(c.is_dirty());
        c.save().unwrap();
        assert!(!c.is_dirty());
        assert!(!dir.path().join("logtui.conf.tmp").exists());
        let (c2, _) = Config::load(p);
        assert_eq!(c2.files(), [PathBuf::from("/var/log/x.log")]);
    }

    #[test]
    fn add_does_not_double_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.log");
        fs::write(&file, "x\n").unwrap();
        let (mut c, _) = Config::load(dir.path().join("c.conf"));
        assert!(c.add(file.clone()));
        assert!(!c.add(file.clone()));
        assert!(!c.add(dir.path().join("./a.log")));
        #[cfg(unix)]
        {
            let link = dir.path().join("link.log");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(!c.add(link));
        }
        assert_eq!(c.files().len(), 1);
    }

    #[test]
    fn remove_deletes_the_entry() {
        let (mut c, _) = Config::load(PathBuf::from("/nonexistent-dir/x.conf"));
        c.add("/var/log/a.log".into());
        c.add("/var/log/b.log".into());
        assert!(c.remove(Path::new("/var/log/a.log")));
        assert!(!c.remove(Path::new("/var/log/a.log")));
        assert_eq!(c.files(), [PathBuf::from("/var/log/b.log")]);
    }

    #[test]
    fn in_memory_config_does_not_write() {
        let mut c = Config::in_memory();
        c.add("/var/log/a.log".into());
        assert!(c.save().is_ok());
        assert!(!c.is_dirty());
    }

    #[test]
    fn save_reports_an_error_when_the_directory_is_missing() {
        let (mut c, _) = Config::load(PathBuf::from("/nonexistent-dir/x.conf"));
        c.add("/var/log/a.log".into());
        assert!(c.save().is_err());
        assert!(c.is_dirty());
    }

    #[test]
    fn expand_home_replaces_tilde() {
        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(expand_home("~/x.log"), PathBuf::from(home).join("x.log"));
        }
        assert_eq!(expand_home("/a/b"), PathBuf::from("/a/b"));
    }
}
