//! App state and key handling.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::Color;

use crate::browser::{BKind, Browser};
use crate::config::{Config, absolute, expand_home, path_key};
use crate::discover;
use crate::model::{Entry, Filter, Level, detect_level, sanitize};
use crate::tail::{self, TailEvent, TailState};

const PALETTE: [Color; 10] = [
    Color::Cyan,
    Color::Magenta,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::LightMagenta,
    Color::LightGreen,
    Color::LightCyan,
    Color::Indexed(208),
    Color::Indexed(141),
];

pub struct Source {
    /// Lines and tail events point at a source by id. Unlike its index in
    /// `sources`, the id doesn't change when another source is removed.
    pub id: usize,
    pub path: PathBuf,
    /// canonical path when the file exists, used to spot duplicates
    key: PathBuf,
    pub name: String,
    pub color: Color,
    pub enabled: bool,
    /// lines of this source currently in the buffer
    pub count: usize,
    pub state: TailState,
    /// saved in the config file
    pub persisted: bool,
    last_level: Option<Level>,
    /// flipped to true to stop the tail thread
    stop: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Normal,
    Filter,
    AddPath,
    Browse,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Log,
    Sources,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AddOutcome {
    Added,
    /// was already followed for this session, now saved too
    Saved,
    Duplicate,
}

#[derive(Default, Debug)]
pub struct AddSummary {
    pub added: usize,
    pub saved: usize,
    pub duplicate: usize,
    pub save_error: Option<String>,
}

pub struct App {
    pub sources: Vec<Source>,
    pub lines: VecDeque<Entry>,
    /// ids of the lines that pass every filter
    pub visible: VecDeque<u64>,
    pub filter: Filter,
    pub mode: Mode,
    pub focus: Focus,
    /// text typed into the add-file prompt
    pub input: String,
    filter_backup: String,
    /// cursor in the source list
    pub selected: usize,
    pub follow: bool,
    /// index into `visible` of the first line on screen, only used while not following
    pub top: usize,
    pub hscroll: usize,
    pub paused: bool,
    pub show_help: bool,
    pub show_source_col: bool,
    pub show_sources: bool,
    /// set by the ui on every draw
    pub view_height: usize,
    pub should_quit: bool,
    pub message: Option<String>,
    /// only Some while the browser is open
    pub browser: Option<Browser>,
    /// where the browser was last closed
    last_browse_dir: Option<PathBuf>,
    config: Config,
    next_id: u64,
    next_source_id: usize,
    capacity: usize,
    initial_lines: usize,
    tx: SyncSender<TailEvent>,
    /// off in tests so they don't start real threads
    spawn_tailers: bool,
}

impl App {
    pub fn new(
        capacity: usize,
        initial_lines: usize,
        tx: SyncSender<TailEvent>,
        config: Config,
    ) -> Self {
        App {
            sources: Vec::new(),
            lines: VecDeque::new(),
            visible: VecDeque::new(),
            filter: Filter::new(),
            mode: Mode::Normal,
            focus: Focus::Log,
            input: String::new(),
            filter_backup: String::new(),
            selected: 0,
            follow: true,
            top: 0,
            hscroll: 0,
            paused: false,
            show_help: false,
            show_source_col: true,
            show_sources: true,
            view_height: 20,
            should_quit: false,
            message: None,
            browser: None,
            last_browse_dir: None,
            config,
            next_id: 0,
            next_source_id: 0,
            capacity: capacity.max(1),
            initial_lines,
            tx,
            spawn_tailers: true,
        }
    }

    fn index_of(&self, id: usize) -> Option<usize> {
        // sources stay sorted by id: ids only grow and removal keeps the order
        self.sources.binary_search_by_key(&id, |s| s.id).ok()
    }

    pub fn source(&self, id: usize) -> Option<&Source> {
        self.index_of(id).map(|i| &self.sources[i])
    }

    fn insert_source(&mut self, path: PathBuf, persisted: bool) -> usize {
        let path = absolute(&path);
        let id = self.next_source_id;
        self.next_source_id += 1;
        self.sources.push(Source {
            id,
            key: path_key(&path),
            path,
            name: String::new(),
            color: PALETTE[id % PALETTE.len()],
            enabled: true,
            count: 0,
            state: TailState::Waiting,
            persisted,
            last_level: None,
            stop: Arc::new(AtomicBool::new(false)),
        });
        self.refresh_names();
        id
    }

    #[cfg(test)]
    pub fn register_source(&mut self, path: PathBuf) -> usize {
        self.insert_source(path, false)
    }

    fn refresh_names(&mut self) {
        let paths: Vec<PathBuf> = self.sources.iter().map(|s| s.path.clone()).collect();
        for (s, name) in self.sources.iter_mut().zip(display_names(&paths)) {
            s.name = name;
        }
    }

    /// Doesn't write the config. Callers do that once per batch.
    fn try_add(&mut self, path: PathBuf, persist: bool) -> AddOutcome {
        let path = absolute(&path);
        let key = path_key(&path);
        if let Some(i) = self.sources.iter().position(|s| s.key == key) {
            if persist && !self.sources[i].persisted {
                self.sources[i].persisted = true;
                let saved_path = self.sources[i].path.clone();
                self.config.add(saved_path);
                return AddOutcome::Saved;
            }
            return AddOutcome::Duplicate;
        }
        let id = self.insert_source(path.clone(), persist);
        if persist {
            self.config.add(path.clone());
        }
        if self.spawn_tailers {
            let stop = self
                .sources
                .last()
                .map(|s| s.stop.clone())
                .unwrap_or_default();
            tail::spawn(id, path, self.initial_lines, self.tx.clone(), stop);
        }
        AddOutcome::Added
    }

    fn save_config(&mut self) -> Option<String> {
        match self.config.save() {
            Ok(()) => None,
            Err(e) => {
                let place = self
                    .config
                    .path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                Some(format!("Could not save {place}: {e}"))
            }
        }
    }

    /// Adds a batch of files and saves the config once at the end, only if it changed.
    /// Files that are already followed are skipped.
    pub fn add_files<I: IntoIterator<Item = PathBuf>>(
        &mut self,
        files: I,
        persist: bool,
    ) -> AddSummary {
        let mut summary = AddSummary::default();
        for file in files {
            match self.try_add(file, persist) {
                AddOutcome::Added => summary.added += 1,
                AddOutcome::Saved => summary.saved += 1,
                AddOutcome::Duplicate => summary.duplicate += 1,
            }
        }
        if self.config.is_dirty() {
            summary.save_error = self.save_config();
        }
        summary
    }

    pub fn load_saved_sources(&mut self) {
        let saved: Vec<PathBuf> = self.config.files().to_vec();
        self.add_files(saved, true);
    }

    pub fn add_file(&mut self, path: PathBuf, persist: bool) {
        // short name in the message: a long path pushes the useful part off screen
        let shown = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let s = self.add_files([path], persist);
        let message = match (s.added, s.saved, &s.save_error) {
            (1, _, Some(e)) => format!("Following {shown}. {e}"),
            (0, 1, Some(e)) => e.clone(),
            (1, _, None) if persist => format!("Following {shown}. Saved in the config file."),
            (1, _, None) => format!("Following {shown}."),
            (0, 1, None) => format!("{shown} is now saved in the config file."),
            _ => format!("Already following {shown}."),
        };
        self.message = Some(message);
    }

    pub fn load_system_logs(&mut self) {
        let found = discover::discover(&[PathBuf::from("/var/log")]);
        let s = self.add_files(found.files, false);
        let mut message = format!(
            "System logs: {} added, {} already followed",
            s.added, s.duplicate
        );
        if found.unreadable > 0 {
            message.push_str(&format!(
                ", {} unreadable (no permission)",
                found.unreadable
            ));
        }
        if found.truncated {
            message.push_str(&format!(", stopped at {} files", discover::MAX_FILES));
        }
        self.message = Some(message);
    }

    /// Removes the sources where `pred` is true: stops their threads, drops their
    /// lines and, for saved ones, their config entries. Gives back how many went
    /// and the save error, if there was one.
    pub fn remove_sources<F: Fn(&Source) -> bool>(&mut self, pred: F) -> (usize, Option<String>) {
        let (removed, kept): (Vec<Source>, Vec<Source>) = std::mem::take(&mut self.sources)
            .into_iter()
            .partition(|s| pred(s));
        self.sources = kept;
        if removed.is_empty() {
            return (0, None);
        }
        for s in &removed {
            s.stop.store(true, Ordering::Relaxed);
            if s.persisted {
                self.config.remove(&s.path);
            }
        }
        let ids: HashSet<usize> = removed.iter().map(|s| s.id).collect();
        self.lines.retain(|e| !ids.contains(&e.source));
        self.refresh_names();
        self.selected = self.selected.min(self.sources.len().saturating_sub(1));
        self.refilter();
        let error = if self.config.is_dirty() {
            self.save_config()
        } else {
            None
        };
        (removed.len(), error)
    }

    fn remove_selected(&mut self) {
        let Some(source) = self.sources.get(self.selected) else {
            return;
        };
        let (id, name, persisted) = (source.id, source.name.clone(), source.persisted);
        let (_, error) = self.remove_sources(|s| s.id == id);
        self.message = Some(match error {
            Some(e) => format!("Removed {name}. {e}"),
            None if persisted => format!("Removed {name} and deleted it from the config file."),
            None => format!("Removed {name}."),
        });
    }

    fn remove_unsaved(&mut self) {
        let (n, error) = self.remove_sources(|s| !s.persisted);
        self.message = Some(match error {
            Some(e) => e,
            None if n == 0 => "No unsaved source to remove.".to_string(),
            None => format!("Removed {n} unsaved sources."),
        });
    }

    /// file key -> is it saved. The browser uses this for its check marks.
    pub fn follow_states(&self) -> HashMap<PathBuf, bool> {
        self.sources
            .iter()
            .map(|s| (s.key.clone(), s.persisted))
            .collect()
    }

    /// Where the browser opens: where it was last closed, else next to the
    /// selected source, else /var/log, else the current directory.
    fn browse_start_dir(&self) -> PathBuf {
        if let Some(dir) = self.last_browse_dir.as_ref().filter(|d| d.is_dir()) {
            return dir.clone();
        }
        if let Some(dir) = self
            .sources
            .get(self.selected)
            .and_then(|s| s.path.parent())
            .filter(|d| d.is_dir())
        {
            return dir.to_path_buf();
        }
        let var_log = PathBuf::from("/var/log");
        if var_log.is_dir() {
            return var_log;
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    }

    pub fn open_browser(&mut self) {
        self.browser = Some(Browser::open(self.browse_start_dir()));
        self.mode = Mode::Browse;
    }

    fn close_browser(&mut self) {
        if let Some(browser) = self.browser.take() {
            self.last_browse_dir = Some(browser.dir);
        }
        self.mode = Mode::Normal;
    }

    /// Space on a file in the browser:
    /// not followed -> follow and save, session only -> save,
    /// saved -> stop following and unsave.
    fn browser_toggle(&mut self) {
        let Some(entry) = self.browser.as_ref().and_then(|b| b.selected()) else {
            return;
        };
        if entry.kind != BKind::File {
            self.message = Some("Press Enter to open a directory.".to_string());
            return;
        }
        let path = entry.path.clone();
        let key = path_key(&absolute(&path));
        let saved = self
            .sources
            .iter()
            .find(|s| s.key == key)
            .map(|s| (s.persisted, s.name.clone()));
        match saved {
            Some((true, name)) => {
                let (_, error) = self.remove_sources(|s| s.key == key);
                self.message = Some(match error {
                    Some(e) => format!("Removed {name}. {e}"),
                    None => format!("Removed {name} and deleted it from the config file."),
                });
            }
            _ => self.add_file(path, true),
        }
    }

    fn on_key_browse(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(b) = self.browser.as_mut() else {
            self.mode = Mode::Normal;
            return;
        };
        if b.editing_filter {
            match key.code {
                KeyCode::Esc => {
                    b.filter.clear();
                    b.editing_filter = false;
                    b.filter_changed();
                }
                KeyCode::Enter => b.editing_filter = false,
                KeyCode::Backspace => {
                    b.filter.pop();
                    b.filter_changed();
                }
                KeyCode::Char('u') if ctrl => {
                    b.filter.clear();
                    b.filter_changed();
                }
                KeyCode::Char(c) if !ctrl => {
                    b.filter.push(c);
                    b.filter_changed();
                }
                KeyCode::Up => b.move_cursor(-1),
                KeyCode::Down => b.move_cursor(1),
                _ => {}
            }
            return;
        }
        let page = b.view_height.saturating_sub(1).max(1) as isize;
        match key.code {
            // first Esc clears a kept filter, the next one closes the browser
            KeyCode::Esc if !b.filter.is_empty() => {
                b.filter.clear();
                b.filter_changed();
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('b') => self.close_browser(),
            KeyCode::Up | KeyCode::Char('k') => b.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => b.move_cursor(1),
            KeyCode::PageUp => b.move_cursor(-page),
            KeyCode::PageDown => b.move_cursor(page),
            KeyCode::Home | KeyCode::Char('g') => b.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => b.jump_to_end(),
            KeyCode::Right | KeyCode::Char('l') => {
                b.enter();
            }
            KeyCode::Enter => {
                if !b.enter() {
                    self.browser_toggle();
                }
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Backspace => b.parent(),
            KeyCode::Char(' ') => self.browser_toggle(),
            KeyCode::Char('.') => b.toggle_hidden(),
            KeyCode::Char('r') => b.reload(),
            KeyCode::Char('/') => b.editing_filter = true,
            KeyCode::Char('~') => {
                if let Some(home) = std::env::var_os("HOME") {
                    b.go_to(PathBuf::from(home), None);
                }
            }
            _ => {}
        }
    }

    pub fn toggle_source(&mut self, index: usize) {
        if let Some(s) = self.sources.get_mut(index) {
            s.enabled = !s.enabled;
            self.refilter();
        }
    }

    pub fn set_all_sources(&mut self, enabled: bool) {
        for s in &mut self.sources {
            s.enabled = enabled;
        }
        self.refilter();
    }

    pub fn solo_source(&mut self, index: usize) {
        for (i, s) in self.sources.iter_mut().enumerate() {
            s.enabled = i == index;
        }
        self.refilter();
    }

    pub fn tag_width(&self) -> usize {
        self.sources
            .iter()
            .map(|s| s.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(20)
    }

    pub fn ingest(&mut self, ev: TailEvent) {
        match ev {
            TailEvent::State { source, state } => {
                if let Some(i) = self.index_of(source) {
                    self.sources[i].state = state;
                }
            }
            TailEvent::Line { source, text } => {
                // late event from a source we already removed
                let Some(i) = self.index_of(source) else {
                    return;
                };
                let src = &mut self.sources[i];
                let text = sanitize(&text);
                let detected = detect_level(&text);
                let level = match detected {
                    Some((l, _)) => {
                        src.last_level = Some(l);
                        Some(l)
                    }
                    None => src.last_level,
                };
                src.count += 1;
                let entry = Entry {
                    id: self.next_id,
                    source,
                    text,
                    level,
                    level_span: detected.map(|(_, span)| span),
                };
                self.next_id += 1;
                if self.passes(&entry) {
                    self.visible.push_back(entry.id);
                }
                self.lines.push_back(entry);
                self.evict();
            }
        }
    }

    fn evict(&mut self) {
        while self.lines.len() > self.capacity {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            if let Some(i) = self.index_of(old.source) {
                self.sources[i].count = self.sources[i].count.saturating_sub(1);
            }
            if self.visible.front() == Some(&old.id) {
                self.visible.pop_front();
                self.top = self.top.saturating_sub(1);
            }
        }
    }

    pub fn entry(&self, id: u64) -> Option<&Entry> {
        // ids have gaps once a source has been removed, so search instead of indexing
        let i = self.lines.binary_search_by_key(&id, |e| e.id).ok()?;
        self.lines.get(i)
    }

    fn passes(&self, e: &Entry) -> bool {
        self.source(e.source).is_some_and(|s| s.enabled)
            && self.filter.accepts_level(e.level)
            && self.filter.accepts_text(&e.text)
    }

    /// Rebuilds `visible`. When not following, tries to keep the same line at the top.
    pub fn refilter(&mut self) {
        let anchor = self.visible.get(self.top).copied();
        let visible: VecDeque<u64> = self
            .lines
            .iter()
            .filter(|e| self.passes(e))
            .map(|e| e.id)
            .collect();
        self.visible = visible;
        if !self.follow {
            self.top = match anchor {
                Some(id) => self.visible.partition_point(|&i| i < id),
                None => 0,
            };
            self.top = self.top.min(self.max_top());
        }
    }

    pub fn clear_buffer(&mut self) {
        self.lines.clear();
        self.visible.clear();
        for s in &mut self.sources {
            s.count = 0;
        }
        self.top = 0;
    }

    fn max_top(&self) -> usize {
        self.visible.len().saturating_sub(self.view_height.max(1))
    }

    /// where the view starts, in either mode
    pub fn current_top(&self) -> usize {
        if self.follow {
            self.max_top()
        } else {
            self.top.min(self.max_top())
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.max_top() as isize;
        let new = (self.current_top() as isize + delta).clamp(0, max);
        self.top = new as usize;
        self.follow = new == max;
    }

    fn scroll_to_top(&mut self) {
        self.top = 0;
        self.follow = self.max_top() == 0;
    }

    fn scroll_to_bottom(&mut self) {
        self.follow = true;
    }

    fn toggle_follow(&mut self) {
        if self.follow {
            self.top = self.current_top();
            self.follow = false;
        } else {
            self.follow = true;
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        if self.show_help {
            self.show_help = false;
            return;
        }
        self.message = None;
        match self.mode {
            Mode::Normal => self.on_key_normal(key),
            Mode::Filter => self.on_key_filter(key),
            Mode::AddPath => self.on_key_add(key),
            Mode::Browse => self.on_key_browse(key),
        }
    }

    fn on_key_normal(&mut self, key: KeyEvent) {
        let page = self.view_height.saturating_sub(1).max(1);
        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('/') => {
                self.filter_backup = self.filter.pattern.clone();
                self.mode = Mode::Filter;
            }
            KeyCode::Char('+') => {
                self.input.clear();
                self.mode = Mode::AddPath;
            }
            KeyCode::Char('S') => self.load_system_logs(),
            KeyCode::Char('b') => self.open_browser(),
            KeyCode::Esc => {
                if !self.filter.pattern.is_empty() {
                    self.filter.pattern.clear();
                    self.apply_filter();
                }
            }
            KeyCode::Char('v') => {
                self.filter.invert = !self.filter.invert;
                self.refilter();
            }
            KeyCode::Char('r') => {
                self.filter.literal = !self.filter.literal;
                self.apply_filter();
            }
            KeyCode::Char('l') => {
                self.filter.cycle_level();
                self.refilter();
            }
            KeyCode::Char('p') => self.paused = !self.paused,
            KeyCode::Char('c') => self.clear_buffer(),
            KeyCode::Char('s') => self.show_source_col = !self.show_source_col,
            KeyCode::Char('f') => self.toggle_follow(),
            KeyCode::Char('a') => self.set_all_sources(true),
            KeyCode::Char('n') => self.set_all_sources(false),
            KeyCode::Char('h') => self.toggle_source_list(),
            KeyCode::Tab => {
                if !self.show_sources {
                    // Tab brings a hidden list back, with focus
                    self.show_sources = true;
                    self.focus = Focus::Sources;
                } else {
                    self.focus = match self.focus {
                        Focus::Log => Focus::Sources,
                        Focus::Sources => Focus::Log,
                    }
                }
            }
            KeyCode::Char(c @ '1'..='9') => {
                let index = c as usize - '1' as usize;
                if index < self.sources.len() {
                    self.toggle_source(index);
                }
            }
            KeyCode::Char(' ') | KeyCode::Enter if self.focus == Focus::Sources => {
                self.toggle_source(self.selected)
            }
            KeyCode::Char('o') if self.focus == Focus::Sources => self.solo_source(self.selected),
            KeyCode::Char('d') | KeyCode::Delete if self.focus == Focus::Sources => {
                self.remove_selected()
            }
            KeyCode::Char('D') if self.focus == Focus::Sources => self.remove_unsaved(),
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-(page as isize)),
            KeyCode::PageDown => self.move_cursor(page as isize),
            KeyCode::Char('g') => self.scroll_to_top(),
            KeyCode::Char('G') | KeyCode::End => self.scroll_to_bottom(),
            KeyCode::Left => self.hscroll = self.hscroll.saturating_sub(8),
            KeyCode::Right => self.hscroll += 8,
            KeyCode::Home => self.hscroll = 0,
            _ => {}
        }
    }

    /// A hidden list can't keep the focus.
    fn toggle_source_list(&mut self) {
        self.show_sources = !self.show_sources;
        if !self.show_sources {
            self.focus = Focus::Log;
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        match self.focus {
            Focus::Log => self.scroll_by(delta),
            Focus::Sources => {
                let last = self.sources.len().saturating_sub(1) as isize;
                self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
            }
        }
    }

    fn apply_filter(&mut self) {
        self.filter.recompile();
        self.refilter();
    }

    fn on_key_filter(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => self.mode = Mode::Normal,
            KeyCode::Esc => {
                self.filter.pattern = std::mem::take(&mut self.filter_backup);
                self.apply_filter();
                self.mode = Mode::Normal;
            }
            KeyCode::Char('u') if ctrl => {
                self.filter.pattern.clear();
                self.apply_filter();
            }
            KeyCode::Char('w') if ctrl => {
                delete_last_word(&mut self.filter.pattern);
                self.apply_filter();
            }
            KeyCode::Backspace => {
                self.filter.pattern.pop();
                self.apply_filter();
            }
            KeyCode::Char(c) if !ctrl => {
                self.filter.pattern.push(c);
                self.apply_filter();
            }
            _ => {}
        }
    }

    fn on_key_add(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Enter => {
                let raw = self.input.trim().to_string();
                self.mode = Mode::Normal;
                if !raw.is_empty() {
                    self.add_file(expand_home(&raw), true);
                }
            }
            KeyCode::Char('u') if ctrl => self.input.clear(),
            KeyCode::Char('w') if ctrl => delete_last_word(&mut self.input),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) if !ctrl => self.input.push(c),
            _ => {}
        }
    }
}

fn delete_last_word(s: &mut String) {
    while s.ends_with(char::is_whitespace) {
        s.pop();
    }
    while s.chars().last().is_some_and(|c| !c.is_whitespace()) {
        s.pop();
    }
}

/// Shortest unique label per path: the file name, with parent directories
/// added only where two names clash.
fn display_names(paths: &[PathBuf]) -> Vec<String> {
    let parts: Vec<Vec<String>> = paths
        .iter()
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let suffix = |i: usize, k: usize| -> String {
        let p = &parts[i];
        p[p.len().saturating_sub(k)..].join("/")
    };
    let max_k = parts.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let mut names: Vec<Option<String>> = vec![None; paths.len()];
    for k in 1..=max_k {
        let candidates: Vec<String> = (0..paths.len()).map(|i| suffix(i, k)).collect();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for c in &candidates {
            *counts.entry(c.as_str()).or_default() += 1;
        }
        for i in 0..paths.len() {
            if names[i].is_none() && counts[candidates[i].as_str()] == 1 {
                names[i] = Some(candidates[i].clone());
            }
        }
    }
    names
        .into_iter()
        .enumerate()
        .map(|(i, n)| match n {
            Some(n) if !n.is_empty() => n,
            _ => paths[i].display().to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc::sync_channel;

    fn app(capacity: usize) -> App {
        let (tx, _rx) = sync_channel(16);
        let mut a = App::new(capacity, 0, tx, Config::in_memory());
        a.spawn_tailers = false;
        a.register_source("/var/log/app.log".into());
        a.register_source("/var/log/db.log".into());
        a
    }

    /// empty app whose config file is `dir/logtui.conf`
    fn app_with_config(dir: &Path) -> (App, PathBuf) {
        let cfg_path = dir.join("logtui.conf");
        let (cfg, warning) = Config::load(cfg_path.clone());
        assert!(warning.is_none());
        let (tx, _rx) = sync_channel(16);
        let mut a = App::new(100, 0, tx, cfg);
        a.spawn_tailers = false;
        (a, cfg_path)
    }

    fn line(a: &mut App, source: usize, text: &str) {
        a.ingest(TailEvent::Line {
            source,
            text: text.into(),
        });
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn press(a: &mut App, code: KeyCode) {
        a.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn type_text(a: &mut App, text: &str) {
        for c in text.chars() {
            a.on_key(key(c));
        }
    }

    fn add_with_plus(a: &mut App, path: &Path) {
        a.on_key(key('+'));
        type_text(a, &path.to_string_lossy());
        press(a, KeyCode::Enter);
    }

    fn shown(a: &App) -> Vec<String> {
        a.visible
            .iter()
            .map(|&id| a.entry(id).unwrap().text.clone())
            .collect()
    }

    fn config_text(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    fn config_paths(path: &Path) -> Vec<String> {
        config_text(path)
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(String::from)
            .collect()
    }

    #[test]
    fn toggling_a_source_hides_and_shows_its_lines() {
        let mut a = app(100);
        line(&mut a, 0, "a1");
        line(&mut a, 1, "b1");
        line(&mut a, 0, "a2");
        assert_eq!(shown(&a), ["a1", "b1", "a2"]);
        a.on_key(key('1'));
        assert_eq!(shown(&a), ["b1"]);
        line(&mut a, 0, "a3");
        assert_eq!(shown(&a), ["b1"]);
        a.on_key(key('1'));
        assert_eq!(shown(&a), ["a1", "b1", "a2", "a3"]);
    }

    #[test]
    fn solo_all_and_none() {
        let mut a = app(100);
        line(&mut a, 0, "a1");
        line(&mut a, 1, "b1");
        press(&mut a, KeyCode::Tab);
        a.on_key(key('j'));
        a.on_key(key('o'));
        assert_eq!(shown(&a), ["b1"]);
        a.on_key(key('n'));
        assert!(shown(&a).is_empty());
        a.on_key(key('a'));
        assert_eq!(shown(&a), ["a1", "b1"]);
    }

    #[test]
    fn filter_applies_while_typing_and_esc_restores() {
        let mut a = app(100);
        line(&mut a, 0, "GET /index 200");
        line(&mut a, 0, "POST /login 500");
        a.on_key(key('/'));
        for c in "post".chars() {
            a.on_key(key(c));
            assert_eq!(a.mode, Mode::Filter);
        }
        assert_eq!(shown(&a), ["POST /login 500"]);
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.mode, Mode::Normal);
        assert_eq!(shown(&a).len(), 2);
    }

    #[test]
    fn enter_keeps_filter_and_esc_clears_it() {
        let mut a = app(100);
        line(&mut a, 0, "alpha");
        line(&mut a, 0, "beta");
        a.on_key(key('/'));
        a.on_key(key('b'));
        press(&mut a, KeyCode::Enter);
        assert_eq!(shown(&a), ["beta"]);
        line(&mut a, 0, "bravo");
        line(&mut a, 0, "charlie");
        assert_eq!(shown(&a), ["beta", "bravo"]);
        press(&mut a, KeyCode::Esc);
        assert_eq!(shown(&a).len(), 4);
    }

    #[test]
    fn invert_hides_matches() {
        let mut a = app(100);
        line(&mut a, 0, "keep");
        line(&mut a, 0, "noise");
        a.on_key(key('/'));
        type_text(&mut a, "noise");
        press(&mut a, KeyCode::Enter);
        a.on_key(key('v'));
        assert_eq!(shown(&a), ["keep"]);
    }

    #[test]
    fn level_filter_and_inheritance() {
        let mut a = app(100);
        line(&mut a, 0, "INFO started");
        line(&mut a, 0, "ERROR failed");
        line(&mut a, 0, "    at main.rs:10");
        line(&mut a, 0, "INFO next");
        a.on_key(key('l')); // DEBUG
        a.on_key(key('l')); // INFO
        a.on_key(key('l')); // WARN
        assert_eq!(a.filter.min_level, Some(Level::Warn));
        assert_eq!(shown(&a), ["ERROR failed", "    at main.rs:10"]);
    }

    #[test]
    fn buffer_evicts_oldest_lines() {
        let mut a = app(3);
        for i in 0..5 {
            line(&mut a, i % 2, &format!("l{i}"));
        }
        assert_eq!(a.lines.len(), 3);
        assert_eq!(shown(&a), ["l2", "l3", "l4"]);
        assert_eq!(a.sources[0].count + a.sources[1].count, 3);
    }

    #[test]
    fn scrolling_leaves_and_resumes_follow() {
        let mut a = app(1000);
        a.view_height = 5;
        for i in 0..20 {
            line(&mut a, 0, &format!("l{i}"));
        }
        assert!(a.follow);
        assert_eq!(a.current_top(), 15);
        a.on_key(key('k'));
        assert!(!a.follow);
        assert_eq!(a.current_top(), 14);
        line(&mut a, 0, "l20");
        assert_eq!(a.current_top(), 14);
        a.on_key(key('G'));
        assert!(a.follow);
        assert_eq!(a.current_top(), 16);
        a.on_key(key('g'));
        assert_eq!(a.current_top(), 0);
        assert!(!a.follow);
    }

    #[test]
    fn view_stays_in_place_when_filter_changes() {
        let mut a = app(1000);
        a.view_height = 3;
        for i in 0..10 {
            line(&mut a, i % 2, &format!("l{i}"));
        }
        a.on_key(key('g'));
        a.top = 4; // l4 at the top
        a.follow = false;
        a.on_key(key('2')); // hides the odd lines
        let top = a.current_top();
        assert_eq!(shown(&a)[top], "l4");
    }

    #[test]
    fn clear_empties_buffer() {
        let mut a = app(100);
        line(&mut a, 0, "x");
        a.on_key(key('c'));
        assert!(a.lines.is_empty() && a.visible.is_empty());
        line(&mut a, 0, "y");
        assert_eq!(shown(&a), ["y"]);
        assert_eq!(a.sources[0].count, 1);
    }

    #[test]
    fn duplicate_file_names_get_parent_directories() {
        let names = display_names(&[
            "/srv/a/app.log".into(),
            "/srv/b/app.log".into(),
            "/srv/b/db.log".into(),
        ]);
        assert_eq!(names, ["a/app.log", "b/app.log", "db.log"]);
        let names = display_names(&["/srv/a/x/error.log".into(), "/srv/b/x/error.log".into()]);
        assert_eq!(names, ["a/x/error.log", "b/x/error.log"]);
    }

    #[test]
    fn ctrl_w_deletes_last_word() {
        let mut s = String::from("foo bar  ");
        delete_last_word(&mut s);
        assert_eq!(s, "foo ");
    }

    #[test]
    fn removing_a_source_removes_its_lines_and_ignores_late_events() {
        let mut a = app(100);
        line(&mut a, 0, "a1");
        line(&mut a, 1, "b1");
        line(&mut a, 0, "a2");
        press(&mut a, KeyCode::Tab);
        a.on_key(key('d')); // app.log
        assert_eq!(a.sources.len(), 1);
        assert_eq!(a.sources[0].name, "db.log");
        assert_eq!(a.lines.len(), 1);
        assert_eq!(shown(&a), ["b1"]);
        // late line from the removed source
        line(&mut a, 0, "late");
        assert_eq!(a.lines.len(), 1);
        // the other source still works
        line(&mut a, 1, "b2");
        assert_eq!(shown(&a), ["b1", "b2"]);
        assert_eq!(a.sources[0].count, 2);
    }

    #[test]
    fn removal_stops_the_tail_thread_and_clamps_the_selection() {
        let mut a = app(100);
        let stop = a.sources[1].stop.clone();
        press(&mut a, KeyCode::Tab);
        a.on_key(key('j'));
        assert_eq!(a.selected, 1);
        press(&mut a, KeyCode::Delete);
        assert!(stop.load(Ordering::Relaxed));
        assert_eq!(a.sources.len(), 1);
        assert_eq!(a.selected, 0);
        a.on_key(key('d'));
        assert!(a.sources.is_empty());
        a.on_key(key('d')); // nothing left to remove
        assert!(a.message.is_some() || a.sources.is_empty());
    }

    #[test]
    fn h_hides_and_shows_the_source_list() {
        let mut a = app(100);
        assert!(a.show_sources);
        a.on_key(key('h'));
        assert!(!a.show_sources);
        a.on_key(key('h'));
        assert!(a.show_sources);
    }

    #[test]
    fn hiding_the_list_moves_the_focus_to_the_log() {
        let mut a = app(100);
        press(&mut a, KeyCode::Tab);
        assert_eq!(a.focus, Focus::Sources);
        a.on_key(key('h'));
        assert_eq!(a.focus, Focus::Log);
        // d only works with the list focused, and a hidden list never is
        a.on_key(key('d'));
        assert_eq!(a.sources.len(), 2);
    }

    #[test]
    fn tab_shows_a_hidden_list_and_focuses_it() {
        let mut a = app(100);
        a.on_key(key('h'));
        press(&mut a, KeyCode::Tab);
        assert!(a.show_sources);
        assert_eq!(a.focus, Focus::Sources);
        press(&mut a, KeyCode::Tab);
        assert_eq!(a.focus, Focus::Log);
        assert!(a.show_sources);
    }

    #[test]
    fn number_keys_still_toggle_sources_while_the_list_is_hidden() {
        let mut a = app(100);
        line(&mut a, 0, "a1");
        line(&mut a, 1, "b1");
        a.on_key(key('h'));
        a.on_key(key('1'));
        assert_eq!(shown(&a), ["b1"]);
        assert!(!a.sources[0].enabled);
    }

    #[test]
    fn removal_keys_need_the_source_list_focus() {
        let mut a = app(100);
        a.on_key(key('d'));
        a.on_key(key('D'));
        assert_eq!(a.sources.len(), 2);
    }

    #[test]
    fn source_added_after_a_removal_gets_a_new_id() {
        let mut a = app(100);
        press(&mut a, KeyCode::Tab);
        a.on_key(key('d')); // source 0
        let id = a.register_source("/var/log/new.log".into());
        assert_eq!(id, 2);
        line(&mut a, 2, "n1");
        line(&mut a, 1, "b1");
        assert_eq!(shown(&a), ["n1", "b1"]);
    }

    #[test]
    fn scroll_anchor_survives_removal() {
        let mut a = app(1000);
        a.view_height = 3;
        for i in 0..10 {
            line(&mut a, i % 2, &format!("l{i}"));
        }
        a.on_key(key('g'));
        a.top = 5; // l5 at the top
        a.follow = false;
        press(&mut a, KeyCode::Tab);
        a.on_key(key('d')); // drops the even lines
        let top = a.current_top();
        assert_eq!(shown(&a)[top], "l5");
    }

    #[test]
    fn file_added_with_plus_is_saved_and_not_doubled() {
        let dir = tempfile::tempdir().unwrap();
        let (mut a, cfg) = app_with_config(dir.path());
        let log = dir.path().join("app.log");
        fs::write(&log, "x\n").unwrap();

        add_with_plus(&mut a, &log);
        assert_eq!(a.sources.len(), 1);
        assert!(a.sources[0].persisted);
        assert_eq!(config_paths(&cfg), [log.to_string_lossy()]);
        assert!(a.message.as_deref().unwrap().contains("Saved"));

        add_with_plus(&mut a, &log);
        assert_eq!(a.sources.len(), 1);
        assert_eq!(config_paths(&cfg).len(), 1);
        assert!(a.message.as_deref().unwrap().contains("Already following"));
    }

    #[test]
    fn saved_sources_load_at_start_and_command_line_files_are_not_doubled() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("logtui.conf");
        let log = dir.path().join("a.log");
        let other = dir.path().join("b.log");
        fs::write(&log, "x\n").unwrap();
        fs::write(&other, "x\n").unwrap();
        fs::write(&cfg, format!("# saved\n{}\n", log.display())).unwrap();

        let (mut a, _) = app_with_config(dir.path());
        a.load_saved_sources();
        assert_eq!(a.sources.len(), 1);
        assert!(a.sources[0].persisted);
        // nothing changed, so no rewrite
        assert!(config_text(&cfg).contains("# saved"));

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut args = vec![log.clone(), other.clone()];
        #[cfg(unix)]
        {
            let link = dir.path().join("link.log");
            std::os::unix::fs::symlink(&log, &link).unwrap();
            args.push(link);
        }
        let s = a.add_files(args, false);
        assert_eq!(s.added, 1, "{s:?}");
        assert!(s.duplicate >= 1);
        assert_eq!(a.sources.len(), 2);
        // files from the command line are session-only
        assert!(!a.sources[1].persisted);
        assert_eq!(config_paths(&cfg), [log.to_string_lossy()]);
    }

    #[test]
    fn save_flag_saves_command_line_files() {
        let dir = tempfile::tempdir().unwrap();
        let (mut a, cfg) = app_with_config(dir.path());
        let log = dir.path().join("a.log");
        let s = a.add_files([log.clone()], true);
        assert_eq!(s.added, 1);
        assert_eq!(config_paths(&cfg), [log.to_string_lossy()]);
    }

    #[test]
    fn session_source_becomes_saved_when_added_with_plus() {
        let dir = tempfile::tempdir().unwrap();
        let (mut a, cfg) = app_with_config(dir.path());
        let log = dir.path().join("a.log");
        a.add_files([log.clone()], false);
        assert!(!a.sources[0].persisted);
        assert!(!cfg.exists());

        add_with_plus(&mut a, &log);
        assert_eq!(a.sources.len(), 1);
        assert!(a.sources[0].persisted);
        assert_eq!(config_paths(&cfg).len(), 1);
        assert!(a.message.as_deref().unwrap().contains("now saved"));
    }

    #[test]
    fn removing_a_saved_source_deletes_it_from_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let (mut a, cfg) = app_with_config(dir.path());
        let one = dir.path().join("one.log");
        let two = dir.path().join("two.log");
        a.add_files([one.clone(), two.clone()], true);
        assert_eq!(config_paths(&cfg).len(), 2);

        press(&mut a, KeyCode::Tab);
        a.on_key(key('d')); // one.log
        assert_eq!(config_paths(&cfg), [two.to_string_lossy()]);
        assert!(a.message.as_deref().unwrap().contains("config file"));
    }

    #[test]
    fn capital_d_removes_only_unsaved_sources() {
        let dir = tempfile::tempdir().unwrap();
        let (mut a, cfg) = app_with_config(dir.path());
        let saved = dir.path().join("saved.log");
        a.add_files([saved.clone()], true);
        a.add_files(
            [dir.path().join("s1.log"), dir.path().join("s2.log")],
            false,
        );
        assert_eq!(a.sources.len(), 3);
        press(&mut a, KeyCode::Tab);
        a.on_key(key('D'));
        assert_eq!(a.sources.len(), 1);
        assert!(a.sources[0].persisted);
        assert_eq!(config_paths(&cfg), [saved.to_string_lossy()]);
        assert!(a.message.as_deref().unwrap().contains("Removed 2"));
    }

    /// Creates dir/{a.log, b.log, .hidden.log, sub/c.log}. The config goes in a separate directory.
    fn browse_setup() -> (App, PathBuf, tempfile::TempDir, tempfile::TempDir) {
        let files = tempfile::tempdir().unwrap();
        let conf = tempfile::tempdir().unwrap();
        fs::create_dir(files.path().join("sub")).unwrap();
        for f in ["a.log", "b.log", ".hidden.log", "sub/c.log"] {
            fs::write(files.path().join(f), "x\n").unwrap();
        }
        let (mut a, cfg) = app_with_config(conf.path());
        a.last_browse_dir = Some(files.path().to_path_buf());
        (a, cfg, files, conf)
    }

    fn browser_names(a: &App) -> Vec<String> {
        a.browser
            .as_ref()
            .unwrap()
            .visible()
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    fn browser_selected(a: &App) -> String {
        a.browser.as_ref().unwrap().selected().unwrap().name.clone()
    }

    #[test]
    fn b_opens_the_browser_and_escape_closes_it() {
        let (mut a, _cfg, files, _conf) = browse_setup();
        a.on_key(key('b'));
        assert_eq!(a.mode, Mode::Browse);
        assert_eq!(a.browser.as_ref().unwrap().dir, files.path());
        assert_eq!(browser_names(&a), ["..", "sub", "a.log", "b.log"]);
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.mode, Mode::Normal);
        assert!(a.browser.is_none());
    }

    #[test]
    fn space_checks_a_file_and_saves_it_and_space_again_removes_it() {
        let (mut a, cfg, files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('j')); // sub
        a.on_key(key('j')); // a.log
        assert_eq!(browser_selected(&a), "a.log");

        a.on_key(key(' '));
        assert_eq!(a.sources.len(), 1);
        assert!(a.sources[0].persisted);
        assert_eq!(
            config_paths(&cfg),
            [files.path().join("a.log").to_string_lossy()]
        );
        let m = a.message.as_deref().unwrap();
        assert_eq!(m, "Following a.log. Saved in the config file.");
        assert_eq!(a.mode, Mode::Browse, "the browser stays open");

        a.on_key(key(' '));
        assert!(a.sources.is_empty());
        assert!(config_paths(&cfg).is_empty());
        assert!(
            a.message
                .as_deref()
                .unwrap()
                .contains("deleted it from the config file")
        );
    }

    #[test]
    fn checking_several_files_saves_all_of_them() {
        let (mut a, cfg, _files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('j'));
        a.on_key(key('j'));
        a.on_key(key(' ')); // a.log
        a.on_key(key('j'));
        a.on_key(key(' ')); // b.log
        assert_eq!(a.sources.len(), 2);
        assert_eq!(config_paths(&cfg).len(), 2);
        // each file once in the config
        assert_eq!(a.sources.iter().filter(|s| s.persisted).count(), 2);
    }

    #[test]
    fn enter_opens_a_directory_and_toggles_a_file() {
        let (mut a, cfg, files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('j')); // sub
        press(&mut a, KeyCode::Enter);
        assert_eq!(a.browser.as_ref().unwrap().dir, files.path().join("sub"));
        assert_eq!(browser_names(&a), ["..", "c.log"]);
        a.on_key(key('j'));
        press(&mut a, KeyCode::Enter); // c.log
        assert_eq!(
            config_paths(&cfg),
            [files.path().join("sub").join("c.log").to_string_lossy()]
        );
        // going up lands on "sub"
        press(&mut a, KeyCode::Left);
        assert_eq!(a.browser.as_ref().unwrap().dir, files.path());
        assert_eq!(browser_selected(&a), "sub");
    }

    #[test]
    fn space_on_a_directory_does_not_change_anything() {
        let (mut a, cfg, _files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('j')); // sub
        a.on_key(key(' '));
        assert!(a.sources.is_empty());
        assert!(!cfg.exists());
        assert!(a.message.as_deref().unwrap().contains("Enter"));
    }

    #[test]
    fn space_saves_a_file_that_is_followed_for_this_session_only() {
        let (mut a, cfg, files, _conf) = browse_setup();
        a.add_files([files.path().join("a.log")], false);
        assert!(!a.sources[0].persisted);
        a.on_key(key('b'));
        a.on_key(key('j'));
        a.on_key(key('j'));
        a.on_key(key(' '));
        assert_eq!(a.sources.len(), 1, "no second source");
        assert!(a.sources[0].persisted);
        assert_eq!(config_paths(&cfg).len(), 1);
        assert!(a.message.as_deref().unwrap().contains("now saved"));
    }

    #[test]
    fn typing_in_the_browser_filter_does_not_trigger_other_keys() {
        let (mut a, _cfg, _files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('/'));
        type_text(&mut a, "b.q");
        assert_eq!(a.mode, Mode::Browse, "q is text while the filter is open");
        assert!(!a.should_quit);
        assert!(!a.browser.as_ref().unwrap().show_hidden, ". is text too");
        press(&mut a, KeyCode::Backspace);
        assert_eq!(browser_names(&a), ["..", "b.log"]);
        assert_eq!(browser_selected(&a), "b.log");
        press(&mut a, KeyCode::Enter); // keep the filter
        assert!(!a.browser.as_ref().unwrap().editing_filter);
        a.on_key(key(' ')); // b.log
        assert_eq!(a.sources.len(), 1);
        assert!(a.sources[0].path.ends_with("b.log"));
    }

    #[test]
    fn escape_clears_the_browser_filter_before_it_closes_the_browser() {
        let (mut a, _cfg, _files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('/'));
        type_text(&mut a, "zzz");
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.mode, Mode::Browse);
        assert_eq!(browser_names(&a).len(), 4);
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.mode, Mode::Normal);
    }

    #[test]
    fn escape_clears_a_kept_filter_before_it_closes_the_browser() {
        let (mut a, _cfg, _files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('/'));
        type_text(&mut a, "log");
        press(&mut a, KeyCode::Enter); // keep the filter
        assert_eq!(browser_names(&a), ["..", "a.log", "b.log"]);
        press(&mut a, KeyCode::Esc); // clears the filter
        assert_eq!(a.mode, Mode::Browse);
        assert_eq!(browser_names(&a).len(), 4);
        press(&mut a, KeyCode::Esc); // closes the browser
        assert_eq!(a.mode, Mode::Normal);
    }

    #[test]
    fn dot_shows_hidden_files() {
        let (mut a, _cfg, _files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('.'));
        assert!(browser_names(&a).contains(&".hidden.log".to_string()));
    }

    #[test]
    fn the_browser_opens_where_it_was_closed() {
        let (mut a, _cfg, files, _conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('j'));
        press(&mut a, KeyCode::Enter); // into sub
        press(&mut a, KeyCode::Esc);
        a.on_key(key('b'));
        assert_eq!(a.browser.as_ref().unwrap().dir, files.path().join("sub"));
    }

    #[test]
    fn the_browser_starts_in_the_directory_of_the_selected_source() {
        let files = tempfile::tempdir().unwrap();
        let conf = tempfile::tempdir().unwrap();
        let (mut a, _) = app_with_config(conf.path());
        a.add_files([files.path().join("x.log")], false);
        a.on_key(key('b'));
        assert_eq!(a.browser.as_ref().unwrap().dir, files.path());
    }

    #[test]
    fn a_checked_file_loads_again_at_the_next_start() {
        let (mut a, cfg, files, conf) = browse_setup();
        a.on_key(key('b'));
        a.on_key(key('j'));
        a.on_key(key('j'));
        a.on_key(key(' '));
        let (mut b, _) = app_with_config(conf.path());
        b.load_saved_sources();
        assert_eq!(b.sources.len(), 1);
        assert_eq!(b.sources[0].path, files.path().join("a.log"));
        assert!(b.sources[0].persisted);
        assert_eq!(config_paths(&cfg).len(), 1);
    }

    #[test]
    fn save_failure_is_reported_and_the_source_is_still_followed() {
        let (cfg, _) = Config::load(PathBuf::from("/nonexistent-dir-for-logtui/logtui.conf"));
        let (tx, _rx) = sync_channel(16);
        let mut a = App::new(100, 0, tx, cfg);
        a.spawn_tailers = false;
        add_with_plus(&mut a, Path::new("/var/log/x.log"));
        assert_eq!(a.sources.len(), 1);
        let m = a.message.as_deref().unwrap();
        assert!(m.contains("Could not save"), "{m}");
    }
}
