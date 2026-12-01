//! State of the file browser: one directory's entries and a cursor. It knows
//! nothing about sources or the config. The app decides what a check mark means.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BKind {
    /// the `..` row
    Parent,
    Dir,
    File,
}

#[derive(Clone, Debug)]
pub struct BEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: BKind,
    pub size: u64,
    /// false if we can't read it
    pub readable: bool,
}

pub struct Browser {
    pub dir: PathBuf,
    entries: Vec<BEntry>,
    /// index into `visible()`, not into `entries`
    pub cursor: usize,
    /// first row on screen (index into `visible()`)
    pub offset: usize,
    /// set by the ui on every draw
    pub view_height: usize,
    pub show_hidden: bool,
    /// substring match on names, ignoring case
    pub filter: String,
    pub editing_filter: bool,
    /// for example a directory we can't open
    pub error: Option<String>,
}

/// `..` first, then directories, then files, each group sorted by name ignoring
/// case. Symlinks are followed. Broken links, sockets, pipes and devices are left out.
fn read_entries(dir: &Path) -> io::Result<Vec<BEntry>> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)?.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            dirs.push(BEntry {
                name,
                path,
                kind: BKind::Dir,
                size: 0,
                readable: true,
            });
        } else if meta.is_file() {
            let readable = File::open(&path).is_ok();
            files.push(BEntry {
                name,
                path,
                kind: BKind::File,
                size: meta.len(),
                readable,
            });
        }
    }
    let key = |e: &BEntry| (e.name.to_lowercase(), e.name.clone());
    dirs.sort_by_key(key);
    files.sort_by_key(key);

    let mut out = Vec::with_capacity(dirs.len() + files.len() + 1);
    if let Some(parent) = dir.parent() {
        out.push(BEntry {
            name: "..".into(),
            path: parent.to_path_buf(),
            kind: BKind::Parent,
            size: 0,
            readable: true,
        });
    }
    out.extend(dirs);
    out.extend(files);
    Ok(out)
}

impl Browser {
    fn new(dir: PathBuf, entries: Vec<BEntry>, error: Option<String>) -> Self {
        Browser {
            dir,
            entries,
            cursor: 0,
            offset: 0,
            view_height: 10,
            show_hidden: false,
            filter: String::new(),
            editing_filter: false,
            error,
        }
    }

    /// Falls back to the nearest parent we can read if `dir` can't be opened.
    pub fn open(dir: PathBuf) -> Self {
        let mut dir = dir;
        loop {
            match read_entries(&dir) {
                Ok(entries) => return Browser::new(dir, entries, None),
                Err(e) => match dir.parent() {
                    Some(parent) => dir = parent.to_path_buf(),
                    None => return Browser::new(dir, Vec::new(), Some(e.to_string())),
                },
            }
        }
    }

    /// Entries after the name filter and the hidden-file switch.
    pub fn visible(&self) -> Vec<&BEntry> {
        let needle = self.filter.to_lowercase();
        self.entries
            .iter()
            .filter(|e| match e.kind {
                BKind::Parent => true,
                _ => {
                    (self.show_hidden || !e.name.starts_with('.'))
                        && (needle.is_empty() || e.name.to_lowercase().contains(&needle))
                }
            })
            .collect()
    }

    pub fn selected(&self) -> Option<&BEntry> {
        self.visible().get(self.cursor).copied()
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let n = self.visible().len();
        if n == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = (self.cursor as isize + delta).clamp(0, n as isize - 1) as usize;
    }

    pub fn jump_to_end(&mut self) {
        self.cursor = self.visible().len().saturating_sub(1);
    }

    /// Scrolls just enough to keep the cursor in view.
    pub fn ensure_visible(&mut self) {
        let height = self.view_height.max(1);
        let n = self.visible().len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        self.offset = self.offset.min(n.saturating_sub(1));
    }

    /// Jumps to the first match after the filter text changes.
    pub fn filter_changed(&mut self) {
        self.cursor = if self.filter.is_empty() {
            0
        } else {
            self.visible()
                .iter()
                .position(|e| e.kind != BKind::Parent)
                .unwrap_or(0)
        };
        self.offset = 0;
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.move_cursor(0);
    }

    /// On failure we stay where we are and set `error`.
    pub fn go_to(&mut self, dir: PathBuf, select: Option<&str>) {
        match read_entries(&dir) {
            Ok(entries) => {
                self.dir = dir;
                self.entries = entries;
                self.filter.clear();
                self.editing_filter = false;
                self.error = None;
                self.cursor = 0;
                self.offset = 0;
                if let Some(name) = select
                    && let Some(i) = self.visible().iter().position(|e| e.name == name)
                {
                    self.cursor = i;
                }
            }
            Err(e) => self.error = Some(format!("{}: {e}", dir.display())),
        }
    }

    /// Goes up and puts the cursor on the directory we just left.
    pub fn parent(&mut self) {
        if let Some(parent) = self.dir.parent() {
            let left = self
                .dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            self.go_to(parent.to_path_buf(), left.as_deref());
        }
    }

    /// Opens the directory under the cursor. False means it was a file.
    pub fn enter(&mut self) -> bool {
        let Some(entry) = self.selected().cloned() else {
            return false;
        };
        match entry.kind {
            BKind::Dir => {
                self.go_to(entry.path, None);
                true
            }
            BKind::Parent => {
                self.parent();
                true
            }
            BKind::File => false,
        }
    }

    /// Re-reads the directory, keeping the cursor on the same name if it's still there.
    pub fn reload(&mut self) {
        let name = self.selected().map(|e| e.name.clone());
        match read_entries(&self.dir) {
            Ok(entries) => {
                self.entries = entries;
                self.error = None;
                self.cursor = 0;
                if let Some(name) = name
                    && let Some(i) = self.visible().iter().position(|e| e.name == name)
                {
                    self.cursor = i;
                }
            }
            Err(e) => self.error = Some(format!("{}: {e}", self.dir.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        fs::create_dir(r.join("Sub")).unwrap();
        fs::create_dir(r.join("alpha")).unwrap();
        fs::write(r.join("a.log"), "12345").unwrap();
        fs::write(r.join("B.log"), "x").unwrap();
        fs::write(r.join(".hidden.log"), "x").unwrap();
        fs::write(r.join("Sub/c.log"), "x").unwrap();
        d
    }

    fn names(b: &Browser) -> Vec<String> {
        b.visible().iter().map(|e| e.name.clone()).collect()
    }

    #[test]
    fn lists_parent_then_directories_then_files_ignoring_case() {
        let d = sample();
        let b = Browser::open(d.path().to_path_buf());
        assert_eq!(names(&b), ["..", "alpha", "Sub", "a.log", "B.log"]);
        let a = b.visible()[3];
        assert_eq!((a.kind, a.size, a.readable), (BKind::File, 5, true));
    }

    #[test]
    fn hidden_files_are_shown_on_request() {
        let d = sample();
        let mut b = Browser::open(d.path().to_path_buf());
        b.toggle_hidden();
        assert!(names(&b).contains(&".hidden.log".to_string()));
        b.toggle_hidden();
        assert!(!names(&b).contains(&".hidden.log".to_string()));
    }

    #[test]
    fn filter_matches_part_of_a_name_and_keeps_the_parent_entry() {
        let d = sample();
        let mut b = Browser::open(d.path().to_path_buf());
        b.filter = "LOG".into();
        b.filter_changed();
        assert_eq!(names(&b), ["..", "a.log", "B.log"]);
        assert_eq!(b.selected().unwrap().name, "a.log");
        b.filter.clear();
        b.filter_changed();
        assert_eq!(b.cursor, 0);
    }

    #[test]
    fn enter_opens_directories_and_not_files() {
        let d = sample();
        let mut b = Browser::open(d.path().to_path_buf());
        b.move_cursor(2); // Sub
        assert_eq!(b.selected().unwrap().name, "Sub");
        assert!(b.enter());
        assert_eq!(b.dir, d.path().join("Sub"));
        assert_eq!(names(&b), ["..", "c.log"]);
        b.move_cursor(1);
        assert!(!b.enter());
        assert_eq!(b.dir, d.path().join("Sub"));
    }

    #[test]
    fn parent_puts_the_cursor_on_the_directory_that_we_left() {
        let d = sample();
        let mut b = Browser::open(d.path().join("Sub"));
        b.parent();
        assert_eq!(b.dir, d.path());
        assert_eq!(b.selected().unwrap().name, "Sub");
        // same through the `..` row
        b.enter();
        b.move_cursor(0);
        assert!(b.enter());
        assert_eq!(b.selected().unwrap().name, "Sub");
    }

    #[test]
    fn going_to_a_bad_directory_keeps_the_old_one_and_sets_an_error() {
        let d = sample();
        let mut b = Browser::open(d.path().to_path_buf());
        b.go_to(d.path().join("missing"), None);
        assert_eq!(b.dir, d.path());
        assert!(b.error.is_some());
        b.go_to(d.path().join("Sub"), None);
        assert!(b.error.is_none());
    }

    #[test]
    fn open_falls_back_to_the_nearest_readable_parent() {
        let d = sample();
        let b = Browser::open(d.path().join("missing/deeper"));
        assert_eq!(b.dir, d.path());
    }

    #[test]
    fn reload_shows_new_files_and_keeps_the_cursor_on_the_name() {
        let d = sample();
        let mut b = Browser::open(d.path().to_path_buf());
        b.move_cursor(3); // a.log
        fs::write(d.path().join("0first.log"), "x").unwrap();
        b.reload();
        assert!(names(&b).contains(&"0first.log".to_string()));
        assert_eq!(b.selected().unwrap().name, "a.log");
    }

    #[test]
    fn scroll_offset_follows_the_cursor() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..30 {
            fs::write(d.path().join(format!("f{i:02}.log")), "x").unwrap();
        }
        let mut b = Browser::open(d.path().to_path_buf());
        b.view_height = 5;
        b.move_cursor(10);
        b.ensure_visible();
        assert_eq!(b.offset, 6);
        b.move_cursor(-9);
        b.ensure_visible();
        assert_eq!(b.offset, 1);
        b.jump_to_end();
        b.ensure_visible();
        assert_eq!(b.cursor, 30); // 30 files plus `..`
        assert_eq!(b.offset, 26);
    }

    #[test]
    fn symbolic_links_to_files_are_listed_and_broken_links_are_skipped() {
        #[cfg(unix)]
        {
            let d = sample();
            std::os::unix::fs::symlink(d.path().join("a.log"), d.path().join("link.log")).unwrap();
            std::os::unix::fs::symlink(d.path().join("none"), d.path().join("broken.log")).unwrap();
            let b = Browser::open(d.path().to_path_buf());
            let n = names(&b);
            assert!(n.contains(&"link.log".to_string()));
            assert!(!n.contains(&"broken.log".to_string()));
        }
    }
}
