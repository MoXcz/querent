// Copyright 2026 JetSquirrel
// Adapted from DuckLocal/src/crash.rs (Apache-2.0)

//! A size-rotated log in `<config>/logs`, and a crash report the next launch offers.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex};
use gpui_kit::{App, IntoElement as _, ParentElement as _, Styled as _, Window};
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

const LOG_FILE: &str = "querent.log";
/// A log file is rotated once it reaches this size.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// Rotated logs kept beside the current one: `querent.1.log` (newest) and up.
const KEPT_LOGS: usize = 3;
const REPORT_PREFIX: &str = "crash-";
const PENDING_MARKER: &str = "crash.pending";
/// How many crash reports are kept, newest first.
const KEPT_REPORTS: usize = 5;
/// How much of the log's end a crash report copies.
const TAIL_BYTES: u64 = 64 * 1024;
const TAIL_LINES: usize = 200;
/// Dependencies at `warn`: `tokio_postgres` logs server notices, which can hold data, at `info`.
const FILE_FILTER: &str = "warn,querent=info,sql_db=info,sql_config=info,sql_lsp=info,sql_text=info,sql_dbt=info,sql_iceberg=info,mssql_tds=off";

static LOGS_DIR: OnceLock<PathBuf> = OnceLock::new();

/// A log folder that cannot be made costs the file, never the launch.
pub fn init(config_dir: Option<&Path>) {
    let stderr_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,mssql_tds=off"));
    let dir = config_dir
        .map(|config| config.join("logs"))
        .filter(|dir| fs::create_dir_all(dir).is_ok());
    let file = dir.as_deref().and_then(|dir| RotatingLog::open(dir).ok());
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(stderr_filter))
        .with(file.map(|file| {
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(Mutex::new(file))
                .with_filter(tracing_subscriber::EnvFilter::new(FILE_FILTER))
        }))
        .init();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "Querent started");
    if let Some(dir) = dir {
        prune_reports(&dir, KEPT_REPORTS);
        install_hook(dir.clone());
        LOGS_DIR.set(dir).ok();
    }
}

/// The current log file, appended to and rotated once it reaches `MAX_LOG_BYTES`.
struct RotatingLog {
    dir: PathBuf,
    file: Option<File>,
    written: u64,
}

impl RotatingLog {
    fn open(dir: &Path) -> io::Result<Self> {
        let file = open_append(&dir.join(LOG_FILE))?;
        let written = file.metadata()?.len();
        Ok(Self {
            dir: dir.to_path_buf(),
            file: Some(file),
            written,
        })
    }

    fn rotate(&mut self) {
        // Windows cannot rename an open file.
        self.file = None;
        let path = self.dir.join(LOG_FILE);
        self.file = if rotate_logs(&self.dir, KEPT_LOGS) {
            open_append(&path).ok()
        } else {
            // A log that cannot move starts over, so it never grows past the limit.
            File::create(&path).ok()
        };
        self.written = 0;
    }
}

impl Write for RotatingLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.written > 0 && self.written + bytes.len() as u64 > MAX_LOG_BYTES {
            self.rotate();
        }
        // A log that could not be reopened drops lines instead of failing every event.
        let Some(file) = self.file.as_mut() else {
            return Ok(bytes.len());
        };
        let count = file.write(bytes)?;
        self.written += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), File::flush)
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    owner_only(OpenOptions::new().create(true).append(true)).open(path)
}

fn rotated_name(index: usize) -> String {
    format!("querent.{index}.log")
}

/// Shifts `querent.N.log` up one and returns whether `querent.log` moved.
fn rotate_logs(dir: &Path, keep: usize) -> bool {
    // To stderr, not tracing: this runs inside the log writer.
    let report = |result: io::Result<()>| match result {
        Ok(()) => true,
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!("querent: could not rotate the log: {error}");
            }
            false
        }
    };
    report(fs::remove_file(dir.join(rotated_name(keep))));
    for index in (1..keep).rev() {
        report(fs::rename(
            dir.join(rotated_name(index)),
            dir.join(rotated_name(index + 1)),
        ));
    }
    report(fs::rename(dir.join(LOG_FILE), dir.join(rotated_name(1))))
}

fn install_hook(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        let thread = std::thread::current();
        let report = report_text(&Report {
            message: &redact(&panic_message(info.payload())),
            location: info.location().map(ToString::to_string).as_deref(),
            thread: thread.name().unwrap_or("unnamed"),
            backtrace: &std::backtrace::Backtrace::force_capture().to_string(),
            log_tail: &log_tail(&dir),
        });
        // A second thread panicking in the same millisecond takes the next free name.
        let written = (millis..millis + 100).find_map(|stamp| {
            let name = format!("{REPORT_PREFIX}{stamp}.log");
            write_new_owner_only(&dir.join(&name), report.as_bytes())
                .ok()
                .map(|()| name)
        });
        // A report written without its marker is still on disk to find.
        if let Some(name) = written
            && let Err(error) = write_owner_only(&dir.join(PENDING_MARKER), name.as_bytes())
        {
            eprintln!("could not mark the crash report: {error}");
        }
        previous(info);
    }));
}

fn write_new_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    owner_only(OpenOptions::new().write(true).create_new(true))
        .open(path)?
        .write_all(bytes)
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    owner_only(OpenOptions::new().write(true).create(true).truncate(true))
        .open(path)?
        .write_all(bytes)
}

fn owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_owned())
}

/// Cuts at the first `: ` and hides `` `quoted` `` spans, where `unwrap` and slicing panics put values that may be SQL.
fn redact(message: &str) -> String {
    let end = [message.find(": "), message.find('\n')]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(message.len());
    let message = message.get(..end).unwrap_or(message);
    let mut redacted = String::with_capacity(message.len());
    for (index, part) in message.split('`').enumerate() {
        if index % 2 == 0 {
            redacted.push_str(part);
        } else {
            redacted.push_str("`…`");
        }
    }
    redacted
}

/// Reads the rotated file too, in case the current one was just started.
fn log_tail(dir: &Path) -> String {
    let mut text = String::new();
    for name in [rotated_name(1), LOG_FILE.to_owned()] {
        if let Some(tail) = file_tail(&dir.join(name), TAIL_BYTES) {
            text.push_str(&tail);
        }
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    lines.get(start..).unwrap_or_default().join("\n")
}

fn file_tail(path: &Path, bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    // One byte early, so a tail that starts on a line's first byte keeps that line.
    let start = length.saturating_sub(bytes + 1);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer).ok()?;
    let text = String::from_utf8_lossy(&buffer).into_owned();
    // A tail that starts mid-file starts mid-line; drop the partial line.
    Some(if start > 0 {
        text.split_once('\n')
            .map_or_else(String::new, |(_, rest)| rest.to_owned())
    } else {
        text
    })
}

struct Report<'a> {
    message: &'a str,
    location: Option<&'a str>,
    thread: &'a str,
    backtrace: &'a str,
    log_tail: &'a str,
}

/// The first line is the panic message, which the next launch shows.
fn report_text(report: &Report<'_>) -> String {
    let mut text = String::new();
    // Writing to a String cannot fail.
    writeln!(text, "{}", report.message).ok();
    writeln!(text).ok();
    writeln!(text, "location: {}", report.location.unwrap_or("unknown")).ok();
    writeln!(text, "thread: {}", report.thread).ok();
    writeln!(text, "version: {}", env!("CARGO_PKG_VERSION")).ok();
    writeln!(
        text,
        "os: {} {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
    .ok();
    writeln!(text).ok();
    writeln!(text, "{}", report.backtrace).ok();
    writeln!(text, "--- last lines of {LOG_FILE} ---").ok();
    writeln!(text, "{}", report.log_tail).ok();
    text
}

/// A crash the last run left a report for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CrashReport {
    path: PathBuf,
    /// The panic message: the report's first line.
    summary: String,
}

/// The report of a crash not yet offered, once: the marker goes with it.
fn take_pending_in(dir: &Path) -> Option<CrashReport> {
    let marker = dir.join(PENDING_MARKER);
    let named = fs::read_to_string(&marker).ok()?;
    if let Err(error) = fs::remove_file(&marker) {
        tracing::warn!(%error, "could not remove the crash marker");
    }
    let name = named.trim();
    // Only a report in this folder, whatever the marker says.
    if !name.starts_with(REPORT_PREFIX) || name.contains(['/', '\\']) {
        return None;
    }
    let path = dir.join(name);
    let summary = fs::read_to_string(&path)
        .ok()?
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    Some(CrashReport { path, summary })
}

/// Removes all but the newest `keep` reports. Their names carry the time.
fn prune_reports(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut reports: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let seconds = name
                .strip_prefix(REPORT_PREFIX)?
                .strip_suffix(".log")?
                .parse()
                .ok()?;
            Some((seconds, entry.path()))
        })
        .collect();
    reports.sort();
    let excess = reports.len().saturating_sub(keep);
    for (_, path) in reports.into_iter().take(excess) {
        if let Err(error) = fs::remove_file(path) {
            tracing::debug!(%error, "could not remove an old crash report");
        }
    }
}

/// Identifies the crash notification.
struct CrashNotice;

/// Call once the window is open: it reads the disk and removes the marker.
pub fn show_pending(window: &mut Window, cx: &mut App) {
    let Some(report) = LOGS_DIR.get().and_then(|dir| take_pending_in(dir)) else {
        return;
    };
    let path = report.path;
    let note = Notification::error(format!(
        "Querent stopped unexpectedly last time: {}",
        report.summary
    ))
    .title("Crash report")
    .id::<CrashNotice>()
    .autohide(false)
    .content(move |_, _, cx| {
        let toast = cx.weak_entity();
        let open_path = path.clone();
        let delete_path = path.clone();
        h_flex()
            .gap_2()
            .pt_2()
            .child(
                Button::new("open-crash-report")
                    .small()
                    .primary()
                    .label("Open report")
                    .on_click(move |_, _, cx| cx.open_with_system(&open_path)),
            )
            .child(
                Button::new("delete-crash-report")
                    .small()
                    .ghost()
                    .label("Delete")
                    .on_click(move |_, window, cx| {
                        if let Err(error) = fs::remove_file(&delete_path) {
                            tracing::warn!(%error, "could not delete the crash report");
                        }
                        let closed = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
                        if let Err(error) = closed {
                            tracing::debug!(%error, "notification closed before Delete");
                        }
                    }),
            )
            .into_any_element()
    });
    window.push_notification(note, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("querent_crash_{label}_{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_pending_crash_is_offered_once_with_its_first_line() {
        let dir = temp_dir("pending");
        let report = Report {
            message: "index out of bounds",
            location: Some("src/a.rs:1:2"),
            thread: "main",
            backtrace: "",
            log_tail: "a line",
        };
        fs::write(dir.join("crash-5.log"), report_text(&report)).unwrap();
        fs::write(dir.join(PENDING_MARKER), "crash-5.log").unwrap();
        assert_eq!(
            take_pending_in(&dir),
            Some(CrashReport {
                path: dir.join("crash-5.log"),
                summary: "index out of bounds".into()
            })
        );
        assert_eq!(take_pending_in(&dir), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_marker_naming_another_folder_is_ignored() {
        let dir = temp_dir("marker");
        fs::write(dir.join(PENDING_MARKER), "../crash-5.log").unwrap();
        assert_eq!(take_pending_in(&dir), None);
        assert!(!dir.join(PENDING_MARKER).exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_the_newest_reports_are_kept() {
        let dir = temp_dir("prune");
        for seconds in [30, 100, 9, 2000] {
            fs::write(dir.join(format!("crash-{seconds}.log")), "x").unwrap();
        }
        fs::write(dir.join(LOG_FILE), "x").unwrap();
        prune_reports(&dir, 2);
        assert_eq!(names(&dir), ["crash-100.log", "crash-2000.log", LOG_FILE]);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_log_rotates_by_size_and_keeps_a_few() {
        let dir = temp_dir("rotate");
        let mut log = RotatingLog::open(&dir).unwrap();
        let line = vec![b'x'; 1024 * 1024];
        for _ in 0..12 {
            log.write_all(&line).unwrap();
        }
        drop(log);
        assert_eq!(
            names(&dir),
            ["querent.1.log", "querent.2.log", "querent.3.log", LOG_FILE]
        );
        for name in names(&dir) {
            assert!(fs::metadata(dir.join(name)).unwrap().len() <= MAX_LOG_BYTES);
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_tail_spans_the_rotated_log_and_drops_a_partial_line() {
        let dir = temp_dir("tail");
        fs::write(dir.join(rotated_name(1)), "old 1\nold 2\n").unwrap();
        fs::write(dir.join(LOG_FILE), "new 1\n").unwrap();
        assert_eq!(log_tail(&dir), "old 1\nold 2\nnew 1");
        fs::write(dir.join(LOG_FILE), "partial line\nwhole line\n").unwrap();
        assert_eq!(
            file_tail(&dir.join(LOG_FILE), 11).as_deref(),
            Some("whole line\n")
        );
        assert_eq!(
            file_tail(&dir.join(LOG_FILE), 13).as_deref(),
            Some("whole line\n")
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_panic_writes_a_report_with_the_log_tail_and_a_marker() {
        let dir = temp_dir("hook");
        fs::write(dir.join(LOG_FILE), "INFO querent started\n").unwrap();
        install_hook(dir.clone());
        let panicked = std::thread::Builder::new()
            .name("crash-test".into())
            .spawn(|| panic!("slice of `select secret`"))
            .unwrap()
            .join();
        drop(std::panic::take_hook());
        assert!(panicked.is_err());
        let report = take_pending_in(&dir).unwrap();
        assert_eq!(report.summary, "slice of `…`");
        assert!(report.path.starts_with(&dir));
        let text = fs::read_to_string(&report.path).unwrap();
        assert!(text.contains("thread: crash-test"));
        assert!(text.contains("INFO querent started"));
        assert!(!text.contains("select secret"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_panic_message_keeps_no_values() {
        assert_eq!(
            redact(
                "byte index 3 is not a char boundary; it is inside 'é' (bytes 2..4) of `select 'é'`"
            ),
            "byte index 3 is not a char boundary; it is inside 'é' (bytes 2..4) of `…`"
        );
        // The standard library's wording; panicking here would race the hook test.
        assert_eq!(
            redact("called `Result::unwrap()` on an `Err` value: \"select password from users\""),
            "called `…` on an `…` value"
        );
        assert_eq!(
            redact("assertion `left == right` failed\n  left: 1\n right: 2"),
            "assertion `…` failed"
        );
        assert_eq!(redact("a `b` c `d"), "a `…` c `…`");
        assert_eq!(redact("no quotes"), "no quotes");
    }
}
