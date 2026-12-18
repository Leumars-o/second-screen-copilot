//! Where in the script the speaker is, from what the speech-to-text heard. Plain code: no
//! model in the loop, so it is fast, testable and the same every time.
//!
//! - The script's spoken words (only the styles the user reads aloud) are normalized
//!   ([`super::norm`]); each keeps a reference to the word on screen ([`TokenRef`]).
//! - Every transcript update, the last [`WINDOW`] heard words are aligned (Smith-Waterman, word
//!   similarity from [`super::norm::sim`]) against the script around the current place. Missing,
//!   extra and misheard words cost a little; paraphrased stretches simply don't match.
//! - No match nearby: a bigram index proposes places anywhere in the script (a skip ahead or a
//!   jump back), each checked by the same alignment with a stricter bar.
//! - [`OFF_SCRIPT_WORDS`] heard words without a match: off script. The place is kept as a
//!   bookmark; the next match anywhere picks the speaker up there.

use super::norm;
use ssc_core::types::TranscriptSegment;
use ssc_memory::rich::RichDoc;
use std::collections::{HashMap, VecDeque};

/// A word on screen: block, run, and its UTF-16 start and end in the run's text (what a DOM
/// Range needs).
pub type TokenRef = [u32; 4];

/// Heard words aligned each update.
pub const WINDOW: usize = 12;
/// Heard words in a row without a match that mean "off script" (about 3–4 s of speech).
pub const OFF_SCRIPT_WORDS: u64 = 8;
/// How far around the current place the nearby search looks (normalized words).
const BEHIND: usize = 20;
const AHEAD: usize = 160;
/// Tokens a second before any speech is measured (about 140 words a minute).
pub const DEFAULT_RATE: f32 = 2.3;

/// The script as the aligner sees it.
#[derive(Debug, Clone, Default)]
pub struct ScriptWords {
    /// Words on screen that are read aloud.
    pub tokens: Vec<TokenRef>,
    /// Normalized words, in order.
    words: Vec<String>,
    /// Normalized word → token.
    owner: Vec<u32>,
    /// Token → its first normalized word.
    first: Vec<u32>,
}

impl ScriptWords {
    /// The read-aloud words of `doc` (runs whose style is in `spoken`).
    pub fn new(doc: &RichDoc, spoken: &[u16]) -> Self {
        let mut s = Self::default();
        for (bi, block) in doc.blocks.iter().enumerate() {
            for (ri, run) in block.runs.iter().enumerate() {
                if !spoken.contains(&run.s) {
                    continue;
                }
                let mut u16_pos = 0u32;
                let mut start: Option<(u32, usize)> = None; // (utf16 start, byte start)
                let text = &run.t;
                let push = |s: &mut Self, a: u32, b: u32, word: &str| {
                    let norms = norm::words(word);
                    if norms.is_empty() {
                        return;
                    }
                    let t = s.tokens.len() as u32;
                    s.tokens.push([bi as u32, ri as u32, a, b]);
                    s.first.push(s.words.len() as u32);
                    for w in norms {
                        s.words.push(w);
                        s.owner.push(t);
                    }
                };
                for (byte, ch) in text.char_indices() {
                    if ch.is_whitespace() {
                        if let Some((a, b0)) = start.take() {
                            push(&mut s, a, u16_pos, &text[b0..byte]);
                        }
                    } else if start.is_none() {
                        start = Some((u16_pos, byte));
                    }
                    u16_pos += ch.len_utf16() as u32;
                }
                if let Some((a, b0)) = start {
                    push(&mut s, a, u16_pos, &text[b0..]);
                }
            }
        }
        s
    }

    pub fn len_words(&self) -> usize {
        self.words.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing matched yet.
    Waiting,
    Following,
    /// The speaker left the script; `bookmark` is the token where.
    OffScript {
        bookmark: u32,
    },
}

/// What the prompter needs after each update.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FollowEvent {
    /// The token last spoken (0 before any match).
    pub token: u32,
    /// "waiting", "following" or "off_script".
    pub state: &'static str,
    pub bookmark: Option<u32>,
    /// Measured pace, tokens a second.
    pub rate: f32,
    /// How long ago `token` was spoken (transcription delay included), ms.
    pub age_ms: u64,
    /// Speech is going on (false once the engine marks the end of an utterance).
    pub speaking: bool,
    /// This update moved the place by a jump (skip ahead, back, or a return from off script).
    pub jumped: bool,
}

#[derive(Debug, Clone, Copy)]
struct Heard<'a> {
    word: &'a str,
    t_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Hit {
    /// Script word aligned to the last aligned heard word.
    j: usize,
    /// That heard word (index in the window).
    i: usize,
    score: f32,
    matches: u32,
}

pub struct Aligner {
    s: ScriptWords,
    bigrams: HashMap<(u32, u32), Vec<u32>>,
    vocab: HashMap<String, u32>,
    pos: Option<usize>,
    pos_time: u64,
    state: State,
    finals: VecDeque<(String, u64)>,
    partial: Vec<(String, u64)>,
    finals_total: u64,
    matched_at: u64,
    rate: f32,
    speaking: bool,
}

impl Aligner {
    pub fn new(s: ScriptWords) -> Self {
        let mut vocab: HashMap<String, u32> = HashMap::new();
        let ids: Vec<u32> = s
            .words
            .iter()
            .map(|w| {
                let n = vocab.len() as u32;
                *vocab.entry(w.clone()).or_insert(n)
            })
            .collect();
        let mut bigrams: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
        for k in 1..ids.len() {
            bigrams.entry((ids[k - 1], ids[k])).or_default().push(k as u32);
        }
        Self {
            s,
            bigrams,
            vocab,
            pos: None,
            pos_time: 0,
            state: State::Waiting,
            finals: VecDeque::new(),
            partial: Vec::new(),
            finals_total: 0,
            matched_at: 0,
            rate: DEFAULT_RATE,
            speaking: false,
        }
    }

    pub fn tokens(&self) -> &[TokenRef] {
        &self.s.tokens
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The user moved the text (wheel, click): carry on from `token`, forgetting what was heard.
    pub fn seek(&mut self, token: u32, now_ms: u64) {
        let Some(&w) = self.s.first.get(token as usize) else { return };
        self.pos = Some(w as usize);
        self.pos_time = now_ms;
        self.state = State::Following;
        self.finals.clear();
        self.partial.clear();
        self.matched_at = self.finals_total;
    }

    fn total(&self) -> u64 {
        self.finals_total + self.partial.len() as u64
    }

    /// One transcript update (partial or final) → where the speaker is now.
    pub fn on_segment(&mut self, seg: &TranscriptSegment, now_ms: u64) -> FollowEvent {
        let words: Vec<String> =
            seg.text.split_whitespace().flat_map(norm::words).filter(|w| !norm::is_filler(w)).collect();
        let n = words.len() as u64;
        let timed: Vec<(String, u64)> = words
            .into_iter()
            .enumerate()
            .map(|(k, w)| {
                let t = seg.t0_ms + (seg.t1_ms.saturating_sub(seg.t0_ms)) * (k as u64 + 1) / n.max(1);
                (w, t)
            })
            .collect();
        if seg.is_final {
            self.finals_total += n;
            self.finals.extend(timed);
            while self.finals.len() > 2 * WINDOW {
                self.finals.pop_front();
            }
            self.partial.clear();
            self.speaking = !seg.ends_utterance;
        } else {
            self.partial = timed;
            self.speaking = true;
        }
        let jumped = self.update();
        self.event(now_ms, jumped)
    }

    fn event(&self, now_ms: u64, jumped: bool) -> FollowEvent {
        let token = self.pos.map(|p| self.s.owner[p]).unwrap_or(0);
        let (state, bookmark) = match self.state {
            State::Waiting => ("waiting", None),
            State::Following => ("following", None),
            State::OffScript { bookmark } => ("off_script", Some(bookmark)),
        };
        FollowEvent {
            token,
            state,
            bookmark,
            rate: self.rate,
            age_ms: if self.pos.is_some() { now_ms.saturating_sub(self.pos_time) } else { 0 },
            speaking: self.speaking,
            jumped,
        }
    }

    /// Returns true when the place jumped.
    fn update(&mut self) -> bool {
        let heard: Vec<Heard> =
            self.finals.iter().chain(self.partial.iter()).map(|(w, t)| Heard { word: w.as_str(), t_ms: *t }).collect();
        let heard = &heard[heard.len().saturating_sub(WINDOW)..];
        let total = self.total();
        if heard.len() < 2 {
            return false;
        }
        let m = heard.len();
        let nearby = self.pos.and_then(|p| {
            let lo = p.saturating_sub(BEHIND);
            let hi = (p + AHEAD).min(self.s.words.len());
            self.align(heard, lo, hi).filter(|h| h.matches >= 2 && (h.matches >= 3 || h.j <= p + 30) && h.score >= 3.5)
        });
        let (hit, far) = match nearby {
            Some(h) => (Some(h), false),
            None => (self.search(heard), true),
        };
        let Some(hit) = hit else {
            if total.saturating_sub(self.matched_at) >= OFF_SCRIPT_WORDS
                && let (State::Following, Some(p)) = (self.state, self.pos)
            {
                self.state = State::OffScript { bookmark: self.s.owner[p] };
            }
            return false;
        };
        // Heard words after the aligned end did not match.
        self.matched_at = total.saturating_sub((m - 1 - hit.i) as u64);
        let t = heard[hit.i].t_ms;
        let was_off = matches!(self.state, State::OffScript { .. });
        self.state = State::Following;
        let Some(p) = self.pos else {
            self.pos = Some(hit.j);
            self.pos_time = t;
            return true;
        };
        if hit.j <= p && p - hit.j <= 3 && !far {
            // Re-heard or a small step back: stay.
            return false;
        }
        let (tok_old, tok_new) = (self.s.owner[p], self.s.owner[hit.j]);
        let jumped = far || was_off || hit.j < p || tok_new.saturating_sub(tok_old) > 40;
        if !jumped && t > self.pos_time + 400 {
            let inst = (tok_new - tok_old) as f32 / ((t - self.pos_time) as f32 / 1000.0);
            self.rate = 0.7 * self.rate + 0.3 * inst.clamp(0.8, 5.0);
        }
        self.pos = Some(hit.j);
        self.pos_time = t;
        jumped
    }

    /// Places anywhere in the script that share word pairs with what was heard, best checked
    /// one first. A jump needs more evidence than a step.
    fn search(&self, heard: &[Heard]) -> Option<Hit> {
        let ids: Vec<Option<u32>> = heard.iter().map(|h| self.vocab.get(h.word).copied()).collect();
        let mut votes: HashMap<i64, u32> = HashMap::new();
        for k in 1..ids.len() {
            if let (Some(a), Some(b)) = (ids[k - 1], ids[k]) {
                for &pos in self.bigrams.get(&(a, b)).map(Vec::as_slice).unwrap_or(&[]) {
                    // Where the window would start in the script, bucketed to absorb small drift.
                    *votes.entry((i64::from(pos) - k as i64).div_euclid(4)).or_default() += 1;
                }
            }
        }
        let mut cands: Vec<(i64, u32)> = votes.into_iter().filter(|(_, v)| *v >= 2).collect();
        cands.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let need = if self.pos.is_none() { 3 } else { 4 };
        let mut best: Option<Hit> = None;
        for (bucket, _) in cands.into_iter().take(4) {
            let start = (bucket * 4).max(0) as usize;
            let lo = start.saturating_sub(8);
            let hi = (start + heard.len() + 12).min(self.s.words.len());
            if let Some(h) = self.align(heard, lo, hi)
                && h.matches >= need
                && h.score >= 2.0 * need as f32 - 1.0
                && best.is_none_or(|b| h.score > b.score)
            {
                best = Some(h);
            }
        }
        best
    }

    /// Local alignment of the heard words against script words `lo..hi`, ending at one of the
    /// last three heard words (a later one preferred).
    fn align(&self, heard: &[Heard], lo: usize, hi: usize) -> Option<Hit> {
        if lo >= hi {
            return None;
        }
        let (m, n) = (heard.len(), hi - lo);
        const GAP: f32 = 0.7;
        const MISMATCH: f32 = 1.0;
        let mut h = vec![0f32; (m + 1) * (n + 1)];
        let mut c = vec![0u32; (m + 1) * (n + 1)];
        let at = |i: usize, j: usize| i * (n + 1) + j;
        let mut best: Option<Hit> = None;
        for i in 1..=m {
            for j in 1..=n {
                let s = norm::sim(heard[i - 1].word, &self.s.words[lo + j - 1]);
                let diag = h[at(i - 1, j - 1)] + if s > 0.0 { 2.0 * s } else { -MISMATCH };
                let up = h[at(i - 1, j)] - GAP;
                let left = h[at(i, j - 1)] - GAP;
                let (v, cnt) = if diag >= up && diag >= left && diag > 0.0 {
                    (diag, c[at(i - 1, j - 1)] + u32::from(s > 0.0))
                } else if up >= left && up > 0.0 {
                    (up, c[at(i - 1, j)])
                } else if left > 0.0 {
                    (left, c[at(i, j - 1)])
                } else {
                    (0.0, 0)
                };
                h[at(i, j)] = v;
                c[at(i, j)] = cnt;
                // Only alignments whose last step is a match at this cell end here.
                if i + 3 > m && s > 0.0 && v > 0.0 {
                    let score = v - 0.5 * (m - i) as f32;
                    if best.is_none_or(|b| score > b.score) {
                        best = Some(Hit { j: lo + j - 1, i: i - 1, score, matches: cnt });
                    }
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssc_core::protocol::Speaker;
    use ssc_memory::rich::{Block, Run, Style};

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

    fn style(bold: bool, italic: bool, words: usize) -> Style {
        Style {
            font: "Carlito".into(),
            bold,
            italic,
            mono: false,
            color: None,
            shown: None,
            size: 11.0,
            rel: 1.0,
            words,
            sample: String::new(),
        }
    }

    /// The script with a bold "SAY:" label and an italic direction around every line.
    fn doc() -> RichDoc {
        let blocks = SCRIPT
            .iter()
            .flat_map(|line| {
                [
                    Block {
                        gap: 1.0,
                        indent: 0.0,
                        runs: vec![Run { s: 1, t: "SAY: ".into() }, Run { s: 0, t: (*line).into() }],
                    },
                    Block { gap: 1.0, indent: 0.0, runs: vec![Run { s: 2, t: "(pause 1 second)".into() }] },
                ]
            })
            .collect();
        RichDoc { styles: vec![style(false, false, 100), style(true, false, 8), style(false, true, 24)], blocks }
    }

    fn aligner() -> Aligner {
        Aligner::new(ScriptWords::new(&doc(), &[0]))
    }

    /// The token texts as written, to state expectations readably.
    fn token_text(a: &Aligner, t: u32) -> String {
        let [b, r, s, e] = a.tokens()[t as usize];
        let run = &doc().blocks[b as usize].runs[r as usize].t;
        let u: Vec<u16> = run.encode_utf16().collect();
        String::from_utf16(&u[s as usize..e as usize]).unwrap()
    }

    /// Speaks `text` at 2.5 words a second from `t0`: a partial every 3 words, then a final.
    /// Returns the events and the time after.
    fn speak(a: &mut Aligner, text: &str, t0: u64) -> (Vec<FollowEvent>, u64) {
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut ev = Vec::new();
        let step = 400;
        for k in (3..=words.len()).step_by(3).chain(std::iter::once(words.len())) {
            let t1 = t0 + k as u64 * step;
            let seg = TranscriptSegment {
                speaker: Speaker::Me,
                text: words[..k].join(" "),
                is_final: k == words.len(),
                t0_ms: t0,
                t1_ms: t1,
                ends_utterance: k == words.len(),
            };
            ev.push(a.on_segment(&seg, t1 + 300));
        }
        (ev, t0 + words.len() as u64 * step + 600)
    }

    #[test]
    fn tokens_are_the_spoken_words_only() {
        let a = aligner();
        let all: usize = SCRIPT.iter().map(|l| l.split_whitespace().count()).sum();
        assert_eq!(a.tokens().len(), all, "labels and directions are not tokens");
        assert_eq!(token_text(&a, 0), "Good");
        assert_eq!(token_text(&a, 1), "morning");
        assert_eq!(a.tokens()[0], [0, 1, 0, 4], "block 0, run 1 (after the label)");
        assert_eq!(a.tokens()[14][0], 2, "second line lives in block 2");
    }

    #[test]
    fn utf16_offsets_for_the_page() {
        let d = RichDoc {
            styles: vec![style(false, false, 3)],
            blocks: vec![Block { gap: 0.0, indent: 0.0, runs: vec![Run { s: 0, t: "Café 😀 — naïve".into() }] }],
        };
        let s = ScriptWords::new(&d, &[0]);
        // "Café" 0..4, "😀" is no word, "—" is no word, "naïve" 10..15 (the emoji is 2 UTF-16 units).
        assert_eq!(s.tokens, vec![[0, 0, 0, 4], [0, 0, 10, 15]]);
    }

    #[test]
    fn follows_a_straight_reading() {
        let mut a = aligner();
        let mut t = 0;
        let mut last = 0;
        for line in SCRIPT {
            let (ev, t2) = speak(&mut a, line, t);
            t = t2;
            let e = ev.last().unwrap();
            assert_eq!(e.state, "following");
            assert!(e.token >= last, "never goes back on a straight reading");
            last = e.token;
            let want = line.split_whitespace().last().unwrap();
            assert_eq!(token_text(&a, e.token), want, "end of: {line}");
        }
        // 2.5 words a second spoken; the measured pace is close.
        let rate = a.event(t, false).rate;
        assert!((rate - 2.5).abs() < 0.4, "rate {rate}");
    }

    #[test]
    fn tolerates_paraphrase_fillers_and_misheard_words() {
        let mut a = aligner();
        let (ev, t) = speak(
            &mut a,
            "Good morning everybody, um, thanks for joining this quarterly review of the exhibition project",
            0,
        );
        assert_eq!(token_text(&a, ev.last().unwrap().token), "project.");
        let (ev, _) = speak(
            &mut a,
            "before I draw anything I gotta read the clients brief and uh check it against the show regulation",
            t,
        );
        let e = ev.last().unwrap();
        assert_eq!(e.state, "following");
        assert_eq!(token_text(&a, e.token), "regulations.");
        assert!(!e.jumped);
    }

    #[test]
    fn numbers_match_however_they_are_written() {
        let mut a = aligner();
        let (_, t) = speak(&mut a, SCRIPT[3], 0);
        let (ev, _) =
            speak(&mut a, "Section 4 says the maximum solid wall height is one thousand two hundred millimetres", t);
        assert_eq!(token_text(&a, ev.last().unwrap().token), "millimetres,");
    }

    #[test]
    fn skipping_ahead_and_jumping_back() {
        let mut a = aligner();
        let (_, t) = speak(&mut a, SCRIPT[0], 0);
        // Skip lines 1–4.
        let (ev, t) = speak(&mut a, SCRIPT[5], t);
        let e = ev.last().unwrap();
        assert_eq!(token_text(&a, e.token), "transparent.");
        assert!(ev.iter().any(|e| e.jumped));
        // Back to line 2.
        let (ev, _) = speak(&mut a, SCRIPT[2], t);
        let e = ev.last().unwrap();
        assert_eq!(token_text(&a, e.token), "booth.");
        assert!(ev.iter().any(|e| e.jumped));
    }

    #[test]
    fn off_script_keeps_a_bookmark_and_picks_up_anywhere() {
        let mut a = aligner();
        let (_, t) = speak(&mut a, SCRIPT[0], 0);
        let (_, t) = speak(&mut a, SCRIPT[1], t);
        let here = a.event(t, false).token;
        let (ev, t) =
            speak(&mut a, "by the way if anyone has questions about parking just ask me after we finish today", t);
        let e = ev.last().unwrap();
        assert_eq!(e.state, "off_script");
        // The bookmark is where they left (an ad-lib starting with "by the …" may take the
        // script's next "The" first: one word is fine).
        let mark = e.bookmark.unwrap();
        assert!(mark.abs_diff(here) <= 1, "{mark} vs {here}");
        assert_eq!(e.token, mark, "the place does not move while off script");
        // Back where they left off.
        let (ev, t) = speak(&mut a, SCRIPT[2], t);
        assert_eq!(ev.last().unwrap().state, "following");
        assert_eq!(token_text(&a, ev.last().unwrap().token), "booth.");
        // Off again, then back somewhere else.
        let (_, t) = speak(&mut a, "sorry my cat just walked across the keyboard give me one second please", t);
        assert_eq!(a.state(), State::OffScript { bookmark: a.event(t, false).token });
        let (ev, _) = speak(&mut a, SCRIPT[6], t);
        assert_eq!(token_text(&a, ev.last().unwrap().token), "aisle.");
    }

    #[test]
    fn short_common_phrases_do_not_cause_jumps() {
        let mut a = aligner();
        let (_, t) = speak(&mut a, SCRIPT[0], 0);
        let before = a.event(t, false).token;
        // "the show" and "the brief" occur later; two words are not enough to move far.
        let (ev, _) = speak(&mut a, "the show", t);
        assert_eq!(ev.last().unwrap().token, before);
    }

    #[test]
    fn seek_moves_the_place() {
        let mut a = aligner();
        let (_, t) = speak(&mut a, SCRIPT[0], 0);
        let line6 = a.tokens().iter().position(|r| r[0] == 12).unwrap() as u32;
        a.seek(line6, t);
        let (ev, _) = speak(&mut a, "So the plan is a lightweight frame", t);
        assert_eq!(token_text(&a, ev.last().unwrap().token), "frame");
        assert!(!ev.last().unwrap().jumped);
    }
}
