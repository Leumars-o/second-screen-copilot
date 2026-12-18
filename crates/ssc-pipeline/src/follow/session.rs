//! A voice-follow session: the mic, a speech-to-text engine of the user's choice, and the
//! aligner. Runs apart from capture sessions (a prompter is used on calls and off them).

use super::align::{Aligner, FollowEvent};
use ssc_core::protocol::Mode;
use ssc_core::secrets::{SecretKey, SecretStore};
use ssc_core::traits::{AudioSource, Clock, SttEngine, SystemClock};
use ssc_core::types::TranscriptSegment;
use ssc_core::{Result, SscError};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Which engine listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    /// Cloud: partial results every few hundred ms, so the place is known closely.
    Deepgram,
    /// On this Mac: results 1–2 s late, so the prompter leans on the measured pace.
    Whisper,
}

impl Engine {
    /// How far past the last heard word the prompter may scroll on its own, in seconds. Whisper
    /// reports late, so the text runs further ahead before it waits for the transcript.
    pub fn lead_s(self) -> f32 {
        match self {
            Self::Deepgram => 2.5,
            Self::Whisper => 4.0,
        }
    }
}

/// Which engines can be used now. Deepgram never in Local-only mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Engines {
    pub deepgram: bool,
    pub whisper: bool,
}

pub fn engines(mode: Mode, secrets: &dyn SecretStore) -> Engines {
    let deepgram =
        mode == Mode::Cloud && secrets.get(&SecretKey::Deepgram).ok().flatten().is_some_and(|k| !k.is_empty());
    let whisper = cfg!(feature = "local-stt") && crate::system::whisper_model_if_present().is_some();
    Engines { deepgram, whisper }
}

/// Builds the engine (blocking: whisper loads its model). Errors say why it can't be used.
pub fn build_engine(engine: Engine, mode: Mode, secrets: &dyn SecretStore) -> Result<Arc<dyn SttEngine>> {
    match engine {
        Engine::Deepgram => {
            if mode != Mode::Cloud {
                return Err(SscError::Invalid("Local-only mode: Deepgram (cloud) is off. Pick Whisper.".into()));
            }
            let key = secrets
                .get(&SecretKey::Deepgram)?
                .filter(|k| !k.is_empty())
                .ok_or_else(|| SscError::Invalid("No Deepgram key (Settings → API keys).".into()))?;
            Ok(Arc::new(ssc_stt::DeepgramStt::new(ssc_stt::DeepgramConfig::default(), key)))
        }
        Engine::Whisper => whisper(),
    }
}

#[cfg(feature = "local-stt")]
fn whisper() -> Result<Arc<dyn SttEngine>> {
    let path = crate::system::whisper_model_if_present()
        .ok_or_else(|| SscError::Invalid("The local speech model isn't downloaded yet.".into()))?;
    let mut cfg = ssc_stt::WhisperConfig::new(path);
    // Partials more often than for calls: the prompter wants the place, not the final wording.
    cfg.partial_every_ms = 700;
    Ok(Arc::new(ssc_stt::WhisperStt::new(cfg)?))
}

#[cfg(not(feature = "local-stt"))]
fn whisper() -> Result<Arc<dyn SttEngine>> {
    Err(SscError::Invalid("This build has no local speech-to-text.".into()))
}

pub type Emit = Arc<dyn Fn(FollowEvent) + Send + Sync>;

/// The default microphone.
pub fn default_mic() -> Arc<dyn AudioSource> {
    Arc::new(ssc_audio::MicSource::default())
}

pub struct FollowSession {
    cancel: CancellationToken,
    aligner: Arc<Mutex<Aligner>>,
    clock: Arc<dyn Clock>,
}

impl FollowSession {
    /// Starts listening. Every transcript update becomes one [`FollowEvent`] through `emit`.
    pub fn start(stt: Arc<dyn SttEngine>, mic: Arc<dyn AudioSource>, aligner: Aligner, emit: Emit) -> Result<Self> {
        Self::start_with(stt, mic, aligner, emit, Arc::new(SystemClock))
    }

    pub fn start_with(
        stt: Arc<dyn SttEngine>,
        mic: Arc<dyn AudioSource>,
        aligner: Aligner,
        emit: Emit,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        let cancel = CancellationToken::new();
        let (atx, arx) = mpsc::channel(64);
        let (stx, mut srx) = mpsc::channel::<TranscriptSegment>(64);
        stt.start(arx, stx, cancel.clone())?;
        if let Err(e) = mic.start(atx, cancel.clone()) {
            cancel.cancel();
            return Err(e);
        }
        let aligner = Arc::new(Mutex::new(aligner));
        let (a, c, clk) = (aligner.clone(), cancel.clone(), clock.clone());
        tokio::spawn(async move {
            loop {
                let seg = tokio::select! {
                    _ = c.cancelled() => break,
                    seg = srx.recv() => match seg { Some(s) => s, None => break },
                };
                if seg.text.trim().is_empty() {
                    continue;
                }
                let ev = a.lock().unwrap().on_segment(&seg, clk.now_ms());
                emit(ev);
            }
        });
        Ok(Self { cancel, aligner, clock })
    }

    /// The user moved the text: carry on from `token`.
    pub fn seek(&self, token: u32) {
        self.aligner.lock().unwrap().seek(token, self.clock.now_ms());
    }

    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

impl Drop for FollowSession {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follow::align::ScriptWords;
    use ssc_core::protocol::Speaker;
    use ssc_core::types::AudioChunk;
    use ssc_memory::rich::RichDoc;

    /// An engine that "hears" fixed text as soon as it gets audio.
    struct Fake(Vec<&'static str>);
    impl SttEngine for Fake {
        fn start(
            &self,
            mut rx: mpsc::Receiver<AudioChunk>,
            tx: mpsc::Sender<TranscriptSegment>,
            _c: CancellationToken,
        ) -> Result<()> {
            let lines = self.0.clone();
            tokio::spawn(async move {
                let mut t = 0;
                for (k, text) in lines.into_iter().enumerate() {
                    let _ = rx.recv().await;
                    t += 2000;
                    let seg = TranscriptSegment {
                        speaker: Speaker::Me,
                        text: text.into(),
                        is_final: true,
                        t0_ms: t - 2000,
                        t1_ms: t,
                        ends_utterance: k % 2 == 1,
                    };
                    let _ = tx.send(seg).await;
                }
            });
            Ok(())
        }
    }
    struct Mic;
    impl AudioSource for Mic {
        fn start(&self, tx: mpsc::Sender<AudioChunk>, cancel: CancellationToken) -> Result<()> {
            tokio::spawn(async move {
                while !cancel.is_cancelled() {
                    if tx.send(AudioChunk { speaker: Speaker::Me, t0_ms: 0, samples: vec![0; 160] }).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            });
            Ok(())
        }
    }

    #[tokio::test]
    async fn heard_speech_becomes_places() {
        let doc = RichDoc::from_plain(
            "Good morning everyone and thanks for coming.\n\nToday we look at the booth design together.",
        );
        let aligner = Aligner::new(ScriptWords::new(&doc, &[0]));
        let (etx, mut erx) = mpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |e| {
            let _ = etx.send(e);
        });
        let stt = Arc::new(Fake(vec!["good morning everyone and thanks", "for coming", "today we look at the booth"]));
        let s = FollowSession::start(stt, Arc::new(Mic), aligner, emit).unwrap();
        let mut last = None;
        for _ in 0..3 {
            last = Some(tokio::time::timeout(std::time::Duration::from_secs(2), erx.recv()).await.unwrap().unwrap());
        }
        let e = last.unwrap();
        assert_eq!(e.state, "following");
        assert_eq!(e.token, 12, "\"booth\" is the 13th word");
        s.stop();
    }

    #[test]
    fn local_mode_never_uses_deepgram() {
        let secrets = ssc_core::secrets::MemorySecretStore::default();
        secrets.set(&SecretKey::Deepgram, &ssc_core::secrets::Secret::new("k")).unwrap();
        assert!(engines(Mode::Cloud, &secrets).deepgram);
        assert!(!engines(Mode::Local, &secrets).deepgram);
        assert!(build_engine(Engine::Deepgram, Mode::Local, &secrets).is_err());
        let none = ssc_core::secrets::MemorySecretStore::default();
        assert!(!engines(Mode::Cloud, &none).deepgram);
    }
}
