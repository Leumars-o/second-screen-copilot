//! CR-27: mic echo guard. Without headphones the microphone also hears the other side through the
//! speakers, and its transcript repeats their words as "me". Those copies would mislabel the
//! transcript and feed the model the other side's words as the user's.
//!
//! The call audio (`Speaker::Them`) is transcribed from the system audio itself, so it is the
//! reference: a mic segment whose words mostly appeared in the call audio of the last
//! [`WINDOW_MS`] is an echo and is dropped. Short mic segments (under [`MIN_WORDS`]) are always
//! kept: "yes" or "okay" from the user must not vanish because the other side said it too.

use ssc_core::protocol::Speaker;
use ssc_core::types::TranscriptSegment;
use std::collections::{HashSet, VecDeque};

/// How far back call audio counts as the source of an echo.
pub const WINDOW_MS: u64 = 15_000;
/// Share of a mic segment's words found in recent call audio that marks it as an echo.
pub const OVERLAP: f64 = 0.6;
/// Mic segments shorter than this are never treated as echoes.
pub const MIN_WORDS: usize = 3;

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

#[derive(Default)]
pub struct EchoGuard {
    /// (end time, words) of recent call-audio segments, partials included: the mic's copy can
    /// finish before the call audio's final arrives.
    recent: VecDeque<(u64, Vec<String>)>,
}

impl EchoGuard {
    /// Feed every segment in arrival order; returns false for a mic segment that echoes the call.
    pub fn keep(&mut self, seg: &TranscriptSegment) -> bool {
        match seg.speaker {
            Speaker::Them => {
                let w = words(&seg.text);
                if !w.is_empty() {
                    self.recent.push_back((seg.t1_ms, w));
                }
                self.prune(seg.t1_ms);
                true
            }
            Speaker::Me => {
                self.prune(seg.t1_ms);
                !self.is_echo(&words(&seg.text))
            }
        }
    }

    fn prune(&mut self, now_ms: u64) {
        while self.recent.front().is_some_and(|(t1, _)| t1 + WINDOW_MS < now_ms) {
            self.recent.pop_front();
        }
    }

    fn is_echo(&self, mine: &[String]) -> bool {
        if mine.len() < MIN_WORDS {
            return false;
        }
        let heard: HashSet<&str> = self.recent.iter().flat_map(|(_, w)| w.iter().map(String::as_str)).collect();
        let hits = mine.iter().filter(|w| heard.contains(w.as_str())).count();
        hits as f64 / mine.len() as f64 >= OVERLAP
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(speaker: Speaker, text: &str, t1_ms: u64, is_final: bool) -> TranscriptSegment {
        TranscriptSegment {
            speaker,
            text: text.into(),
            is_final,
            t0_ms: t1_ms.saturating_sub(1000),
            t1_ms,
            ends_utterance: false,
        }
    }

    #[test]
    fn mic_copy_of_the_call_is_dropped() {
        let mut g = EchoGuard::default();
        assert!(g.keep(&seg(Speaker::Them, "How long have you worked with Rust?", 10_000, true)));
        // The mic heard the speakers: slightly different words, same sentence.
        assert!(!g.keep(&seg(Speaker::Me, "how long have you work with rust", 10_300, true)));
        // Partial copies too.
        assert!(!g.keep(&seg(Speaker::Me, "how long have you", 10_100, false)));
    }

    #[test]
    fn the_users_own_answer_is_kept() {
        let mut g = EchoGuard::default();
        g.keep(&seg(Speaker::Them, "How long have you worked with Rust?", 10_000, true));
        assert!(g.keep(&seg(Speaker::Me, "About four years, mostly on backend services.", 14_000, true)));
        // Repeating a couple of their words while answering is still the user talking.
        assert!(g.keep(&seg(Speaker::Me, "I have worked with Rust for four years in production.", 15_000, true)));
    }

    #[test]
    fn short_replies_are_never_echoes() {
        let mut g = EchoGuard::default();
        g.keep(&seg(Speaker::Them, "Okay, yes, sounds good.", 5_000, true));
        assert!(g.keep(&seg(Speaker::Me, "Yes, okay.", 5_200, true)));
    }

    #[test]
    fn old_call_audio_expires() {
        let mut g = EchoGuard::default();
        g.keep(&seg(Speaker::Them, "Tell me about your last project at work", 1_000, true));
        assert!(!g.keep(&seg(Speaker::Me, "tell me about your last project", 1_500, true)));
        // The same words long after are the user speaking, not an echo.
        assert!(g.keep(&seg(Speaker::Me, "tell me about your last project", 1_000 + WINDOW_MS + 2_000, true)));
    }
}
