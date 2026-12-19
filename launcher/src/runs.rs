//! The runs the launcher started, read back from their logs (`logs\run-<UTC stamp>.log`, see
//! `session.rs`): when each started, when its log was last written, and how it ended (the
//! `exit code:` line `process.rs` writes at the end). For the Play page's figures (play time,
//! last played) and the Tools page's list of runs.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// How a run ended, as its log says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Exit code 0.
    Clean,
    /// Another exit code: the game crashed or quit on an error.
    Crash(i32),
    /// Ended without a code (the process tree was ended).
    Stopped,
    /// No end in the log: still running, or started from a Desktop shortcut (not watched).
    Unknown,
}

impl End {
    /// In a few plain words.
    pub fn text(self) -> String {
        match self {
            End::Clean => "Clean exit".into(),
            End::Crash(c) => format!("Crashed (code 0x{:08X})", c as u32),
            End::Stopped => "Stopped".into(),
            End::Unknown => "End not recorded".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub path: PathBuf,
    /// When it started (seconds since 1970, UTC), from the log's name.
    pub started: u64,
    /// When its log was last written.
    pub last_write: Option<u64>,
    pub end: End,
}

impl Run {
    /// How long it ran (from the start to the log's last write), when known.
    pub fn duration(&self) -> Option<u64> {
        self.last_write.map(|w| w.saturating_sub(self.started))
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm, as `state::stamp`'s inverse).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYYMMDD-HHMMSS` (as `state::stamp` writes it, UTC) as seconds since 1970.
pub fn parse_stamp(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if !s.is_ascii()
        || b.len() != 15
        || b[8] != b'-'
        || !s[..8].bytes().chain(s[9..].bytes()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, n(4..6)?, n(6..8)?);
    let secs = days * 86_400 + n(9..11)? * 3600 + n(11..13)? * 60 + n(13..15)?;
    u64::try_from(secs).ok()
}

/// How a log ends: its last `exit code:` line.
pub fn end_of(tail: &str) -> End {
    match tail.lines().rev().find_map(|l| l.trim().strip_prefix("exit code: ")) {
        Some("None") => End::Stopped,
        Some(v) => match v
            .strip_prefix("Some(")
            .and_then(|v| v.strip_suffix(')'))
            .and_then(|v| v.parse::<i32>().ok())
        {
            Some(0) => End::Clean,
            Some(c) => End::Crash(c),
            None => End::Unknown,
        },
        None => End::Unknown,
    }
}

/// The last few KB of a file, as text.
fn tail(p: &Path) -> String {
    let Ok(mut f) = std::fs::File::open(p) else {
        return String::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(4096)));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// The runs in a logs folder, newest first.
pub fn list(dir: &Path) -> Vec<Run> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Run> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?.to_owned();
            let stamp = name.strip_prefix("run-")?.strip_suffix(".log")?;
            let started = parse_stamp(stamp)?;
            let last_write = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            let end = end_of(&tail(&path));
            Some(Run {
                path,
                started,
                last_write,
                end,
            })
        })
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.started));
    out
}

/// The time played in all the runs the logs still hold (each counted up to a day).
pub fn play_time(runs: &[Run]) -> u64 {
    runs.iter().filter_map(Run::duration).map(|d| d.min(86_400)).sum()
}

/// A length of time in words: "1 h 12 min", "6 min", "40 s".
pub fn duration_text(secs: u64) -> String {
    let (h, m) = (secs / 3600, secs % 3600 / 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min")
    } else {
        format!("{secs} s")
    }
}

/// How long ago a moment was, in words: "just now", "25 min ago", "3 h ago", "2 days ago".
pub fn ago(then: u64, now: u64) -> String {
    let d = now.saturating_sub(then);
    match d {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", d / 60),
        3600..86_400 => format!("{} h ago", d / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", d / 86_400),
    }
}

/// A log's lines kept for the viewer (the newest `max`).
pub fn read_lines(p: &Path, max: usize) -> Vec<String> {
    let text = std::fs::read(p)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(max);
    lines[from..].iter().map(|l| (*l).to_owned()).collect()
}

/// Whether a log line reads as an error / a warning (the viewer's colours and filter).
pub fn is_error(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("error") || l.contains("panicked") || l.contains("failed")
}

pub fn is_warning(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains(" warn") || l.contains("warning")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_reads_back() {
        assert_eq!(parse_stamp("19700101-000000"), Some(0));
        assert_eq!(parse_stamp("20000301-000001"), Some(951_868_801));
        assert_eq!(parse_stamp("2026120-1234567"), None);
        let now = crate::state::now();
        let back = parse_stamp(&crate::state::stamp()).unwrap();
        assert!(back.abs_diff(now) <= 2);
    }

    #[test]
    fn the_end_is_read_from_the_last_exit_line() {
        assert_eq!(end_of("a\nexit code: Some(0)\n"), End::Clean);
        assert_eq!(end_of("exit code: Some(-1073741819)"), End::Crash(-1_073_741_819));
        assert_eq!(end_of("x\nexit code: None\n"), End::Stopped);
        assert_eq!(end_of("still going"), End::Unknown);
    }

    #[test]
    fn times_in_words() {
        assert_eq!(duration_text(4320), "1 h 12 min");
        assert_eq!(duration_text(360), "6 min");
        assert_eq!(ago(100, 130), "just now");
        assert_eq!(ago(0, 3 * 3600 + 5), "3 h ago");
        assert_eq!(ago(0, 5 * 86_400), "5 days ago");
    }

    #[test]
    fn durations_and_ages_cover_seconds_and_yesterday_boundaries() {
        assert_eq!(duration_text(0), "0 s");
        assert_eq!(duration_text(40), "40 s");
        assert_eq!(duration_text(60), "1 min");
        assert_eq!(duration_text(3600), "1 h 00 min");
        assert_eq!(ago(100, 100), "just now");
        assert_eq!(ago(100, 160), "1 min ago");
        assert_eq!(ago(100, 100 + 3599), "59 min ago");
        assert_eq!(ago(100, 100 + 3600), "1 h ago");
        assert_eq!(ago(100, 100 + 86_400), "yesterday");
        assert_eq!(ago(100, 100 + 172_799), "yesterday");
        assert_eq!(ago(100, 100 + 172_800), "2 days ago");
        assert_eq!(ago(100, 50), "just now");
    }

    #[test]
    fn log_lines_are_classified_as_errors_or_warnings() {
        for line in ["error: boom", "thread panicked", "failed to load", "ERROR"] {
            assert!(is_error(line), "{line}");
        }
        assert!(!is_error("all good"));
        for line in ["a warn here", "warning: y", "Warning!"] {
            assert!(is_warning(line), "{line}");
        }
        assert!(!is_warning("all good"));
    }

    #[test]
    fn runs_are_listed_newest_first() {
        let d = std::env::temp_dir().join(format!("vx-runs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("run-20261210-100000.log"), "> x\nexit code: Some(0)\n").unwrap();
        std::fs::write(d.join("run-20261212-100000.log"), "> x\nexit code: Some(3)\n").unwrap();
        std::fs::write(d.join("revive-report-1.zip"), "z").unwrap();
        let runs = list(&d);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].end, End::Crash(3));
        assert_eq!(runs[1].end, End::Clean);
        let _ = std::fs::remove_dir_all(&d);
    }
}
