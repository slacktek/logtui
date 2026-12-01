//! Log levels, buffered lines and the filter.

use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Trace => "TRACE",
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

static LEVEL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(fatal|critical|crit|panic|error|err|warning|warn|notice|info|debug|dbg|trace)\b",
    )
    .expect("level regex is valid")
});

/// First level-looking word in the line, with its byte range.
pub fn detect_level(text: &str) -> Option<(Level, (usize, usize))> {
    let m = LEVEL_RE.find(text)?;
    let level = match m.as_str().to_ascii_lowercase().as_str() {
        "fatal" | "critical" | "crit" | "panic" | "error" | "err" => Level::Error,
        "warning" | "warn" => Level::Warn,
        "notice" | "info" => Level::Info,
        "debug" | "dbg" => Level::Debug,
        _ => Level::Trace,
    };
    Some((level, (m.start(), m.end())))
}

/// Strips ANSI escapes and control characters so a stray escape code in a log
/// can't mess up the screen. Tabs become four spaces.
pub fn sanitize(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub struct Entry {
    /// Grows with every line, so the buffer stays sorted by id.
    pub id: u64,
    pub source: usize,
    pub text: String,
    /// A line with no level word (a stack trace, say) gets the level of the
    /// previous line from the same source.
    pub level: Option<Level>,
    /// Byte range of the level word, when there is one.
    pub level_span: Option<(usize, usize)>,
}

pub struct Filter {
    pub pattern: String,
    pub literal: bool,
    pub invert: bool,
    pub min_level: Option<Level>,
    regex: Option<Regex>,
    pub error: Option<String>,
}

impl Filter {
    pub fn new() -> Self {
        Filter {
            pattern: String::new(),
            literal: false,
            invert: false,
            min_level: None,
            regex: None,
            error: None,
        }
    }

    /// Smart case: ignores case unless the pattern has an uppercase letter.
    /// If the pattern doesn't compile, the last good one stays active and the
    /// reason goes in `error`. That way the view doesn't flicker while you type.
    pub fn recompile(&mut self) {
        self.error = None;
        if self.pattern.is_empty() {
            self.regex = None;
            return;
        }
        let body = if self.literal {
            regex::escape(&self.pattern)
        } else {
            self.pattern.clone()
        };
        let prefix = if self.pattern.chars().any(char::is_uppercase) {
            ""
        } else {
            "(?i)"
        };
        match Regex::new(&format!("{prefix}{body}")) {
            Ok(re) => self.regex = Some(re),
            Err(e) => {
                let msg = e.to_string();
                self.error = Some(msg.lines().last().unwrap_or("invalid pattern").to_string());
            }
        }
    }

    pub fn accepts_text(&self, text: &str) -> bool {
        match &self.regex {
            None => true,
            Some(re) => re.is_match(text) != self.invert,
        }
    }

    pub fn accepts_level(&self, level: Option<Level>) -> bool {
        match (self.min_level, level) {
            (Some(min), Some(l)) => l >= min,
            _ => true,
        }
    }

    /// What to highlight. Nothing when inverted: the visible lines are the ones that don't match.
    pub fn highlight(&self) -> Option<&Regex> {
        if self.invert {
            None
        } else {
            self.regex.as_ref()
        }
    }

    pub fn cycle_level(&mut self) {
        self.min_level = match self.min_level {
            None => Some(Level::Debug),
            Some(Level::Debug) => Some(Level::Info),
            Some(Level::Info) => Some(Level::Warn),
            Some(Level::Warn) => Some(Level::Error),
            _ => None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_removes_escape_sequences() {
        assert_eq!(sanitize("\x1b[31mred\x1b[0m text"), "red text");
        assert_eq!(sanitize("a\x1b]0;title\x07b"), "ab");
        assert_eq!(sanitize("a\tb\r"), "a    b");
    }

    #[test]
    fn detects_levels() {
        let (l, span) = detect_level("2026-01-01 ERROR db down").unwrap();
        assert_eq!(l, Level::Error);
        assert_eq!(&"2026-01-01 ERROR db down"[span.0..span.1], "ERROR");
        assert_eq!(detect_level("level=warn msg=x").unwrap().0, Level::Warn);
        assert_eq!(detect_level("[debug] x").unwrap().0, Level::Debug);
        assert!(detect_level("plain text").is_none());
        assert!(detect_level("log_error_count 3").is_none());
    }

    #[test]
    fn filter_is_smart_case() {
        let mut f = Filter::new();
        f.pattern = "timeout".into();
        f.recompile();
        assert!(f.accepts_text("Connection TIMEOUT"));
        f.pattern = "Timeout".into();
        f.recompile();
        assert!(f.accepts_text("a Timeout b"));
        assert!(!f.accepts_text("a timeout b"));
    }

    #[test]
    fn filter_literal_and_invert() {
        let mut f = Filter::new();
        f.pattern = "a.b".into();
        f.literal = true;
        f.recompile();
        assert!(f.accepts_text("xa.by"));
        assert!(!f.accepts_text("xaxby"));
        f.invert = true;
        assert!(!f.accepts_text("xa.by"));
        assert!(f.accepts_text("xaxby"));
        assert!(f.highlight().is_none());
    }

    #[test]
    fn invalid_regex_keeps_previous_pattern() {
        let mut f = Filter::new();
        f.pattern = "foo".into();
        f.recompile();
        f.pattern = "foo(".into();
        f.recompile();
        assert!(f.error.is_some());
        assert!(f.accepts_text("foo"));
        assert!(!f.accepts_text("bar"));
    }

    #[test]
    fn level_filter_passes_unknown_level() {
        let mut f = Filter::new();
        f.min_level = Some(Level::Warn);
        assert!(f.accepts_level(None));
        assert!(f.accepts_level(Some(Level::Error)));
        assert!(!f.accepts_level(Some(Level::Info)));
    }
}
