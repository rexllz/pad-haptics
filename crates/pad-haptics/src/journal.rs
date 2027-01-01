//! A record of everything sent to and received from a controller, one JSON object per line.
//!
//! The point is to be able to say afterwards what was done to a device, without having watched
//! it. Nothing is written that identifies the machine or the person.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// A handle on one journal file. Clones write to the same file, so a run that opens a device
/// more than once still leaves one record.
#[derive(Clone)]
pub struct Journal {
    out: Arc<Mutex<Option<BufWriter<File>>>>,
    path: Option<PathBuf>,
    start: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Written to the device.
    Tx,
    /// Read from the device.
    Rx,
}

impl Journal {
    /// Start a journal for one run of `command`. A journal that cannot be created is replaced
    /// by one that drops everything, with a warning: the run itself still works.
    pub fn create(command: &str) -> Journal {
        let start = Instant::now();
        let Some(dir) = state_dir() else {
            eprintln!("warning: no home directory, journal disabled");
            return Journal::with(None, None, start);
        };
        let name = format!("{}-{command}", utc_stamp(SystemTime::now()));
        match fs::create_dir_all(&dir).and_then(|_| unused(&dir, &name)) {
            Ok((file, path)) => {
                let mut journal = Journal::with(Some(BufWriter::new(file)), Some(path), start);
                journal.note("start", &format!("pad-haptics {} {command}", env!("CARGO_PKG_VERSION")));
                journal
            }
            Err(err) => {
                eprintln!("warning: cannot write a journal in {}: {err}; journal disabled", dir.display());
                Journal::with(None, None, start)
            }
        }
    }

    fn with(out: Option<BufWriter<File>>, path: Option<PathBuf>, start: Instant) -> Journal {
        Journal { out: Arc::new(Mutex::new(out)), path, start }
    }

    /// A journal in a file of the caller's choosing, for tests that read back what was noted.
    #[cfg(test)]
    pub fn at(path: &Path) -> Journal {
        let file = File::create(path).unwrap();
        Journal::with(Some(BufWriter::new(file)), Some(path.to_path_buf()), Instant::now())
    }

    /// A journal that drops everything.
    pub fn off() -> Journal {
        Journal::with(None, None, Instant::now())
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Milliseconds since the journal was started.
    pub fn elapsed_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// Record one report. Trailing zero bytes are left out of `hex`; `len` is the real length.
    pub fn frame(&mut self, dir: Dir, name: &str, bytes: &[u8], note: &str) {
        let kind = match dir {
            Dir::Tx => "tx",
            Dir::Rx => "rx",
        };
        let used = bytes.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1).max(2).min(bytes.len());
        let hex = bytes[..used].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
        let mut line = format!(
            "{{\"t_ms\":{:.1},\"kind\":\"{kind}\",\"name\":{},\"len\":{},\"hex\":\"{hex}\"",
            self.elapsed_ms(),
            quote(name),
            bytes.len()
        );
        if !note.is_empty() {
            line.push_str(&format!(",\"note\":{}", quote(note)));
        }
        line.push('}');
        self.write(&line);
    }

    /// Record something that is not a report: a step of a procedure, a measurement, a verdict.
    pub fn note(&mut self, name: &str, note: &str) {
        let line = format!(
            "{{\"t_ms\":{:.1},\"kind\":\"note\",\"name\":{},\"note\":{}}}",
            self.elapsed_ms(),
            quote(name),
            quote(note)
        );
        self.write(&line);
    }

    /// Record numbers that belong together, each under its name and as a whole number: one
    /// moment of something that is followed over time.
    pub fn values(&mut self, name: &str, values: &[(&str, f32)]) {
        let mut line =
            format!("{{\"t_ms\":{:.1},\"kind\":\"values\",\"name\":{}", self.elapsed_ms(), quote(name));
        for (key, value) in values {
            // Adding nothing turns a rounded "-0" into "0".
            let value = if value.is_finite() { value.round() + 0.0 } else { 0.0 };
            line.push_str(&format!(",{}:{value:.0}", quote(key)));
        }
        line.push('}');
        self.write(&line);
    }

    fn write(&mut self, line: &str) {
        // A writer that panicked mid-line cannot make the next line worse.
        let mut out = self.out.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(file) = out.as_mut() {
            // Flushed line by line, so the record survives being killed.
            if writeln!(file, "{line}").and_then(|_| file.flush()).is_err() {
                eprintln!("warning: journal write failed, journal disabled");
                *out = None;
            }
        }
    }
}

/// `$XDG_STATE_HOME/pad-haptics/journal`, or the default the XDG base directory specification
/// gives for it.
fn state_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".local/state"),
    };
    Some(base.join("pad-haptics/journal"))
}

/// A JSON string literal.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `YYYYMMDD-HHMMSS` in UTC.
fn utc_stamp(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let rest = secs % 86_400;
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// Days since 1970-01-01 to a calendar date (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Create a file for `name` that nobody else writes to. Two runs can start in the same second,
/// one for each controller, and the later one gets a number.
fn unused(dir: &Path, name: &str) -> io::Result<(File, PathBuf)> {
    for number in 1..100 {
        let path = match number {
            1 => dir.join(format!("{name}.jsonl")),
            _ => dir.join(format!("{name}-{number}.jsonl")),
        };
        match File::create_new(&path) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made.map(|file| (file, path)),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn values_are_whole_numbers_under_their_names() {
        let path = std::env::temp_dir().join(format!("pad-haptics-values-{}.jsonl", std::process::id()));
        let mut journal = Journal::at(&path);
        journal.values(
            "tick",
            &[("loud", -6.4), ("left-grip", 79.6), ("odd \"name\"", -0.2), ("none", f32::NAN)],
        );
        journal.values("tick", &[]);
        drop(journal);
        let record = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let lines: Vec<&str> = record.lines().collect();
        assert_eq!(lines.len(), 2);
        let (head, rest) = lines[0].split_once(",\"kind\"").unwrap();
        assert!(head.starts_with("{\"t_ms\":"), "{head}");
        assert_eq!(
            rest,
            ":\"values\",\"name\":\"tick\",\"loud\":-6,\"left-grip\":80,\"odd \\\"name\\\"\":0,\"none\":0}"
        );
        assert!(lines[1].ends_with("\"kind\":\"values\",\"name\":\"tick\"}"), "{}", lines[1]);
    }

    #[test]
    fn quotes_json_strings() {
        assert_eq!(quote("plain"), "\"plain\"");
        assert_eq!(quote("a\"b\\c\nd\te"), "\"a\\\"b\\\\c\\nd\\te\"");
        assert_eq!(quote("\u{1}"), "\"\\u0001\"");
        assert_eq!(quote("震动"), "\"震动\"");
    }

    #[test]
    fn converts_days_to_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(59), (1970, 3, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(20_815), (2026, 12, 28));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn stamps_in_utc() {
        let t = UNIX_EPOCH + Duration::from_secs(20_815 * 86_400 + 19 * 3600 + 4 * 60 + 5);
        assert_eq!(utc_stamp(t), "20261228-190405");
    }

    #[test]
    fn writes_one_object_per_line() {
        let path =
            std::env::temp_dir().join(format!("pad-haptics-journal-test-{}.jsonl", std::process::id()));
        let file = File::create(&path).unwrap();
        let mut j = Journal::with(Some(BufWriter::new(file)), Some(path.clone()), Instant::now());
        let mut other = j.clone();
        let mut frame = [0u8; 64];
        frame[..4].copy_from_slice(&[0x02, 0x16, 0xFF, 0x00]);
        j.frame(Dir::Tx, "vibrate", &frame, "left grip");
        j.frame(Dir::Rx, "status", &[0x02, 0x15, 0x00, 0x00], "");
        other.note("step", "say \"hi\"");
        drop(j);
        drop(other);
        let text = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains(
            "\"kind\":\"tx\",\"name\":\"vibrate\",\"len\":64,\"hex\":\"02 16 ff\",\"note\":\"left grip\"}"
        ));
        // At least the report id and the header are always shown.
        assert!(lines[1].ends_with("\"kind\":\"rx\",\"name\":\"status\",\"len\":4,\"hex\":\"02 15\"}"));
        assert!(lines[2].ends_with("\"kind\":\"note\",\"name\":\"step\",\"note\":\"say \\\"hi\\\"\"}"));
        assert!(lines.iter().all(|l| l.starts_with("{\"t_ms\":")));
    }

    #[test]
    fn runs_that_start_in_the_same_second_get_a_file_each() {
        let dir = std::env::temp_dir().join(format!("pad-haptics-journal-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (mut first, one) = unused(&dir, "now-listen").unwrap();
        let (_second, two) = unused(&dir, "now-listen").unwrap();
        first.write_all(b"kept").unwrap();
        assert_ne!(one, two);
        assert_eq!(fs::read(&one).unwrap(), b"kept");
        fs::remove_dir_all(&dir).unwrap();
    }
}
