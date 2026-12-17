//! `ssc-bench listen`: live STT lab. Captures the mic ("me") and system audio ("them") the same way
//! the agent does, fans every chunk out to each STT engine you name, and shows a live grid of
//! engine × channel: the streaming partial, the finals, and how long each final took after the end
//! of speech. Use it to judge an engine on a real two-way call, on its own, without the rest of
//! the pipeline.
//!
//! - `--record DIR` saves `me.wav`, `them.wav` (16 kHz mono, gaps filled with silence so the two
//!   stay aligned), `segments.jsonl` and `summary.md`. Audio is written **only** with this flag.
//! - `--replay DIR` feeds a recorded `me.wav` / `them.wav` through the engines in real time
//!   instead of capturing, so a new engine or setting is compared on exactly the same audio.
//!
//! Engines are named by spec ([`EngineSpec`]): `deepgram[:MODEL]`, `whisper[:GGML_FILE]`. Adding
//! an engine means one variant here and one arm in `live::build_engine`; everything else (grid,
//! stats, summary, recording) works on any `SttEngine`.
//!
//! Metrics, per engine and channel:
//! - **end→final**: arrival of the `ends_utterance` segment minus `speech_end` (`t1_ms`). This is
//!   what the trigger waits for before it can fire, so it is the STT share of answer latency.
//! - **partial lag**: arrival of a partial minus the end of the audio it covers (streaming
//!   engines only; whisper partials are batch re-transcriptions so their lag is larger).
//! - **drops**: chunks the engine could not take because it fell behind (fan-out never blocks
//!   on a slow engine, so one engine can't distort another's numbers).
//! - **echo?**: a "me" final whose words mostly match a "them" final from the same engine within
//!   [`ECHO_WINDOW_MS`]: the mic is hearing the speakers. Use headphones, or expect the agent to
//!   treat the other side's words as yours.
//! - **disagreement**: WER of each engine's joined finals against the first engine's, per
//!   channel. It is not accuracy (there is no reference), only how far two engines differ.

use crate::report::{Report, ms_cell};
use crate::stats::Summary;
use anyhow::{Result, bail};
use serde::Serialize;
use ssc_core::protocol::Speaker;
use ssc_core::types::{SAMPLE_RATE_HZ, TranscriptSegment};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// A "me" final this close in time to a matching "them" final counts as echo.
pub const ECHO_WINDOW_MS: u64 = 4_000;
/// Share of the shorter utterance's words found in the other one.
pub const ECHO_OVERLAP: f64 = 0.6;
/// Finals kept per pane (older ones are still in the summary and `segments.jsonl`).
const KEEP_LINES: usize = 200;

// ---------- engine specs ----------

#[derive(Debug, Clone, PartialEq)]
pub enum EngineSpec {
    /// Deepgram live WebSocket; key `api.deepgram`.
    Deepgram { model: String },
    /// Local whisper.cpp; `None` = the model the agent downloaded (`~/.ssc/models`).
    Whisper { model: Option<PathBuf> },
}

impl EngineSpec {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let (name, arg) = match s.split_once(':') {
            Some((n, a)) => (n, Some(a.trim()).filter(|a| !a.is_empty())),
            None => (s, None),
        };
        Ok(match name {
            "deepgram" => EngineSpec::Deepgram { model: arg.unwrap_or("nova-3").to_string() },
            "whisper" => EngineSpec::Whisper { model: arg.map(expand_home) },
            other => bail!("unknown STT engine '{other}' (known: deepgram[:MODEL], whisper[:GGML_FILE])"),
        })
    }

    pub fn parse_list(s: &str) -> Result<Vec<Self>> {
        let v: Vec<Self> = s.split(',').filter(|p| !p.trim().is_empty()).map(Self::parse).collect::<Result<_>>()?;
        anyhow::ensure!(!v.is_empty(), "--engines is empty");
        Ok(v)
    }

    /// Short label for the grid, e.g. `deepgram:nova-3`, `whisper:small.en`.
    pub fn label(&self) -> String {
        match self {
            EngineSpec::Deepgram { model } => format!("deepgram:{model}"),
            EngineSpec::Whisper { model: None } => "whisper:default".into(),
            EngineSpec::Whisper { model: Some(p) } => {
                let f = p.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                let f = f.strip_prefix("ggml-").unwrap_or(f);
                format!("whisper:{}", f.strip_suffix(".bin").unwrap_or(f))
            }
        }
    }
}

fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(h)) => PathBuf::from(h).join(rest),
        _ => PathBuf::from(p),
    }
}

/// Labels must be unique (they key the grid and the files); a repeat gets `#2`, `#3`.
pub fn unique_labels(specs: &[EngineSpec]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in specs {
        let base = s.label();
        let mut l = base.clone();
        let mut n = 2;
        while out.contains(&l) {
            l = format!("{base}#{n}");
            n += 1;
        }
        out.push(l);
    }
    out
}

/// VAD / engine knobs shared by every engine in the run (`None` = the product default).
#[derive(Debug, Clone, Default)]
pub struct Knobs {
    pub silence_ms: Option<u32>,
    pub vad_threshold: Option<f32>,
    pub whisper_partial_ms: Option<u32>,
}

impl Knobs {
    pub fn endpointer(&self, base: ssc_audio::vad::EndpointerConfig) -> ssc_audio::vad::EndpointerConfig {
        ssc_audio::vad::EndpointerConfig {
            silence_ms: self.silence_ms.unwrap_or(base.silence_ms),
            threshold: self.vad_threshold.unwrap_or(base.threshold),
            ..base
        }
    }
    pub fn describe(&self) -> String {
        let d = ssc_audio::vad::EndpointerConfig::default();
        let e = self.endpointer(d.clone());
        let wp = self.whisper_partial_ms.map(|v| v.to_string()).unwrap_or_else(|| "1000".into());
        format!("VAD silence {} ms, threshold {:.2}; whisper partial every {wp} ms", e.silence_ms, e.threshold)
    }
}

// ---------- board state ----------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Line {
    pub text: String,
    pub t0_ms: u64,
    pub t1_ms: u64,
    pub arrival_ms: u64,
    pub ends_utterance: bool,
    /// Set on "me" lines that look like the mic picking up "them".
    pub echo: bool,
}

#[derive(Debug, Clone)]
pub struct Pane {
    pub engine: String,
    pub speaker: Speaker,
    pub finals: Vec<Line>,
    /// Count of finals ever received (finals is capped).
    pub n_finals: usize,
    /// All final text, for the summary and disagreement.
    pub all_text: Vec<String>,
    pub partial: Option<String>,
    pub n_partials: usize,
    /// end→final latency of each `ends_utterance` segment, ms.
    pub end_to_final: Vec<u64>,
    pub partial_lag: Vec<u64>,
    pub dropped: u64,
    pub echoes: usize,
}

impl Pane {
    fn new(engine: &str, speaker: Speaker) -> Self {
        Self {
            engine: engine.into(),
            speaker,
            finals: vec![],
            n_finals: 0,
            all_text: vec![],
            partial: None,
            n_partials: 0,
            end_to_final: vec![],
            partial_lag: vec![],
            dropped: 0,
            echoes: 0,
        }
    }
    pub fn words(&self) -> usize {
        self.all_text.iter().map(|t| t.split_whitespace().count()).sum()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Meter {
    /// Smoothed level, dBFS.
    pub db: f32,
    pub chunks: u64,
    /// Chunks with at least one non-zero sample. Real microphones and real playback are never
    /// exact zeros; a channel of only zeros means macOS is handing over blank buffers.
    pub sound_chunks: u64,
    /// When the first chunk arrived (unix ms).
    pub first_chunk_ms: Option<u64>,
    /// Capture start failed (e.g. permission), or why the channel is off.
    pub error: Option<String>,
    /// Off on purpose (`--channels`, or not in the replayed recording): not an alarm.
    pub disabled: bool,
}

/// Chunks (20 ms) of exact zeros before a channel is reported as blank: 2 s.
pub const SILENT_AFTER_CHUNKS: u64 = 100;

impl Meter {
    /// A capture problem worth shouting about, with its likely causes.
    pub fn warning(&self, speaker: Speaker, started_ms: u64, now_ms: u64) -> Option<String> {
        if self.error.is_some() {
            return None;
        }
        if self.chunks == 0 {
            return (now_ms.saturating_sub(started_ms) > 3_000)
                .then(|| format!("{}: no audio at all after 3 s (capture did not start)", short_name(speaker)));
        }
        if self.chunks < SILENT_AFTER_CHUNKS || self.sound_chunks > 0 {
            return None;
        }
        Some(match speaker {
            Speaker::Me => "MIC: only digital silence. macOS sends zeros when Microphone access is denied to this \
                 terminal app (System Settings → Privacy & Security → Microphone), or the input is muted."
                .into(),
            Speaker::Them => "SYSTEM: only digital silence. Either nothing is playing, or the sound comes from this \
                 terminal's own processes (say, afplay: ScreenCaptureKit leaves out the capturing app's audio, so \
                 play it from Zoom, a browser or QuickTime), or Screen Recording is not granted to this terminal app."
                .into(),
        })
    }
}

fn short_name(s: Speaker) -> &'static str {
    match s {
        Speaker::Me => "MIC",
        Speaker::Them => "SYSTEM",
    }
}

#[derive(Debug, Clone)]
pub struct Board {
    pub engines: Vec<String>,
    pub speakers: Vec<Speaker>,
    pub panes: Vec<Pane>,
    pub mic: Meter,
    pub system: Meter,
    pub started_ms: u64,
    /// Engines that failed to start, with why.
    pub skipped: Vec<(String, String)>,
}

pub fn speaker_name(s: Speaker) -> &'static str {
    match s {
        Speaker::Me => "ME (mic)",
        Speaker::Them => "THEM (system audio)",
    }
}

impl Board {
    pub fn new(engines: Vec<String>, speakers: Vec<Speaker>, started_ms: u64) -> Self {
        let panes = engines.iter().flat_map(|e| speakers.iter().map(move |s| Pane::new(e, *s))).collect();
        Self {
            engines,
            speakers,
            panes,
            mic: Meter { db: -90.0, ..Meter::default() },
            system: Meter { db: -90.0, ..Meter::default() },
            started_ms,
            skipped: vec![],
        }
    }

    fn idx(&self, engine: usize, speaker: Speaker) -> Option<usize> {
        let s = self.speakers.iter().position(|x| *x == speaker)?;
        (engine < self.engines.len()).then(|| engine * self.speakers.len() + s)
    }

    pub fn pane(&self, engine: usize, speaker: Speaker) -> Option<&Pane> {
        self.idx(engine, speaker).map(|i| &self.panes[i])
    }

    pub fn dropped(&mut self, engine: usize, speaker: Speaker) {
        if let Some(i) = self.idx(engine, speaker) {
            self.panes[i].dropped += 1;
        }
    }

    /// One captured chunk: its level, whether any sample was non-zero, and when it arrived.
    pub fn level(&mut self, speaker: Speaker, db: f32, has_sound: bool, now_ms: u64) {
        let m = if speaker == Speaker::Me { &mut self.mic } else { &mut self.system };
        m.chunks += 1;
        m.sound_chunks += u64::from(has_sound);
        m.first_chunk_ms.get_or_insert(now_ms);
        // Fast attack, slow release, so speech is visible but the bar doesn't flicker.
        m.db = if db > m.db { db } else { m.db * 0.85 + db * 0.15 };
    }

    /// Apply one segment from engine `engine`, received at `arrival_ms`.
    pub fn apply(&mut self, engine: usize, seg: &TranscriptSegment, arrival_ms: u64) {
        let Some(i) = self.idx(engine, seg.speaker) else { return };
        let text = seg.text.trim().to_string();
        if !seg.is_final {
            let p = &mut self.panes[i];
            p.n_partials += 1;
            p.partial_lag.push(arrival_ms.saturating_sub(seg.t1_ms));
            p.partial = Some(text).filter(|t| !t.is_empty());
            return;
        }
        if seg.ends_utterance {
            self.panes[i].end_to_final.push(arrival_ms.saturating_sub(seg.t1_ms));
        }
        // Deepgram may send an empty end-of-utterance marker after its own final; it times the
        // utterance end but adds no line.
        if text.is_empty() {
            if seg.ends_utterance {
                self.panes[i].partial = None;
            }
            return;
        }
        let mut line = Line {
            text: text.clone(),
            t0_ms: seg.t0_ms,
            t1_ms: seg.t1_ms,
            arrival_ms,
            ends_utterance: seg.ends_utterance,
            echo: false,
        };
        // Echo: compare me ↔ them lines of the same engine.
        let other = match seg.speaker {
            Speaker::Me => Speaker::Them,
            Speaker::Them => Speaker::Me,
        };
        if let Some(j) = self.idx(engine, other) {
            let hit = |a: &Line, b: &Line| near(a, b) && looks_same(&a.text, &b.text);
            match seg.speaker {
                Speaker::Me => {
                    line.echo = self.panes[j].finals.iter().rev().take(20).any(|o| hit(&line, o));
                }
                Speaker::Them => {
                    let mut flagged = 0;
                    for o in self.panes[j].finals.iter_mut().rev().take(20) {
                        if !o.echo && hit(o, &line) {
                            o.echo = true;
                            flagged += 1;
                        }
                    }
                    self.panes[j].echoes += flagged;
                }
            }
        }
        let p = &mut self.panes[i];
        if line.echo {
            p.echoes += 1;
        }
        p.n_finals += 1;
        p.all_text.push(text);
        p.finals.push(line);
        if p.finals.len() > KEEP_LINES {
            p.finals.remove(0);
        }
        p.partial = None;
    }
}

fn near(a: &Line, b: &Line) -> bool {
    a.t0_ms.abs_diff(b.t0_ms) <= ECHO_WINDOW_MS || a.t1_ms.abs_diff(b.t1_ms) <= ECHO_WINDOW_MS
}

/// True when at least [`ECHO_OVERLAP`] of the shorter utterance's distinct words (3+ words)
/// appear in the other.
pub fn looks_same(a: &str, b: &str) -> bool {
    let set = |s: &str| crate::wer::normalise(s).into_iter().collect::<HashSet<_>>();
    let (a, b) = (set(a), set(b));
    let n = a.len().min(b.len());
    n >= 3 && a.intersection(&b).count() as f64 / n as f64 >= ECHO_OVERLAP
}

/// RMS level of PCM16 samples, dBFS (−90 for silence).
pub fn dbfs(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return -90.0;
    }
    let ms = samples.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / samples.len() as f64;
    let rms = ms.sqrt() / 32_768.0;
    if rms <= 0.0 { -90.0 } else { (20.0 * rms.log10()).max(-90.0) as f32 }
}

// ---------- terminal rendering ----------

const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RED: &str = "\x1b[31m";
const RESET: &str = "\x1b[0m";

/// A display line: text (already fitted to a width) and a style prefix.
#[derive(Debug, Clone)]
struct Cell {
    style: &'static str,
    text: String,
}

fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        format!("{s}{}", " ".repeat(w - n))
    } else {
        s.chars().take(w.saturating_sub(1)).chain(['…']).collect()
    }
}

/// Word-wrap to `w` columns (long words are hard-split).
pub fn wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(4);
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        while word.len() > w {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            out.push(word.drain(..w).collect());
        }
        let word: String = word.into_iter().collect();
        let need = if cur.is_empty() { word.chars().count() } else { cur.chars().count() + 1 + word.chars().count() };
        if need > w && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn stat_line(p: &Pane) -> String {
    let e2f = Summary::of(&p.end_to_final);
    let lag = Summary::of(&p.partial_lag);
    let mut s = format!("finals {}", p.n_finals);
    match e2f {
        Some(e) => s += &format!(" · end→final p50 {} p95 {} ms", e.p50, e.p95),
        None => s += " · end→final –",
    }
    if let Some(l) = lag {
        s += &format!(" · partial lag {} ms", l.p50);
    }
    if p.dropped > 0 {
        s += &format!(" · DROPS {}", p.dropped);
    }
    if p.echoes > 0 {
        s += &format!(" · echo? {}", p.echoes);
    }
    s
}

/// One pane as `h` cells of width `w`: header, stats, then the newest transcript lines.
fn pane_cells(p: &Pane, w: usize, h: usize) -> Vec<Cell> {
    let mut head = vec![
        Cell { style: BOLD, text: fit(&format!("{} · {}", p.engine, speaker_name(p.speaker)), w) },
        Cell { style: DIM, text: fit(&stat_line(p), w) },
    ];
    let body_h = h.saturating_sub(head.len());
    let mut body: Vec<Cell> = Vec::new();
    for l in &p.finals {
        let (style, prefix) = if l.echo { (YELLOW, "⚠echo? ") } else { ("", "") };
        let lat =
            if l.ends_utterance { format!("  [{} ms]", l.arrival_ms.saturating_sub(l.t1_ms)) } else { String::new() };
        for t in wrap(&format!("{prefix}{}{lat}", l.text), w) {
            body.push(Cell { style, text: fit(&t, w) });
        }
    }
    if let Some(pt) = &p.partial {
        for t in wrap(&format!("… {pt}"), w) {
            body.push(Cell { style: CYAN, text: fit(&t, w) });
        }
    }
    let skip = body.len().saturating_sub(body_h);
    let mut body: Vec<Cell> = body.into_iter().skip(skip).collect();
    while body.len() < body_h {
        body.push(Cell { style: "", text: " ".repeat(w) });
    }
    head.extend(body);
    head.truncate(h);
    head
}

fn bar(db: f32, cells: usize) -> String {
    let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let n = (frac * cells as f32).round() as usize;
    format!("▕{}{}▏", "█".repeat(n), "░".repeat(cells - n))
}

fn meter_text(name: &str, m: &Meter) -> String {
    match &m.error {
        Some(e) => format!("{name} OFF ({e})"),
        None => format!("{name} {} {:>4.0} dB", bar(m.db, 12), m.db),
    }
}

/// The full frame for a `width` × `height` terminal. `status` is the top-right note.
pub fn render(b: &Board, width: usize, height: usize, now_ms: u64, status: &str) -> String {
    let width = width.max(40);
    let height = height.max(10);
    let secs = now_ms.saturating_sub(b.started_ms) / 1000;
    let mut out = String::new();
    let top = format!(
        "{:02}:{:02}  {}   {}   {status}",
        secs / 60,
        secs % 60,
        meter_text("MIC", &b.mic),
        meter_text("SYSTEM", &b.system)
    );
    let alarm = |m: &Meter| m.error.is_some() && !m.disabled;
    let top_style = if alarm(&b.mic) || alarm(&b.system) { RED } else { BOLD };
    out += &format!("{top_style}{}{RESET}\x1b[K\n", fit(&top, width));
    let mut used = 1;
    for (sp, m) in [(Speaker::Me, &b.mic), (Speaker::Them, &b.system)] {
        if let Some(w) = m.warning(sp, b.started_ms, now_ms) {
            for l in wrap(&format!("⚠ {w}"), width) {
                out += &format!("{RED}{}{RESET}\x1b[K\n", fit(&l, width));
                used += 1;
            }
        }
    }
    for (e, why) in &b.skipped {
        out += &format!("{RED}{}{RESET}\x1b[K\n", fit(&format!("skipped {e}: {why}"), width));
        used += 1;
    }

    // Columns = channels when there is room, else every pane stacked.
    let two_col = b.speakers.len() == 2 && width >= 90;
    let cols = if two_col { 2 } else { 1 };
    let rows = b.panes.len().div_ceil(cols).max(1);
    let avail = height.saturating_sub(used + 1);
    let sep = " │ ";
    let col_w = if two_col { (width - sep.len()) / 2 } else { width };
    let pane_h = (avail / rows).saturating_sub(1).max(3);
    for r in 0..rows {
        let panes: Vec<Vec<Cell>> =
            (0..cols).filter_map(|c| b.panes.get(r * cols + c)).map(|p| pane_cells(p, col_w, pane_h)).collect();
        for li in 0..pane_h {
            let mut row = String::new();
            for (ci, cells) in panes.iter().enumerate() {
                if ci > 0 {
                    row += &format!("{DIM}{sep}{RESET}");
                }
                let c = &cells[li];
                row += &format!("{}{}{RESET}", c.style, c.text);
            }
            out += &format!("{row}\x1b[K\n");
        }
        out += &format!("{DIM}{}{RESET}\x1b[K\n", "─".repeat(width));
    }
    // Too small for every pane: keep what fits (the top bar and the first panes).
    let mut out: String = out.split_inclusive('\n').take(height).collect();
    out += "\x1b[J";
    out
}

/// Plain one-line log of a segment, for when stdout is not a terminal.
pub fn log_line(engine: &str, seg: &TranscriptSegment, arrival_ms: u64) -> Option<String> {
    if !seg.is_final || seg.text.trim().is_empty() {
        return None;
    }
    let who = if seg.speaker == Speaker::Me { "ME  " } else { "THEM" };
    let lat = if seg.ends_utterance {
        format!(" [end→final {} ms]", arrival_ms.saturating_sub(seg.t1_ms))
    } else {
        String::new()
    };
    Some(format!("{engine:<20} {who} {}{lat}", seg.text.trim()))
}

// ---------- summary ----------

pub fn summary(b: &Board, title: &str, notes: &[String], now_ms: u64) -> Report {
    let mut r = Report::new(title);
    for n in notes {
        r.bullet(n);
    }
    r.end_list();
    r.h2("Capture");
    let cap: Vec<Vec<String>> = [(Speaker::Me, &b.mic), (Speaker::Them, &b.system)]
        .into_iter()
        .map(|(sp, m)| {
            let state = match (&m.error, m.warning(sp, b.started_ms, now_ms)) {
                (Some(e), _) => format!("off: {e}"),
                (None, Some(w)) => w,
                (None, None) => "ok".into(),
            };
            vec![
                speaker_name(sp).into(),
                m.first_chunk_ms.map(|t| format!("{}", t.saturating_sub(b.started_ms))).unwrap_or("–".into()),
                format!("{:.1}", m.chunks as f64 * 0.02),
                if m.chunks == 0 {
                    "–".into()
                } else {
                    format!("{:.0}%", 100.0 * m.sound_chunks as f64 / m.chunks as f64)
                },
                state,
            ]
        })
        .collect();
    r.table(&["channel", "first audio ms", "audio s", "non-blank", "state"], &cap);
    r.h2("STT");
    let rows: Vec<Vec<String>> = b
        .panes
        .iter()
        .map(|p| {
            vec![
                p.engine.clone(),
                speaker_name(p.speaker).into(),
                p.n_finals.to_string(),
                p.words().to_string(),
                ms_cell(Summary::of(&p.end_to_final)),
                Summary::of(&p.end_to_final).map(|s| s.max.to_string()).unwrap_or("n/a".into()),
                ms_cell(Summary::of(&p.partial_lag)),
                p.n_partials.to_string(),
                p.dropped.to_string(),
                p.echoes.to_string(),
            ]
        })
        .collect();
    r.table(
        &[
            "engine",
            "channel",
            "finals",
            "words",
            "end→final p50/p95 ms",
            "max ms",
            "partial lag p50/p95 ms",
            "partials",
            "drops",
            "echo?",
        ],
        &rows,
    );
    if b.engines.len() > 1 {
        r.h2(&format!("Disagreement vs {} (WER of the joined finals; no reference, not accuracy)", b.engines[0]));
        let mut rows = Vec::new();
        for e in 1..b.engines.len() {
            for s in &b.speakers {
                let (Some(a), Some(o)) = (b.pane(0, *s), b.pane(e, *s)) else { continue };
                let w = crate::wer::wer(&a.all_text.join(" "), &o.all_text.join(" "));
                rows.push(vec![
                    b.engines[e].clone(),
                    speaker_name(*s).into(),
                    w.map(|w| format!("{:.1}%", w * 100.0)).unwrap_or("n/a".into()),
                ]);
            }
        }
        r.table(&["engine", "channel", "disagreement"], &rows);
    }
    if !b.skipped.is_empty() {
        r.h2("Skipped");
        for (e, why) in &b.skipped {
            r.bullet(&format!("{e}: {why}"));
        }
        r.end_list();
    }
    r.h2("Transcripts");
    for p in &b.panes {
        r.para(&format!("**{} · {}**", p.engine, speaker_name(p.speaker)));
        let body: Vec<String> = p
            .finals
            .iter()
            .map(|l| {
                let at = l.t0_ms.saturating_sub(b.started_ms) as f64 / 1000.0;
                format!("- `{at:>6.1}s` {}{}", if l.echo { "⚠echo? " } else { "" }, l.text)
            })
            .collect();
        r.para(if body.is_empty() { "_(nothing)_".into() } else { body.join("\n") }.as_str());
    }
    r
}

// ---------- recording ----------

/// Writes one channel as 16 kHz mono PCM16, keeping it aligned to `start_ms` by filling capture
/// gaps with silence (so `me.wav` and `them.wav` replay in sync).
pub struct ChannelWriter {
    w: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    start_ms: u64,
    written: u64,
}

pub fn wav_spec() -> hound::WavSpec {
    hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE_HZ,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    }
}

impl ChannelWriter {
    pub fn create(path: &Path, start_ms: u64) -> Result<Self> {
        Ok(Self { w: hound::WavWriter::create(path, wav_spec())?, start_ms, written: 0 })
    }
    pub fn push(&mut self, t0_ms: u64, samples: &[i16]) -> Result<()> {
        let want = t0_ms.saturating_sub(self.start_ms) * SAMPLE_RATE_HZ as u64 / 1000;
        // Fill gaps over 40 ms; small jitter is ignored so the file isn't padded on every chunk.
        let slack = 40 * SAMPLE_RATE_HZ as u64 / 1000;
        if want > self.written + slack {
            for _ in self.written..want {
                self.w.write_sample(0i16)?;
            }
            self.written = want;
        }
        for &s in samples {
            self.w.write_sample(s)?;
        }
        self.written += samples.len() as u64;
        Ok(())
    }
    pub fn finish(self) -> Result<()> {
        Ok(self.w.finalize()?)
    }
}

/// One line of `segments.jsonl`.
#[derive(Debug, Serialize)]
pub struct SegmentRecord<'a> {
    pub engine: &'a str,
    pub speaker: Speaker,
    pub text: &'a str,
    pub is_final: bool,
    pub ends_utterance: bool,
    pub t0_ms: u64,
    pub t1_ms: u64,
    pub arrival_ms: u64,
}

// ---------- live ----------

#[cfg(feature = "live")]
pub mod live {
    use super::*;
    use ssc_core::traits::{AudioSource, Clock, SttEngine, SystemClock};
    use ssc_core::types::AudioChunk;
    use std::io::{IsTerminal, Write};
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    pub struct LiveOpts {
        pub engines: Vec<EngineSpec>,
        pub speakers: Vec<Speaker>,
        pub knobs: Knobs,
        pub record: Option<PathBuf>,
        pub replay: Option<PathBuf>,
        /// Stop after this long (0 = until Ctrl-C; replay also stops at the end of the audio).
        pub seconds: u64,
    }

    /// Engine queue depth: 20 ms chunks → 40 s of audio before drops start.
    const ENGINE_QUEUE: usize = 2_000;
    const CHUNK: usize = 320;

    enum Ev {
        Seg(usize, TranscriptSegment, u64),
        Level(Speaker, f32, bool),
        Drop(usize, Speaker),
        ReplayDone,
    }

    pub async fn build_engine(spec: &EngineSpec, k: &Knobs) -> std::result::Result<Box<dyn SttEngine>, String> {
        match spec {
            EngineSpec::Deepgram { model } => {
                use ssc_core::secrets::KeychainStore;
                use ssc_stt::{DeepgramConfig, DeepgramStt};
                let base = DeepgramConfig::default();
                let cfg =
                    DeepgramConfig { model: model.clone(), endpointer: k.endpointer(base.endpointer.clone()), ..base };
                match DeepgramStt::from_store(&KeychainStore, cfg) {
                    Ok(d) => Ok(Box::new(d)),
                    Err(ssc_core::SscError::NotFound) => Err("no `api.deepgram` key in the keychain".into()),
                    Err(e) => Err(e.to_string()),
                }
            }
            EngineSpec::Whisper { model } => whisper(model.clone(), k).await,
        }
    }

    #[cfg(feature = "local-stt")]
    async fn whisper(model: Option<PathBuf>, k: &Knobs) -> std::result::Result<Box<dyn SttEngine>, String> {
        use ssc_stt::{WhisperConfig, WhisperStt};
        let path = model
            .or_else(|| std::env::var_os("SSC_WHISPER_MODEL").map(PathBuf::from))
            .or_else(ssc_stt::models::whisper_path_if_present)
            .ok_or("no whisper model: run the agent once (it downloads small.en) or pass whisper:/path/ggml-*.bin")?;
        if !path.exists() {
            return Err(format!("{} not found", path.display()));
        }
        ssc_stt::whisper::silence_native_logs();
        let mut cfg = WhisperConfig::new(path);
        cfg.endpointer = k.endpointer(cfg.endpointer.clone());
        if let Some(p) = k.whisper_partial_ms {
            cfg.partial_every_ms = p;
        }
        let w = tokio::task::spawn_blocking(move || WhisperStt::new(cfg))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        Ok(Box::new(w))
    }

    #[cfg(not(feature = "local-stt"))]
    async fn whisper(_model: Option<PathBuf>, _k: &Knobs) -> std::result::Result<Box<dyn SttEngine>, String> {
        Err("built without `--features local-stt` (cargo run -p ssc-bench --features live,local-stt -- listen)".into())
    }

    /// Terminal rows × columns from `stty size` (no unsafe ioctl); 24×100 if unknown.
    fn term_size() -> (usize, usize) {
        let out = std::fs::File::open("/dev/tty")
            .ok()
            .and_then(|tty| std::process::Command::new("stty").arg("size").stdin(tty).output().ok());
        out.and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout).to_string();
            let mut it = s.split_whitespace().filter_map(|v| v.parse::<usize>().ok());
            Some((it.next()?, it.next()?))
        })
        .unwrap_or((24, 100))
    }

    /// Restores the terminal on every exit path (including panics and `?`).
    struct Screen {
        on: bool,
    }
    impl Screen {
        fn enter(on: bool) -> Self {
            if on {
                print!("\x1b[?1049h\x1b[?25l\x1b[H");
                let _ = std::io::stdout().flush();
            }
            Self { on }
        }
    }
    impl Drop for Screen {
        fn drop(&mut self) {
            if self.on {
                print!("\x1b[?25h\x1b[?1049l");
                let _ = std::io::stdout().flush();
            }
        }
    }

    fn read_channel(dir: &Path, name: &str) -> Result<Option<Vec<i16>>> {
        let p = dir.join(name);
        if !p.exists() {
            return Ok(None);
        }
        Ok(Some(crate::stt::read_wav(&p)?))
    }

    pub async fn run(report_path: &Path, o: &LiveOpts) -> Result<Report> {
        let clock = SystemClock;
        let labels = unique_labels(&o.engines);
        let mut board = Board::new(labels.clone(), o.speakers.clone(), clock.now_ms());

        // Engines: each gets its own audio queue; a slow one drops its own audio only.
        let (ev_tx, mut ev_rx) = mpsc::channel::<Ev>(8_192);
        let cancel = CancellationToken::new();
        let mut engine_tx: Vec<Option<mpsc::Sender<AudioChunk>>> = Vec::new();
        for (i, spec) in o.engines.iter().enumerate() {
            eprintln!("listen: starting {}", labels[i]);
            let t = std::time::Instant::now();
            let built = build_engine(spec, &o.knobs).await;
            eprintln!("listen: {} ready in {} ms", labels[i], t.elapsed().as_millis());
            match built {
                Ok(engine) => {
                    let (atx, arx) = mpsc::channel(ENGINE_QUEUE);
                    let (stx, mut srx) = mpsc::channel::<TranscriptSegment>(512);
                    match engine.start(arx, stx, cancel.clone()) {
                        Ok(()) => {
                            let ev = ev_tx.clone();
                            tokio::spawn(async move {
                                let _keep = engine; // the engine owns shared state its workers use
                                while let Some(seg) = srx.recv().await {
                                    if ev.send(Ev::Seg(i, seg, SystemClock.now_ms())).await.is_err() {
                                        break;
                                    }
                                }
                            });
                            engine_tx.push(Some(atx));
                        }
                        Err(e) => {
                            board.skipped.push((labels[i].clone(), e.to_string()));
                            engine_tx.push(None);
                        }
                    }
                }
                Err(why) => {
                    board.skipped.push((labels[i].clone(), why));
                    engine_tx.push(None);
                }
            }
        }
        if engine_tx.iter().all(Option::is_none) {
            for (e, why) in &board.skipped {
                eprintln!("  {e}: {why}");
            }
            bail!("no STT engine could start");
        }

        // The clock starts with the audio, not while engines load (whisper takes seconds).
        let started = clock.now_ms();
        board.started_ms = started;

        // Audio in: live capture or a recorded session.
        let (atx, mut arx) = mpsc::channel::<AudioChunk>(4_096);
        let mut notes = vec![o.knobs.describe()];
        match &o.replay {
            Some(dir) => {
                let me = if o.speakers.contains(&Speaker::Me) { read_channel(dir, "me.wav")? } else { None };
                let them = if o.speakers.contains(&Speaker::Them) { read_channel(dir, "them.wav")? } else { None };
                anyhow::ensure!(me.is_some() || them.is_some(), "{}: no me.wav or them.wav", dir.display());
                if me.is_none() {
                    board.mic.error = Some("not in recording".into());
                    board.mic.disabled = true;
                }
                if them.is_none() {
                    board.system.error = Some("not in recording".into());
                    board.system.disabled = true;
                }
                notes.push(format!("Replay of `{}`, paced in real time.", dir.display()));
                let (tx, ev, c) = (atx.clone(), ev_tx.clone(), cancel.clone());
                tokio::spawn(async move {
                    let n = me.as_ref().map_or(0, Vec::len).max(them.as_ref().map_or(0, Vec::len)).div_ceil(CHUNK);
                    let start = tokio::time::Instant::now();
                    let base = SystemClock.now_ms();
                    for i in 0..n {
                        tokio::select! {
                            _ = c.cancelled() => return,
                            _ = tokio::time::sleep_until(start + Duration::from_millis(i as u64 * 20)) => {}
                        }
                        for (sp, ch) in [(Speaker::Me, &me), (Speaker::Them, &them)] {
                            let Some(s) = ch else { continue };
                            let Some(part) = s.get(i * CHUNK..((i + 1) * CHUNK).min(s.len())) else { continue };
                            if part.is_empty() {
                                continue;
                            }
                            let chunk = AudioChunk { speaker: sp, t0_ms: base + i as u64 * 20, samples: part.to_vec() };
                            if tx.send(chunk).await.is_err() {
                                return;
                            }
                        }
                    }
                    // Trailing silence so the endpointers close the last utterance.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let present: Vec<Speaker> = [(Speaker::Me, me.is_some()), (Speaker::Them, them.is_some())]
                        .into_iter()
                        .filter_map(|(sp, has)| has.then_some(sp))
                        .collect();
                    for k in 0..100u64 {
                        for &sp in &present {
                            let t0 = base + (n as u64 + k) * 20;
                            let _ = tx.send(AudioChunk { speaker: sp, t0_ms: t0, samples: vec![0; CHUNK] }).await;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let _ = ev.send(Ev::ReplayDone).await;
                });
            }
            None => {
                notes.push("Live capture: mic → ME, system audio (ScreenCaptureKit) → THEM.".into());
                if o.speakers.contains(&Speaker::Me) {
                    let t = std::time::Instant::now();
                    let mic = ssc_audio::MicSource::default();
                    if let Err(e) = mic.start(atx.clone(), cancel.clone()) {
                        board.mic.error = Some(format!("{e} — grant Microphone to this terminal app"));
                    }
                    eprintln!("listen: mic capture started in {} ms", t.elapsed().as_millis());
                } else {
                    board.mic.error = Some("not selected".into());
                    board.mic.disabled = true;
                }
                if o.speakers.contains(&Speaker::Them) {
                    let t = std::time::Instant::now();
                    let sys = ssc_audio::SystemAudioSource::default();
                    if let Err(e) = sys.start(atx.clone(), cancel.clone()) {
                        board.system.error = Some(format!("{e} — grant Screen Recording to this terminal app"));
                    }
                    eprintln!("listen: system audio capture started in {} ms", t.elapsed().as_millis());
                } else {
                    board.system.error = Some("not selected".into());
                    board.system.disabled = true;
                }
            }
        }
        drop(atx);

        // Recording.
        let mut writers: Vec<(Speaker, ChannelWriter)> = Vec::new();
        let mut seg_log = None;
        if let Some(dir) = &o.record {
            std::fs::create_dir_all(dir)?;
            if o.replay.is_none() {
                for sp in &o.speakers {
                    let name = if *sp == Speaker::Me { "me.wav" } else { "them.wav" };
                    writers.push((*sp, ChannelWriter::create(&dir.join(name), started)?));
                }
            }
            seg_log = Some(std::io::BufWriter::new(std::fs::File::create(dir.join("segments.jsonl"))?));
            notes.push(format!("Recorded to `{}`.", dir.display()));
        }

        // Fan-out: meters, recorder, every engine. try_send so one slow engine never stalls the rest.
        let fan_ev = ev_tx.clone();
        let fan = tokio::spawn(async move {
            while let Some(chunk) = arx.recv().await {
                let sound = chunk.samples.iter().any(|&x| x != 0);
                let _ = fan_ev.try_send(Ev::Level(chunk.speaker, dbfs(&chunk.samples), sound));
                for (sp, w) in writers.iter_mut() {
                    if *sp == chunk.speaker {
                        let _ = w.push(chunk.t0_ms, &chunk.samples);
                    }
                }
                for (i, tx) in engine_tx.iter().enumerate() {
                    if let Some(tx) = tx
                        && tx.try_send(chunk.clone()).is_err()
                    {
                        let _ = fan_ev.try_send(Ev::Drop(i, chunk.speaker));
                    }
                }
            }
            for (_, w) in writers {
                let _ = w.finish();
            }
        });
        drop(ev_tx);

        // UI loop.
        let tty = std::io::stdout().is_terminal();
        let screen = Screen::enter(tty);
        let deadline = (o.seconds > 0).then(|| tokio::time::Instant::now() + Duration::from_secs(o.seconds));
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        let mut size = term_size();
        let mut size_at = tokio::time::Instant::now();
        let status = if o.record.is_some() { "● REC  Ctrl-C to stop" } else { "Ctrl-C to stop" };
        if !tty {
            println!("listen: engines {}; {}", labels.join(", "), o.knobs.describe());
        }
        // One listener for the whole run: a fresh `ctrl_c()` per loop pass would miss a Ctrl-C
        // that lands while an event is being handled (and the default exit is already disabled).
        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);
        loop {
            let until = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = &mut ctrl_c => break,
                _ = until => break,
                ev = ev_rx.recv() => match ev {
                    None | Some(Ev::ReplayDone) => break,
                    Some(Ev::Seg(i, seg, at)) => {
                        if let Some(f) = seg_log.as_mut() {
                            let rec = SegmentRecord {
                                engine: &labels[i], speaker: seg.speaker, text: &seg.text, is_final: seg.is_final,
                                ends_utterance: seg.ends_utterance, t0_ms: seg.t0_ms, t1_ms: seg.t1_ms, arrival_ms: at,
                            };
                            let _ = writeln!(f, "{}", serde_json::to_string(&rec).unwrap_or_default());
                        }
                        if !tty && let Some(l) = log_line(&labels[i], &seg, at) {
                            println!("{l}");
                        }
                        board.apply(i, &seg, at);
                    }
                    Some(Ev::Level(sp, db, sound)) => board.level(sp, db, sound, clock.now_ms()),
                    Some(Ev::Drop(i, sp)) => board.dropped(i, sp),
                },
                _ = tick.tick(), if tty => {
                    if size_at.elapsed() > Duration::from_secs(1) {
                        size = term_size();
                        size_at = tokio::time::Instant::now();
                    }
                    let frame = render(&board, size.1, size.0, clock.now_ms(), status);
                    print!("\x1b[H{frame}");
                    let _ = std::io::stdout().flush();
                }
            }
        }
        cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), fan).await;
        if let Some(mut f) = seg_log {
            let _ = f.flush();
        }
        drop(screen);

        let mut r = summary(&board, "bench/listen — live STT", &notes, clock.now_ms());
        r.write(report_path)?;
        if let Some(dir) = &o.record {
            r.write(&dir.join("summary.md"))?;
        }
        r.para(&format!("Report: `{}`", report_path.display()));
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(sp: Speaker, text: &str, is_final: bool, ends: bool, t0: u64, t1: u64) -> TranscriptSegment {
        TranscriptSegment { speaker: sp, text: text.into(), is_final, t0_ms: t0, t1_ms: t1, ends_utterance: ends }
    }

    fn board() -> Board {
        Board::new(vec!["deepgram:nova-3".into(), "whisper:small.en".into()], vec![Speaker::Me, Speaker::Them], 0)
    }

    #[test]
    fn specs_parse_and_label() {
        assert_eq!(EngineSpec::parse("deepgram").unwrap(), EngineSpec::Deepgram { model: "nova-3".into() });
        assert_eq!(EngineSpec::parse("deepgram:nova-2").unwrap().label(), "deepgram:nova-2");
        assert_eq!(EngineSpec::parse("whisper").unwrap(), EngineSpec::Whisper { model: None });
        assert_eq!(EngineSpec::parse("whisper:/m/ggml-base.en.bin").unwrap().label(), "whisper:base.en");
        assert!(EngineSpec::parse("vosk").is_err());
        assert!(EngineSpec::parse_list(" , ").is_err());
        let l = EngineSpec::parse_list("whisper,deepgram,whisper").unwrap();
        assert_eq!(unique_labels(&l), vec!["whisper:default", "deepgram:nova-3", "whisper:default#2"]);
        if let EngineSpec::Whisper { model: Some(p) } = EngineSpec::parse("whisper:~/m.bin").unwrap() {
            assert!(!p.starts_with("~"), "{p:?}");
        }
    }

    #[test]
    fn knobs_override_only_what_is_set() {
        let d = ssc_audio::vad::EndpointerConfig::default();
        let k = Knobs { silence_ms: Some(500), ..Knobs::default() };
        let e = k.endpointer(d.clone());
        assert_eq!(e.silence_ms, 500);
        assert_eq!(e.threshold, d.threshold);
        assert!(k.describe().contains("silence 500 ms"));
    }

    #[test]
    fn latency_partials_and_finals() {
        let mut b = board();
        b.apply(0, &seg(Speaker::Them, "what is", false, false, 1_000, 1_400), 1_550);
        assert_eq!(b.pane(0, Speaker::Them).unwrap().partial.as_deref(), Some("what is"));
        b.apply(0, &seg(Speaker::Them, "What is your pricing?", true, true, 1_000, 2_000), 2_320);
        let p = b.pane(0, Speaker::Them).unwrap();
        assert_eq!(p.end_to_final, vec![320]);
        assert_eq!(p.partial_lag, vec![150]);
        assert!(p.partial.is_none(), "a final clears the partial");
        assert_eq!(p.n_finals, 1);
        assert_eq!(p.words(), 4);
        // Other panes untouched.
        assert_eq!(b.pane(1, Speaker::Them).unwrap().n_finals, 0);
        assert_eq!(b.pane(0, Speaker::Me).unwrap().n_finals, 0);
    }

    #[test]
    fn empty_end_marker_times_but_adds_no_line() {
        let mut b = board();
        b.apply(0, &seg(Speaker::Me, "hello there", true, false, 0, 900), 1_000);
        b.apply(0, &seg(Speaker::Me, "", true, true, 1_200, 1_200), 1_480);
        let p = b.pane(0, Speaker::Me).unwrap();
        assert_eq!(p.n_finals, 1);
        assert_eq!(p.end_to_final, vec![280]);
    }

    #[test]
    fn echo_flagged_both_orders_same_engine_only() {
        let mut b = board();
        // them first, then the mic hears it.
        b.apply(0, &seg(Speaker::Them, "Do you support single sign on today?", true, true, 10_000, 12_000), 12_300);
        b.apply(0, &seg(Speaker::Me, "do you support single sign on", true, true, 10_100, 12_050), 12_400);
        assert!(b.pane(0, Speaker::Me).unwrap().finals[0].echo);
        assert_eq!(b.pane(0, Speaker::Me).unwrap().echoes, 1);
        // me first (mic finalised sooner), then them arrives and flags it.
        b.apply(1, &seg(Speaker::Me, "how long is onboarding usually", true, true, 20_000, 21_000), 21_200);
        assert!(!b.pane(1, Speaker::Me).unwrap().finals[0].echo);
        b.apply(1, &seg(Speaker::Them, "How long is onboarding usually?", true, true, 20_050, 21_100), 21_900);
        assert!(b.pane(1, Speaker::Me).unwrap().finals[0].echo);
        assert_eq!(b.pane(1, Speaker::Me).unwrap().echoes, 1);
        // Same words far apart in time: not echo.
        b.apply(0, &seg(Speaker::Me, "Do you support single sign on today", true, true, 60_000, 61_000), 61_200);
        assert!(!b.pane(0, Speaker::Me).unwrap().finals[1].echo);
    }

    #[test]
    fn blank_channels_are_reported() {
        let mut b = board();
        assert!(b.system.warning(Speaker::Them, 0, 1_000).is_none(), "too early to tell");
        assert!(b.system.warning(Speaker::Them, 0, 4_000).unwrap().contains("no audio at all"));
        for i in 0..SILENT_AFTER_CHUNKS {
            b.level(Speaker::Them, -90.0, false, 1_000 + i * 20);
            b.level(Speaker::Me, -50.0, true, 1_000 + i * 20);
        }
        let w = b.system.warning(Speaker::Them, 0, 4_000).unwrap();
        assert!(w.contains("digital silence") && w.contains("QuickTime"), "{w}");
        assert!(b.mic.warning(Speaker::Me, 0, 4_000).is_none());
        assert_eq!(b.system.first_chunk_ms, Some(1_000));
        // One real sample clears it.
        b.level(Speaker::Them, -40.0, true, 9_000);
        assert!(b.system.warning(Speaker::Them, 0, 9_000).is_none());
        // Shown on screen and in the summary.
        let mut b2 = board();
        for i in 0..SILENT_AFTER_CHUNKS {
            b2.level(Speaker::Me, -90.0, false, i * 20);
        }
        assert!(render(&b2, 120, 40, 5_000, "").contains("Microphone access"));
        assert!(summary(&b2, "t", &[], 5_000).as_str().contains("Microphone access"));
    }

    #[test]
    fn looks_same_needs_three_words() {
        assert!(!looks_same("yes", "yes"));
        assert!(looks_same("what is the price", "so what is the price then"));
        assert!(!looks_same("what is the price", "tell me about security"));
    }

    #[test]
    fn dbfs_levels() {
        assert_eq!(dbfs(&[]), -90.0);
        assert_eq!(dbfs(&[0; 320]), -90.0);
        let full: Vec<i16> = (0..320).map(|i| if i % 2 == 0 { 32_767 } else { -32_767 }).collect();
        assert!(dbfs(&full) > -0.1);
        let quiet: Vec<i16> = (0..320).map(|i| if i % 2 == 0 { 328 } else { -328 }).collect();
        assert!((dbfs(&quiet) + 40.0).abs() < 0.2);
    }

    #[test]
    fn wrap_and_fit() {
        assert_eq!(wrap("aa bb cc", 5), vec!["aa bb", "cc"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(fit("abc", 5), "abc  ");
        assert_eq!(fit("abcdef", 4).chars().count(), 4);
    }

    #[test]
    fn render_fits_the_terminal() {
        let mut b = board();
        b.apply(0, &seg(Speaker::Them, "What would forty seats cost us per year", true, true, 1_000, 3_000), 3_300);
        b.apply(1, &seg(Speaker::Me, "let me check", false, false, 4_000, 4_500), 4_700);
        b.level(Speaker::Me, -20.0, true, 1_000);
        for (w, h) in [(120, 40), (80, 30), (40, 10)] {
            let f = render(&b, w, h, 65_000, "Ctrl-C to stop");
            let strip = |s: &str| {
                let mut out = String::new();
                let mut esc = false;
                for c in s.chars() {
                    match (esc, c) {
                        (false, '\x1b') => esc = true,
                        (true, c) if c.is_ascii_alphabetic() => esc = false,
                        (true, _) => {}
                        (false, c) => out.push(c),
                    }
                }
                out
            };
            let plain = strip(&f);
            assert!(plain.lines().count() <= h, "{w}x{h}: {} lines", plain.lines().count());
            assert!(plain.lines().all(|l| l.chars().count() <= w), "{w}x{h} too wide");
            assert!(plain.contains("01:05"));
            if w >= 80 {
                assert!(plain.contains("[300 ms]"), "{plain}");
            }
        }
    }

    #[test]
    fn summary_has_disagreement_and_transcripts() {
        let mut b = board();
        b.apply(0, &seg(Speaker::Them, "what is your pricing", true, true, 1_000, 2_000), 2_300);
        b.apply(1, &seg(Speaker::Them, "what is your price", true, true, 1_000, 2_000), 2_900);
        let r = summary(&b, "t", &["note".into()], 5_000);
        let s = r.as_str();
        assert!(s.contains("Disagreement vs deepgram:nova-3"));
        assert!(s.contains("25.0%"), "{s}");
        assert!(s.contains("what is your price"));
    }

    #[test]
    fn writer_keeps_channels_aligned() {
        let dir = std::env::temp_dir().join(format!("ssc-listen-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("me.wav");
        let mut w = ChannelWriter::create(&p, 1_000).unwrap();
        w.push(1_000, &[1; 320]).unwrap(); // 0–20 ms
        w.push(1_020, &[2; 320]).unwrap(); // contiguous
        w.push(1_500, &[3; 320]).unwrap(); // gap → silence to 500 ms
        w.finish().unwrap();
        let s = crate::stt::read_wav(&p).unwrap();
        assert_eq!(s.len(), 8_000 + 320);
        assert_eq!(s[0], 1);
        assert_eq!(s[320], 2);
        assert_eq!(s[700], 0);
        assert_eq!(s[8_000], 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
