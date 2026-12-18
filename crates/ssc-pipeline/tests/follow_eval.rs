//! CR-30 eval: voice-follow on real speech through local Whisper, in real time.
//!
//! macOS `say` reads a script with an ad-lib, a skipped paragraph and a jump back. Each sentence
//! is synthesized on its own, so where the voice is at any moment is known (to within a word:
//! words are spread evenly over their sentence). The audio is fed in real time, as the mic would,
//! and every follow event is scored the way the prompter uses it: the place it scrolls to now
//! (last heard word + pace × time since, capped by the lead) against where the voice really is.
//!
//! ```sh
//! cargo test -p ssc-pipeline --features local-stt --release --test follow_eval -- --ignored --nocapture
//! ```
//! Needs the local speech model (downloaded by the agent) and ~90 s.
#![cfg(feature = "local-stt")]

use ssc_core::Result;
use ssc_core::protocol::{Mode, Speaker};
use ssc_core::traits::AudioSource;
use ssc_core::types::AudioChunk;
use ssc_memory::rich::RichDoc;
use ssc_pipeline::follow::align::{Aligner, FollowEvent, ScriptWords};
use ssc_pipeline::follow::session::{Emit, Engine, FollowSession, build_engine};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const SCRIPT: [&str; 8] = [
    "Good morning everyone, and thanks for joining the quarterly review of the exhibition project.",
    "Before I draw anything, I need to read the client brief and check it against the show regulations.",
    "The brief asks for a branded feature wall three metres tall on the south side of the booth.",
    "Island booths usually restrict solid walls, so let me open the regulations and confirm the limit.",
    "Section four says the maximum solid wall height is 1,200 millimetres, which rules out their design.",
    "There is an exception for open frames with tension fabric, as long as the surface stays transparent.",
    "So the plan is a lightweight frame with printed fabric, which keeps their brand visible from every aisle.",
    "Next we move to the meeting room, where the capacity numbers tell a very different story entirely.",
];
const AD_LIB: &str =
    "Sorry, just a quick note, if anybody needs coffee there is a fresh pot down the hall by the elevators.";

/// What is spoken, in order: a script sentence or the ad-lib.
const SPOKEN: [Option<usize>; 9] = [Some(0), Some(1), Some(2), None, Some(3), Some(5), Some(6), Some(2), Some(7)];

const RATE: u32 = 16_000;

fn say(text: &str, dir: &std::path::Path, k: usize) -> Vec<i16> {
    let f = dir.join(format!("s{k}.aiff"));
    let st = std::process::Command::new("/usr/bin/say").args(["-r", "165", "-o"]).arg(&f).arg(text).status().unwrap();
    assert!(st.success());
    ssc_pipeline::media::decode_16k_mono(&f).unwrap()
}

/// Plays samples as the mic would: 100 ms chunks, in real time, stamped with the wall clock.
struct FilePlayer(Arc<Vec<i16>>, Arc<Mutex<Option<Instant>>>);
impl AudioSource for FilePlayer {
    fn start(&self, tx: mpsc::Sender<AudioChunk>, cancel: CancellationToken) -> Result<()> {
        let (samples, started) = (self.0.clone(), self.1.clone());
        tokio::spawn(async move {
            let t0 = Instant::now();
            let unix0 = ssc_core::traits::Clock::now_ms(&ssc_core::traits::SystemClock);
            *started.lock().unwrap() = Some(t0);
            let n = RATE as usize / 10;
            for (k, chunk) in samples.chunks(n).enumerate() {
                if cancel.is_cancelled() {
                    break;
                }
                let at = t0 + std::time::Duration::from_millis(k as u64 * 100);
                tokio::time::sleep_until(at.into()).await;
                let c = AudioChunk { speaker: Speaker::Me, t0_ms: unix0 + k as u64 * 100, samples: chunk.to_vec() };
                if tx.send(c).await.is_err() {
                    break;
                }
            }
            // Trailing silence so the last utterance ends.
            for k in 0..30 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let _ = tx.try_send(AudioChunk { speaker: Speaker::Me, t0_ms: unix0 + k, samples: vec![0; n] });
            }
        });
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real speech: needs `say`, the local model and ~90 s"]
async fn follows_real_speech_with_whisper() {
    let doc = RichDoc::from_plain(&SCRIPT.join("\n\n"));
    let words = ScriptWords::new(&doc, &[0]);
    let block_first: Vec<u32> =
        (0..SCRIPT.len()).map(|b| words.tokens.iter().position(|t| t[0] == b as u32).unwrap() as u32).collect();
    let block_len: Vec<u32> =
        (0..SCRIPT.len()).map(|b| words.tokens.iter().filter(|t| t[0] == b as u32).count() as u32).collect();

    // Audio and the truth: (start s, end s, sentence) per spoken piece.
    let dir = std::env::temp_dir().join(format!("ssc-follow-eval-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut audio = Vec::new();
    let mut truth = Vec::new();
    for (k, piece) in SPOKEN.iter().enumerate() {
        let text = piece.map_or(AD_LIB, |i| SCRIPT[i]);
        let s = say(text, &dir, k);
        let a = audio.len() as f64 / f64::from(RATE);
        audio.extend(s);
        truth.push((a, audio.len() as f64 / f64::from(RATE), *piece));
        audio.extend(std::iter::repeat_n(0i16, RATE as usize * 6 / 10)); // a breath between sentences
    }
    let _ = std::fs::remove_dir_all(&dir);
    let total_s = audio.len() as f64 / f64::from(RATE);
    // The token the voice is on at `t` s (None during the ad-lib and pauses after it).
    let at = |t: f64| -> Option<(f64, Option<usize>)> {
        let mut last = None;
        for &(a, b, piece) in &truth {
            if t < a {
                break;
            }
            last = Some(match piece {
                Some(i) => {
                    let f = ((t - a) / (b - a)).min(1.0);
                    (f64::from(block_first[i]) + f * f64::from(block_len[i] - 1), Some(i))
                }
                None => (-1.0, None),
            });
        }
        last
    };

    let stt = tokio::task::spawn_blocking(|| {
        build_engine(Engine::Whisper, Mode::Local, &ssc_core::secrets::MemorySecretStore::default())
    })
    .await
    .unwrap()
    .expect("local speech model present");
    let started = Arc::new(Mutex::new(None::<Instant>));
    let events: Arc<Mutex<Vec<(f64, FollowEvent)>>> = Arc::default();
    let (ev2, st2) = (events.clone(), started.clone());
    let emit: Emit = Arc::new(move |e| {
        let t = st2.lock().unwrap().map_or(0.0, |s: Instant| s.elapsed().as_secs_f64());
        ev2.lock().unwrap().push((t, e));
    });
    let session =
        FollowSession::start(stt, Arc::new(FilePlayer(Arc::new(audio), started)), Aligner::new(words), emit).unwrap();
    tokio::time::sleep(std::time::Duration::from_secs_f64(total_s + 4.0)).await;
    session.stop();

    let events = events.lock().unwrap().clone();
    let lead = Engine::Whisper.lead_s() as f64;
    let mut errs = Vec::new();
    let mut off_during_adlib = false;
    let mut first_in = vec![None::<f64>; SPOKEN.len()];
    for (t, e) in &events {
        let Some((true_tok, piece)) = at(*t) else { continue };
        // Which spoken piece is on.
        let k = truth.iter().rposition(|(a, _, _)| *t >= *a).unwrap();
        if piece.is_none() {
            off_during_adlib |= e.state == "off_script";
            continue;
        }
        let i = piece.unwrap();
        if e.state == "following"
            && e.token >= block_first[i]
            && e.token < block_first[i] + block_len[i]
            && first_in[k].is_none()
        {
            first_in[k] = Some(*t - truth[k].0);
        }
        if e.state != "following" {
            continue;
        }
        // Where the prompter scrolls (at the moment of the event; between events it moves on).
        let shown = f64::from(e.token) + (e.age_ms as f64 / 1000.0).min(lead) * f64::from(e.rate);
        errs.push(shown - true_tok);
    }
    let mut abs: Vec<f64> = errs.iter().map(|e| e.abs()).collect();
    abs.sort_by(f64::total_cmp);
    let pct = |p: f64| abs.get(((abs.len() as f64 - 1.0) * p) as usize).copied().unwrap_or(f64::NAN);
    let mean = errs.iter().sum::<f64>() / errs.len().max(1) as f64;
    println!("--- voice-follow eval (whisper, real time, {:.0} s of speech) ---", total_s);
    println!("events: {}   scored: {}", events.len(), errs.len());
    println!(
        "place error, words: median {:.1}  p90 {:.1}  max {:.1}  mean (signed, + = ahead) {:+.1}",
        pct(0.5),
        pct(0.9),
        pct(1.0),
        mean
    );
    for (k, (a, _, piece)) in truth.iter().enumerate() {
        let what = piece.map_or("ad-lib".to_string(), |i| format!("sentence {i}"));
        println!("  {:5.1}s  {:<12} found after {}", a, what, first_in[k].map_or("—".into(), |d| format!("{d:.1} s")));
    }
    println!("off script during the ad-lib: {off_during_adlib}");
    let last = events.last().map(|(_, e)| e.clone()).expect("events");
    println!("last: token {} state {} rate {:.2} w/s", last.token, last.state, last.rate);

    // Bars: reading stays within a few words; the skip and the jump back are found while the
    // sentence is still being read; the ad-lib is noticed.
    assert!(pct(0.5) <= 4.0, "median error {}", pct(0.5));
    assert!(off_during_adlib, "ad-lib not noticed");
    for k in [5usize, 7] {
        let d = first_in[k].expect("skip / jump back found");
        assert!(d < 0.8 * (truth[k].1 - truth[k].0), "piece {k} found late: {d:.1} s");
    }
    assert_eq!(last.state, "following");
}
