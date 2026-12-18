//! CR-28: a recording the user imports (audio, or a video's audio track) → script text, on this
//! PC with the local whisper model. Blocking: run it on a blocking thread.
//!
//! Decoding uses macOS's built-in `afconvert` (mp3, m4a/aac, wav, aiff, caf, and the audio track
//! of mp4/mov), so no media library is bundled. `afconvert` only writes to a file: the decoded
//! 16 kHz mono copy goes to a private (0700) temp folder and is deleted as soon as it has been
//! read, error or not ([`TempDir`]). This lives here, not in `ssc-stt`/`ssc-audio`, which never
//! touch disk (live call audio, `ssc-stt/tests/no_disk.rs`). The user's file is never copied
//! or kept; only the text is saved.

use ssc_core::{Result, SscError};
use ssc_stt::media::{MAX_SECONDS, SAMPLE_RATE};
use std::path::{Path, PathBuf};

pub use ssc_stt::media::{EXTENSIONS, is_media};

/// Decodes and transcribes `path`. `progress` gets 0–100 while whisper runs.
pub fn transcribe_file(path: &Path, progress: impl FnMut(i32) + 'static) -> Result<String> {
    let samples = decode_16k_mono(path)?;
    if samples.is_empty() {
        return Err(SscError::Invalid("the recording has no audio".into()));
    }
    run_whisper(&samples, progress)
}

#[cfg(feature = "local-stt")]
fn run_whisper(samples: &[i16], progress: impl FnMut(i32) + 'static) -> Result<String> {
    let model = crate::system::whisper_model_if_present().ok_or_else(|| {
        SscError::Unavailable(
            "the local speech model isn't downloaded yet (switch to local mode once to fetch it)".into(),
        )
    })?;
    let text = ssc_stt::media::transcribe(&model, samples, "en", progress)?;
    if text.trim().is_empty() {
        return Err(SscError::Invalid("no speech found in the recording".into()));
    }
    Ok(text)
}

#[cfg(not(feature = "local-stt"))]
fn run_whisper(_samples: &[i16], _progress: impl FnMut(i32) + 'static) -> Result<String> {
    Err(SscError::Unavailable("this build has no local speech-to-text (build with --features local-stt)".into()))
}

/// Removes its folder (and the decoded copy in it) when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("ssc-media-{}", std::process::id())).join(format!(
            "{:x}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        std::fs::create_dir_all(&dir).map_err(|e| SscError::Other(e.into()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| SscError::Other(e.into()))?;
        }
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Decodes `path` to 16 kHz mono 16-bit samples.
pub fn decode_16k_mono(path: &Path) -> Result<Vec<i16>> {
    if !cfg!(target_os = "macos") {
        return Err(SscError::Unavailable("importing audio or video is macOS-only for now".into()));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if !is_media(&name) {
        return Err(SscError::Invalid(format!("unsupported file type: {name} ({})", EXTENSIONS.join(", "))));
    }
    let tmp = TempDir::new()?;
    let out = tmp.0.join("audio.wav");
    let status = std::process::Command::new("/usr/bin/afconvert")
        .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
        .arg(path)
        .arg(&out)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| SscError::Unavailable(format!("afconvert: {e}")))?;
    if !status.success() {
        return Err(SscError::Invalid(format!(
            "couldn't read the audio in {name} (no audio track, or a format macOS can't decode)"
        )));
    }
    // 16 kHz × 2 bytes a second, plus the header: refuse a too-long recording before reading it.
    let len = std::fs::metadata(&out).map_err(|e| SscError::Other(e.into()))?.len();
    if len > MAX_SECONDS * u64::from(SAMPLE_RATE) * 2 + 64 * 1024 {
        return Err(SscError::Invalid(format!("{name} is longer than {} hours", MAX_SECONDS / 3600)));
    }
    let bytes = std::fs::read(&out).map_err(|e| SscError::Other(e.into()))?;
    drop(tmp);
    let samples = ssc_stt::media::parse_wav_pcm16_mono(&bytes)?;
    if samples.len() as u64 > MAX_SECONDS * u64::from(SAMPLE_RATE) {
        return Err(SscError::Invalid(format!("{name} is longer than {} hours", MAX_SECONDS / 3600)));
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real decoder on a real file: `say` makes speech, afconvert decodes it. macOS only.
    #[cfg(target_os = "macos")]
    #[test]
    fn decodes_a_real_recording() {
        let dir = std::env::temp_dir().join(format!("ssc-media-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let aiff = dir.join("hello.aiff");
        let ok = std::process::Command::new("/usr/bin/say").arg("-o").arg(&aiff).arg("Good morning everyone").status();
        if !ok.is_ok_and(|s| s.success()) {
            eprintln!("skipped: `say` unavailable");
            return;
        }
        let samples = decode_16k_mono(&aiff).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let secs = samples.len() as f64 / f64::from(SAMPLE_RATE);
        assert!((0.5..10.0).contains(&secs), "{secs} s");
        assert!(samples.iter().any(|&s| s.unsigned_abs() > 1000), "silent decode");
    }

    #[test]
    fn temp_folder_is_private_and_removed() {
        let t = TempDir::new().unwrap();
        let dir = t.0.clone();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        std::fs::write(dir.join("audio.wav"), b"x").unwrap();
        drop(t);
        assert!(!dir.exists());
    }

    #[test]
    fn other_files_are_refused_before_decoding() {
        assert!(decode_16k_mono(Path::new("/nonexistent/notes.pdf")).is_err());
    }

    /// Real whisper on a real file: `SSC_MEDIA_TEST=<file> [SSC_MEDIA_EXPECT=<word>] cargo test
    /// --release -p ssc-pipeline --features local-stt media::tests::transcribes_a_video -- --ignored
    /// --nocapture`. Needs the downloaded model. Measured 2026-12-18 (M-series, small.en, release):
    /// 71 s of speech in 12.2 s including model load; a 3 s mp4 video transcribed word for word.
    #[cfg(all(feature = "local-stt", target_os = "macos"))]
    #[test]
    #[ignore = "needs the whisper model and a media file"]
    fn transcribes_a_video() {
        let file = std::env::var("SSC_MEDIA_TEST").expect("SSC_MEDIA_TEST=<media file>");
        let model = crate::system::whisper_model_if_present().expect("whisper model downloaded");
        let samples = decode_16k_mono(Path::new(&file)).unwrap();
        let last = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(-1));
        let l2 = last.clone();
        let t = std::time::Instant::now();
        let text = ssc_stt::media::transcribe(&model, &samples, "en", move |p| {
            l2.store(p, std::sync::atomic::Ordering::SeqCst)
        })
        .unwrap();
        eprintln!(
            "{:.1}s audio in {:?}, progress {}: {text}",
            samples.len() as f64 / 16_000.0,
            t.elapsed(),
            last.load(std::sync::atomic::Ordering::SeqCst)
        );
        assert!(!text.trim().is_empty());
        if let Ok(want) = std::env::var("SSC_MEDIA_EXPECT") {
            assert!(text.to_lowercase().contains(&want.to_lowercase()), "{text}");
        }
    }
}
