//! One thread per followed file. It polls every 100 ms and sends complete lines
//! to the UI.
//!
//! It deals with the usual log file surprises:
//! - the file doesn't exist yet: wait for it
//! - the file is truncated: start again from the top
//! - the file is rotated (renamed, then recreated): finish the old file, then
//!   read the new one
//! - the last line has no newline yet: hold it back until the newline arrives

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TailState {
    Waiting,
    Active,
    Error(String),
}

#[derive(Debug)]
pub enum TailEvent {
    Line { source: usize, text: String },
    State { source: usize, state: TailState },
}

const CHUNK: u64 = 64 * 1024;
const MAX_LINE_BYTES: usize = 1 << 20;
const MAX_BYTES_PER_POLL: usize = 8 << 20;
const POLL_INTERVAL: Duration = Duration::from_millis(100);

struct Disconnected;
type FileId = (u64, u64);

#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_meta: &fs::Metadata) -> Option<FileId> {
    None
}

/// Follows `path`: sends the last `initial_lines` lines first, then whatever gets
/// appended. Stops when the receiver is gone or `stop` is set.
pub fn spawn(
    source: usize,
    path: PathBuf,
    initial_lines: usize,
    tx: SyncSender<TailEvent>,
    stop: Arc<AtomicBool>,
) {
    thread::Builder::new()
        .name(format!("tail-{source}"))
        .spawn(move || Tailer::new(source, path, initial_lines, tx, stop).run())
        .expect("failed to start tail thread");
}

struct Tailer {
    source: usize,
    path: PathBuf,
    initial_lines: usize,
    tx: SyncSender<TailEvent>,
    stop: Arc<AtomicBool>,
    file: Option<File>,
    id: Option<FileId>,
    pos: u64,
    partial: Vec<u8>,
    state: Option<TailState>,
}

impl Tailer {
    fn new(
        source: usize,
        path: PathBuf,
        initial_lines: usize,
        tx: SyncSender<TailEvent>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Tailer {
            source,
            path,
            initial_lines,
            tx,
            stop,
            file: None,
            id: None,
            pos: 0,
            partial: Vec::new(),
            state: None,
        }
    }

    fn run(&mut self) {
        let mut startup = true;
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            match self.step(startup) {
                Ok(progressed) => {
                    startup = false;
                    if !progressed {
                        thread::sleep(POLL_INTERVAL);
                    }
                }
                Err(Disconnected) => return,
            }
        }
    }

    fn send(&self, ev: TailEvent) -> Result<(), Disconnected> {
        self.tx.send(ev).map_err(|_| Disconnected)
    }

    fn set_state(&mut self, state: TailState) -> Result<(), Disconnected> {
        if self.state.as_ref() == Some(&state) {
            return Ok(());
        }
        self.state = Some(state.clone());
        self.send(TailEvent::State {
            source: self.source,
            state,
        })
    }

    fn send_lines(&self, lines: Vec<String>) -> Result<(), Disconnected> {
        for text in lines {
            self.send(TailEvent::Line {
                source: self.source,
                text,
            })?;
        }
        Ok(())
    }

    /// One poll. True if it read something, so the caller can skip the sleep.
    fn step(&mut self, startup: bool) -> Result<bool, Disconnected> {
        let mut progressed = false;
        match fs::metadata(&self.path) {
            Ok(meta) => {
                if meta.is_dir() {
                    self.set_state(TailState::Error("is a directory".into()))?;
                    return Ok(false);
                }
                let id = file_id(&meta);
                let rotated = self.file.is_some() && id.is_some() && id != self.id;
                if rotated {
                    progressed |= self.drain()?;
                    self.file = None;
                }
                if self.file.is_none() {
                    match File::open(&self.path) {
                        Ok(mut f) => {
                            self.pos = 0;
                            self.partial.clear();
                            let mut lines = Vec::new();
                            let loaded = if startup {
                                self.load_initial(&mut f, &mut lines)
                            } else {
                                Ok(())
                            };
                            self.file = Some(f);
                            self.id = id;
                            self.send_lines(lines)?;
                            if let Err(e) = loaded {
                                self.set_state(TailState::Error(e.to_string()))?;
                                return Ok(true);
                            }
                            progressed = true;
                        }
                        Err(e) => {
                            self.set_state(TailState::Error(e.to_string()))?;
                            return Ok(progressed);
                        }
                    }
                }
                progressed |= self.drain()?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if self.file.is_some() {
                    self.drain()?;
                    self.file = None;
                    self.id = None;
                }
                self.set_state(TailState::Waiting)?;
            }
            Err(e) => self.set_state(TailState::Error(e.to_string()))?,
        }
        Ok(progressed)
    }

    fn drain(&mut self) -> Result<bool, Disconnected> {
        let Some(mut file) = self.file.take() else {
            return Ok(false);
        };
        let mut lines = Vec::new();
        let result = self.read_available(&mut file, &mut lines);
        self.file = Some(file);
        let progressed = !lines.is_empty();
        self.send_lines(lines)?;
        match result {
            Ok(()) => self.set_state(TailState::Active)?,
            Err(e) => self.set_state(TailState::Error(e.to_string()))?,
        }
        Ok(progressed)
    }

    fn read_available(&mut self, file: &mut File, out: &mut Vec<String>) -> io::Result<()> {
        let len = file.metadata()?.len();
        if len < self.pos {
            // shorter than our position, so it was truncated: start over
            self.pos = 0;
            self.partial.clear();
            file.seek(SeekFrom::Start(0))?;
        }
        let mut buf = vec![0u8; CHUNK as usize];
        let mut total = 0;
        while total < MAX_BYTES_PER_POLL {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n;
            self.pos += n as u64;
            self.feed(&buf[..n], out);
        }
        Ok(())
    }

    /// Cuts `bytes` into lines and keeps the unfinished tail for the next call.
    fn feed(&mut self, bytes: &[u8], out: &mut Vec<String>) {
        let mut rest = bytes;
        while let Some(i) = rest.iter().position(|&b| b == b'\n') {
            self.partial.extend_from_slice(&rest[..i]);
            out.push(self.take_partial());
            rest = &rest[i + 1..];
        }
        self.partial.extend_from_slice(rest);
        if self.partial.len() >= MAX_LINE_BYTES {
            out.push(self.take_partial());
        }
    }

    fn take_partial(&mut self) -> String {
        let s = decode_line(&self.partial);
        self.partial.clear();
        s
    }

    /// Reads the last `initial_lines` lines and leaves the position at the end of
    /// the file, so following carries on from there.
    fn load_initial(&mut self, file: &mut File, out: &mut Vec<String>) -> io::Result<()> {
        let len = file.metadata()?.len();
        self.pos = len;
        let want = self.initial_lines;
        if want == 0 || len == 0 {
            file.seek(SeekFrom::Start(len))?;
            return Ok(());
        }
        let mut start = len;
        let mut data: Vec<u8> = Vec::new();
        while start > 0 && data.iter().filter(|&&b| b == b'\n').count() <= want {
            let step = CHUNK.min(start);
            start -= step;
            file.seek(SeekFrom::Start(start))?;
            let mut chunk = vec![0u8; step as usize];
            file.read_exact(&mut chunk)?;
            chunk.extend_from_slice(&data);
            data = chunk;
        }
        let mut slice: &[u8] = &data;
        if start > 0 {
            // we started in the middle of the file, so the first line is probably cut off
            slice = match slice.iter().position(|&b| b == b'\n') {
                Some(i) => &slice[i + 1..],
                None => &[],
            };
        }
        let mut lines: Vec<String> = Vec::new();
        if let Some(i) = slice.iter().rposition(|&b| b == b'\n') {
            lines = slice[..i].split(|&b| b == b'\n').map(decode_line).collect();
            self.partial = slice[i + 1..].to_vec();
        } else {
            self.partial = slice.to_vec();
        }
        let skip = lines.len().saturating_sub(want);
        out.extend(lines.into_iter().skip(skip));
        file.seek(SeekFrom::Start(len))?;
        Ok(())
    }
}

fn decode_line(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    s.strip_suffix('\r').unwrap_or(&s).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc::{Receiver, sync_channel};

    fn setup(path: &std::path::Path, initial: usize) -> (Tailer, Receiver<TailEvent>) {
        let (tx, rx) = sync_channel(1_000_000);
        let stop = Arc::new(AtomicBool::new(false));
        (Tailer::new(0, path.to_path_buf(), initial, tx, stop), rx)
    }

    fn lines(rx: &Receiver<TailEvent>) -> Vec<String> {
        rx.try_iter()
            .filter_map(|e| match e {
                TailEvent::Line { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn append(path: &std::path::Path, s: &str) {
        let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(s.as_bytes()).unwrap();
    }

    fn step(t: &mut Tailer, startup: bool) {
        assert!(t.step(startup).is_ok());
    }

    #[test]
    fn loads_last_lines_then_follows() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.log");
        fs::write(&p, "1\n2\n3\n4\n5\n").unwrap();
        let (mut t, rx) = setup(&p, 3);
        step(&mut t, true);
        assert_eq!(lines(&rx), ["3", "4", "5"]);
        append(&p, "6\n7\n");
        step(&mut t, false);
        assert_eq!(lines(&rx), ["6", "7"]);
    }

    #[test]
    fn loads_last_lines_across_chunk_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("big.log");
        let mut text = String::new();
        for i in 0..20_000 {
            text.push_str(&format!("line number {i}\n"));
        }
        fs::write(&p, &text).unwrap();
        let (mut t, rx) = setup(&p, 5);
        step(&mut t, true);
        assert_eq!(
            lines(&rx),
            [
                "line number 19995",
                "line number 19996",
                "line number 19997",
                "line number 19998",
                "line number 19999"
            ]
        );
    }

    #[test]
    fn holds_incomplete_last_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.log");
        fs::write(&p, "one\ntwo").unwrap();
        let (mut t, rx) = setup(&p, 10);
        step(&mut t, true);
        assert_eq!(lines(&rx), ["one"]);
        append(&p, "-more\r\n");
        step(&mut t, false);
        assert_eq!(lines(&rx), ["two-more"]);
    }

    #[test]
    fn reads_from_start_after_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.log");
        fs::write(&p, "aaaa\nbbbb\n").unwrap();
        let (mut t, rx) = setup(&p, 10);
        step(&mut t, true);
        lines(&rx);
        fs::write(&p, "c\n").unwrap();
        step(&mut t, false);
        assert_eq!(lines(&rx), ["c"]);
    }

    // rotation detection needs inode numbers, which we only have on Unix
    #[cfg(unix)]
    #[test]
    fn follows_rotated_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.log");
        fs::write(&p, "old1\n").unwrap();
        let (mut t, rx) = setup(&p, 10);
        step(&mut t, true);
        lines(&rx);
        append(&p, "old2\n");
        fs::rename(&p, dir.path().join("a.log.1")).unwrap();
        fs::write(&p, "new1\nnew2\n").unwrap();
        step(&mut t, false);
        assert_eq!(lines(&rx), ["old2", "new1", "new2"]);
    }

    #[test]
    fn waits_for_missing_file_and_reads_it_from_start() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("later.log");
        let (mut t, rx) = setup(&p, 10);
        step(&mut t, true);
        assert!(lines(&rx).is_empty());
        assert_eq!(t.state, Some(TailState::Waiting));
        fs::write(&p, "x\ny\n").unwrap();
        step(&mut t, false);
        assert_eq!(lines(&rx), ["x", "y"]);
        assert_eq!(t.state, Some(TailState::Active));
    }

    #[test]
    fn run_returns_when_the_stop_flag_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.log");
        fs::write(&p, "x\n").unwrap();
        let (mut t, rx) = setup(&p, 10);
        t.stop.store(true, Ordering::Relaxed);
        t.run(); // would hang if the flag were ignored
        assert!(lines(&rx).is_empty());
    }

    #[test]
    fn reports_directory_as_error() {
        let dir = tempfile::tempdir().unwrap();
        let (mut t, _rx) = setup(dir.path(), 10);
        step(&mut t, true);
        assert!(matches!(t.state, Some(TailState::Error(_))));
    }
}
