//! CR-28: the in-memory half of importing a recording as a teleprompter script: parse the
//! decoded 16 kHz mono WAV and transcribe it with whisper. Decoding the user's file (which needs
//! a temp file) lives in `ssc_pipeline::media`, outside this crate: nothing here touches disk
//! (`tests/no_disk.rs`).

use ssc_core::{Result, SscError};
#[cfg(feature = "local-stt")]
use std::path::Path;

pub const SAMPLE_RATE: u32 = 16_000;
/// Longest recording accepted (whisper on a laptop takes minutes per hour of audio).
pub const MAX_SECONDS: u64 = 2 * 60 * 60;

/// File extensions offered in the picker and accepted here.
pub const EXTENSIONS: &[&str] = &["mp3", "m4a", "aac", "wav", "aif", "aiff", "caf", "mp4", "m4v", "mov"];

pub fn is_media(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// The samples of a 16 kHz mono 16-bit PCM WAV (as `afconvert` writes it: RIFF with `fmt `,
/// possibly a `FLLR` padding chunk, then `data`).
pub fn parse_wav_pcm16_mono(b: &[u8]) -> Result<Vec<i16>> {
    let bad = |why: &str| SscError::Invalid(format!("decoded audio: {why}"));
    if b.get(0..4) != Some(b"RIFF") || b.get(8..12) != Some(b"WAVE") {
        return Err(bad("not a WAV file"));
    }
    let mut i = 12;
    let mut fmt_ok = false;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32_at(b, i + 4).ok_or_else(|| bad("truncated"))? as usize;
        let body = i + 8;
        if id == b"fmt " {
            let format = u16_at(b, body).ok_or_else(|| bad("truncated fmt"))?;
            let channels = u16_at(b, body + 2).ok_or_else(|| bad("truncated fmt"))?;
            let rate = u32_at(b, body + 4).ok_or_else(|| bad("truncated fmt"))?;
            let bits = u16_at(b, body + 14).ok_or_else(|| bad("truncated fmt"))?;
            // WAVE_FORMAT_EXTENSIBLE (afconvert writes it for video input): the real format is
            // the first two bytes of the sub-format GUID, after cbSize and the 6 bytes before it.
            let format =
                if format == 0xFFFE { u16_at(b, body + 24).ok_or_else(|| bad("truncated fmt"))? } else { format };
            if format != 1 || channels != 1 || rate != SAMPLE_RATE || bits != 16 {
                return Err(bad(&format!(
                    "expected 16 kHz mono 16-bit PCM, got format {format}, {channels} ch, {rate} Hz, {bits} bit"
                )));
            }
            fmt_ok = true;
        } else if id == b"data" {
            if !fmt_ok {
                return Err(bad("data before fmt"));
            }
            let end = (body + len).min(b.len());
            return Ok(b[body..end].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect());
        }
        i = body + len + (len & 1);
    }
    Err(bad("no audio data"))
}

/// A recognised stretch of speech, times in ms.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub t0_ms: u64,
    pub t1_ms: u64,
    pub text: String,
}

/// Pieces joined into script text: a pause of at least `gap_ms` starts a new paragraph.
pub fn paragraphs(pieces: &[Piece], gap_ms: u64) -> String {
    let mut out = String::new();
    let mut last_end: Option<u64> = None;
    for p in pieces {
        let t = p.text.trim();
        if t.is_empty() {
            continue;
        }
        match last_end {
            None => {}
            Some(end) if p.t0_ms.saturating_sub(end) >= gap_ms => out.push_str("\n\n"),
            Some(_) => out.push(' '),
        }
        out.push_str(t);
        last_end = Some(p.t1_ms);
    }
    out
}

/// Transcribes 16 kHz mono samples with whisper. `progress` gets 0–100.
#[cfg(feature = "local-stt")]
pub fn transcribe(
    model: &Path,
    samples: &[i16],
    language: &str,
    progress: impl FnMut(i32) + 'static,
) -> Result<String> {
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};
    let path = model.to_str().ok_or_else(|| SscError::Invalid("model path is not UTF-8".into()))?;
    let ctx = WhisperContext::new_with_params(path, WhisperContextParameters::default())
        .map_err(|e| SscError::Unavailable(format!("whisper model {path}: {e}")))?;
    let mut state = ctx.create_state().map_err(|e| SscError::Unavailable(format!("whisper state: {e}")))?;
    let audio: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32_768.0).collect();
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_language(Some(language));
    params.set_n_threads(std::thread::available_parallelism().map(|n| n.get().min(8) as i32).unwrap_or(4));
    // Context across whisper's 30 s windows keeps names and wording consistent in long files.
    params.set_no_context(false);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_progress_callback_safe(progress);
    state.full(params, &audio).map_err(|e| SscError::Unavailable(format!("whisper: {e}")))?;
    let pieces: Vec<Piece> = state
        .as_iter()
        .filter_map(|seg| {
            let text = seg.to_str_lossy().ok()?.to_string();
            // whisper timestamps are in 10 ms units.
            Some(Piece {
                t0_ms: seg.start_timestamp().max(0) as u64 * 10,
                t1_ms: seg.end_timestamp().max(0) as u64 * 10,
                text,
            })
        })
        .collect();
    Ok(paragraphs(&pieces, 1_500))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(samples: &[i16], rate: u32, channels: u16, with_fllr: bool) -> Vec<u8> {
        wav_fmt(samples, rate, channels, with_fllr, false)
    }

    fn wav_fmt(samples: &[i16], rate: u32, channels: u16, with_fllr: bool, extensible: bool) -> Vec<u8> {
        let mut b = Vec::new();
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(b"WAVE");
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&(if extensible { 40u32 } else { 16 }).to_le_bytes());
        b.extend_from_slice(&(if extensible { 0xFFFEu16 } else { 1 }).to_le_bytes());
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2 * u32::from(channels)).to_le_bytes());
        b.extend_from_slice(&(2 * channels).to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        if extensible {
            b.extend_from_slice(&22u16.to_le_bytes()); // cbSize
            b.extend_from_slice(&16u16.to_le_bytes()); // valid bits
            b.extend_from_slice(&4u32.to_le_bytes()); // channel mask
            b.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]); // KSDATAFORMAT_SUBTYPE_PCM
        }
        if with_fllr {
            b.extend_from_slice(b"FLLR");
            b.extend_from_slice(&3u32.to_le_bytes());
            b.extend_from_slice(&[0, 0, 0, 0]); // 3 bytes + pad
        }
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(&data);
        b
    }

    #[test]
    fn parses_afconvert_style_wav() {
        let s = [1i16, -2, 300, i16::MIN, i16::MAX];
        assert_eq!(parse_wav_pcm16_mono(&wav(&s, 16_000, 1, true)).unwrap(), s);
        assert_eq!(parse_wav_pcm16_mono(&wav(&s, 16_000, 1, false)).unwrap(), s);
        // Video input: afconvert writes WAVE_FORMAT_EXTENSIBLE.
        assert_eq!(parse_wav_pcm16_mono(&wav_fmt(&s, 16_000, 1, true, true)).unwrap(), s);
    }

    #[test]
    fn rejects_other_formats() {
        assert!(parse_wav_pcm16_mono(&wav(&[0; 4], 44_100, 1, false)).is_err());
        assert!(parse_wav_pcm16_mono(&wav(&[0; 4], 16_000, 2, false)).is_err());
        assert!(parse_wav_pcm16_mono(b"ID3 not a wav").is_err());
    }

    #[test]
    fn pauses_become_paragraphs() {
        let p = |t0, t1, s: &str| Piece { t0_ms: t0, t1_ms: t1, text: s.into() };
        let text = paragraphs(
            &[p(0, 2000, " Good morning."), p(2200, 4000, "Thanks for coming."), p(7000, 9000, "First, the numbers.")],
            1500,
        );
        assert_eq!(text, "Good morning. Thanks for coming.\n\nFirst, the numbers.");
    }

    #[test]
    fn media_types() {
        assert!(is_media("Talk.MP4") && is_media("a.m4a") && is_media("x.mov"));
        assert!(!is_media("notes.pdf") && !is_media("clip.webm") && !is_media("noext"));
    }
}
