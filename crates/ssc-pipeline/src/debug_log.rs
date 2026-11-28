//! Debug log on disk: `<dir>/<YYYY-MM-DD>.jsonl` (UTC day, `~/.ssc/logs`), kept [`KEEP_DAYS`] days.
//!
//! Two kinds of line:
//! - `{"kind":"log", …}`: every `logbus` line (the same operational lines as stderr and the
//!   phone's Logs tab), so they survive when the agent isn't run from a terminal.
//! - `{"kind":"answer", …}`: one [`DebugAnswer`] per answer: how it ended, every model route
//!   tried with its outcome, error and timing, and the request's size. The phone only gets a
//!   one-line summary of this (see `pipeline::run_answer`).
//!
//! Same privacy rule as `logbus`: no prompt, transcript, screen or answer text, only sizes,
//! ids and error kinds. The router's errors keep provider status and error codes, not bodies.
//!
//! Writes go through a channel to one writer thread, so callers never block on the disk. The
//! writer and the `logbus` forwarder live for the whole process: [`init`] is idempotent, since
//! the agent rebuilds the pipeline (and calls it again) when settings change.

use serde::Serialize;
use ssc_core::decision::Tier;
use ssc_core::protocol::{AnswerFormat, LogEntry, Mode, Trigger};
use ssc_core::timing::daily_file;
use ssc_router::Attempt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};
use uuid::Uuid;

/// Days of files kept; older ones are deleted at start-up.
pub const KEEP_DAYS: u64 = 14;
const DAY_MS: u64 = 86_400_000;

/// How an answer ended, for the debug log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugEnd {
    Done,
    /// Cancelled by the user, a newer answer, or the session ending.
    Cancelled,
    Error,
    /// A speculative answer failed before the decision confirmed it; started again.
    Restarted,
    /// The answer task panicked.
    Panicked,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugAnswer {
    pub t: u64,
    pub answer_id: Uuid,
    pub end: DebugEnd,
    /// The final error (`end` = error / restarted / panicked).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The model the phone was told answered (after any failover).
    pub model: String,
    pub mode: Mode,
    pub trigger: Trigger,
    pub format: AnswerFormat,
    pub tier: Tier,
    /// Started while the decision was still running (H2).
    pub speculative: bool,
    pub shorter: bool,
    pub images: usize,
    pub image_bytes: usize,
    /// The router's own estimate (what budgets reserve).
    pub prompt_tokens_est: u32,
    pub max_tokens: u32,
    /// From the model request to the end.
    pub total_ms: u64,
    /// Whether any delta reached the phone.
    pub first_token: bool,
    pub attempts: Vec<Attempt>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Line<'a> {
    Log(&'a LogEntry),
    Answer(&'a DebugAnswer),
}

enum Msg {
    Log(LogEntry),
    Answer(Box<DebugAnswer>),
}

impl Msg {
    fn t(&self) -> u64 {
        match self {
            Msg::Log(e) => e.t,
            Msg::Answer(a) => a.t,
        }
    }
}

static TX: OnceLock<Sender<Msg>> = OnceLock::new();

/// Start writing to `dir` (once per process; later calls do nothing). Deletes files older than
/// [`KEEP_DAYS`] and writes the `logbus` backlog first, so start-up lines aren't lost.
pub fn init(dir: PathBuf, now_ms: u64) {
    TX.get_or_init(|| {
        prune(&dir, now_ms);
        let (tx, rx) = channel::<Msg>();
        let mut w = DailyWriter::new(dir);
        let spawned = std::thread::Builder::new().name("ssc-debug-log".into()).spawn(move || {
            for m in rx {
                if let Err(e) = w.write(&m) {
                    eprintln!("[ssc-pipeline] debug log write failed: {e}");
                }
            }
        });
        if let Err(e) = spawned {
            eprintln!("[ssc-pipeline] debug log thread failed to start: {e}");
        }
        // Subscribe before taking the backlog; a line landing in both is skipped below.
        let mut feed = ssc_core::logbus::subscribe();
        let backlog = ssc_core::logbus::backlog();
        for e in &backlog {
            let _ = tx.send(Msg::Log(e.clone()));
        }
        let ftx = tx.clone();
        let _ = std::thread::Builder::new().name("ssc-debug-log-feed".into()).spawn(move || {
            use tokio::sync::broadcast::error::RecvError;
            let mut catching_up = !backlog.is_empty();
            loop {
                match feed.blocking_recv() {
                    Ok(e) => {
                        if catching_up && backlog.contains(&e) {
                            continue;
                        }
                        catching_up = false;
                        if ftx.send(Msg::Log(e)).is_err() {
                            return;
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        let text = format!("debug log missed {n} log lines (burst)");
                        let e = LogEntry {
                            t: now(),
                            level: ssc_core::protocol::LogLevel::Warn,
                            source: "ssc-pipeline".into(),
                            text,
                        };
                        let _ = ftx.send(Msg::Log(e));
                    }
                    Err(RecvError::Closed) => return,
                }
            }
        });
        tx
    });
}

/// Queue one answer record (dropped if [`init`] never ran, e.g. in tests).
pub fn record_answer(r: DebugAnswer) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Msg::Answer(Box::new(r)));
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Delete `<dir>/YYYY-MM-DD.jsonl` files older than [`KEEP_DAYS`] (by file name, not mtime).
pub fn prune(dir: &Path, now_ms: u64) {
    let oldest_kept = daily_file(dir, now_ms.saturating_sub((KEEP_DAYS - 1) * DAY_MS));
    let Some(oldest_kept) = oldest_kept.file_name().and_then(|n| n.to_str()).map(str::to_string) else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        // Only our own files: "YYYY-MM-DD.jsonl".
        let ours = name.len() == oldest_kept.len()
            && name.ends_with(".jsonl")
            && name.as_bytes()[..10]
                .iter()
                .enumerate()
                .all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() });
        if ours && name < oldest_kept.as_str() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Appends lines to the file of each line's own UTC day, keeping today's file open.
struct DailyWriter {
    dir: PathBuf,
    open: Option<(PathBuf, BufWriter<File>)>,
}

impl DailyWriter {
    fn new(dir: PathBuf) -> Self {
        Self { dir, open: None }
    }

    fn write(&mut self, m: &Msg) -> std::io::Result<()> {
        let path = daily_file(&self.dir, m.t());
        if self.open.as_ref().is_none_or(|(p, _)| *p != path) {
            std::fs::create_dir_all(&self.dir)?;
            let f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
            self.open = Some((path, BufWriter::new(f)));
        }
        let (_, f) = self.open.as_mut().expect("opened above");
        let line = match m {
            Msg::Log(e) => Line::Log(e),
            Msg::Answer(a) => Line::Answer(a),
        };
        serde_json::to_writer(&mut *f, &line).map_err(std::io::Error::other)?;
        f.write_all(b"\n")?;
        f.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssc_core::protocol::LogLevel;
    use ssc_router::AttemptOutcome;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ssc-debug-log-{name}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    // 2026-11-27T12:00:00Z
    const T: u64 = 1_795_788_000_000;

    fn record(t: u64) -> DebugAnswer {
        DebugAnswer {
            t,
            answer_id: Uuid::nil(),
            end: DebugEnd::Error,
            error: Some("unavailable: connect failed".into()),
            model: "groq/qwen".into(),
            mode: Mode::Cloud,
            trigger: Trigger::Hotkey,
            format: AnswerFormat::Screen,
            tier: Tier::Fast,
            speculative: false,
            shorter: false,
            images: 1,
            image_bytes: 180_000,
            prompt_tokens_est: 2400,
            max_tokens: 400,
            total_ms: 2600,
            first_token: false,
            attempts: vec![],
        }
    }

    #[test]
    fn lines_are_tagged_and_split_by_utc_day() {
        let dir = tmp("write");
        let mut w = DailyWriter::new(dir.clone());
        let log =
            LogEntry { t: T, level: LogLevel::Error, source: "ssc-pipeline".into(), text: "answer x failed".into() };
        w.write(&Msg::Log(log)).unwrap();
        w.write(&Msg::Answer(Box::new(record(T + 1)))).unwrap();
        w.write(&Msg::Answer(Box::new(record(T + DAY_MS)))).unwrap();

        let day1 = std::fs::read_to_string(dir.join("2026-11-27.jsonl")).unwrap();
        let lines: Vec<serde_json::Value> = day1.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["kind"], "log");
        assert_eq!(lines[0]["text"], "answer x failed");
        assert_eq!(lines[1]["kind"], "answer");
        assert_eq!(lines[1]["end"], "error");
        assert_eq!(lines[1]["format"], "screen");
        assert_eq!(lines[1]["image_bytes"], 180_000);
        assert!(dir.join("2026-11-28.jsonl").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn answer_record_carries_attempts() {
        let mut r = record(T);
        r.attempts = vec![Attempt {
            phase: "fast",
            model: "groq/qwen".into(),
            outcome: AttemptOutcome::Failed,
            ms: 310,
            error: Some("rate limited".into()),
            error_kind: Some("rate_limited"),
            fails_over: Some(true),
        }];
        let v = serde_json::to_value(Line::Answer(&r)).unwrap();
        assert_eq!(
            v["attempts"],
            serde_json::json!([{"phase": "fast", "model": "groq/qwen", "outcome": "failed", "ms": 310,
                "error": "rate limited", "error_kind": "rate_limited", "fails_over": true}])
        );
        assert_eq!(v["error"], "unavailable: connect failed");

        let mut ok = record(T);
        ok.error = None;
        assert!(serde_json::to_value(Line::Answer(&ok)).unwrap().get("error").is_none());
    }

    #[test]
    fn prune_keeps_the_last_days_and_foreign_files() {
        let dir = tmp("prune");
        for name in ["2026-11-13.jsonl", "2026-11-14.jsonl", "2026-11-27.jsonl", "notes.jsonl", "2026-11-01.txt"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        prune(&dir, T);
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        // 14 days kept: 2026-11-14 ..= 2026-11-27.
        assert_eq!(left, vec!["2026-11-01.txt", "2026-11-14.jsonl", "2026-11-27.jsonl", "notes.jsonl"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
