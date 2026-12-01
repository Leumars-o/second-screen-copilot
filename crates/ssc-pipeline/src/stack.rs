//! CR-25: the multi-capture stack. The user captures the screen several times (adjusting it in
//! between: scrolling, switching windows), then sends every capture in one question, with an
//! optional typed question, from the phone.
//!
//! The stack lives only in the running pipeline (see `Pipeline::stack_add`): it is never stored,
//! and it is emptied by `stack.send`, `stack.clear` and when the agent quits. This module holds
//! the pure parts: the prompt text for a set of captures, and the `screen.stack` frames.

use crate::limits::clip;
use ssc_core::protocol::{ScreenStack, StackItem};
use ssc_core::types::ScreenGrab;
use std::sync::Arc;
use uuid::Uuid;

/// Most captures one stack holds (lead's choice, 2026-12-01). Each image is ~1.6k input tokens;
/// above Groq's per-request image cap the router answers with Gemini.
pub const MAX_STACK: usize = 6;

/// Characters of window text across all captures of one answer. The context budget
/// (`screen_grab`, 1500 tokens in cloud mode) still applies on top; this only shares the room
/// fairly, so the last capture's text isn't the part that gets cut.
pub const STACK_TEXT_CHARS: usize = 6000;

/// Bytes of serialised items per `screen.stack` frame (same budget as `instruction.list`).
pub const PART_BUDGET: usize = crate::instructions::PART_BUDGET;

/// Max length of `thumb` in the schema.
const THUMB_MAX_CHARS: usize = 41_000;

/// One capture in the stack.
#[derive(Debug, Clone)]
pub struct Shot {
    pub id: Uuid,
    pub grab: Arc<ScreenGrab>,
}

/// The `{{question}}` slot for a screen answer: the window (or, for several captures, each
/// capture in order), then the user's own question if any.
pub fn question(grabs: &[Arc<ScreenGrab>], asked: Option<&str>) -> String {
    let mut q = match grabs {
        [] => String::new(),
        [g] => g.label(),
        many => {
            let mut s = format!("{} screen captures, in the order the user took them:", many.len());
            for (k, g) in many.iter().enumerate() {
                let label = g.label();
                s.push_str(&format!("\n{}. {}", k + 1, if label.is_empty() { "(unknown window)" } else { &label }));
            }
            s
        }
    };
    if let Some(t) = asked.map(str::trim).filter(|t| !t.is_empty()) {
        if !q.is_empty() {
            q.push('\n');
        }
        q.push_str("The user asks: ");
        q.push_str(t);
    }
    q
}

/// The `{{screen}}` slot: the window text, or each capture's text under its own header, each
/// clipped to an equal share of [`STACK_TEXT_CHARS`].
pub fn window_text(grabs: &[Arc<ScreenGrab>]) -> String {
    match grabs {
        [] => String::new(),
        [g] => g.text.clone(),
        many => {
            let share = STACK_TEXT_CHARS / many.len();
            many.iter()
                .enumerate()
                .map(|(k, g)| {
                    let t = g.text.trim();
                    let t = if t.is_empty() { "(no text)".to_string() } else { clip(t, share) };
                    format!("[Capture {}: {}]\n{t}", k + 1, g.label())
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        }
    }
}

fn thumb_url(thumb: &[u8]) -> String {
    use base64::Engine;
    format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(thumb))
}

/// The wire item for a capture, clamped to the schema limits.
pub fn wire_item(s: &Shot) -> StackItem {
    let title = clip(s.grab.label().trim(), 200);
    StackItem {
        id: s.id,
        title: if title.is_empty() { "Screen".into() } else { title },
        thumb: s.grab.thumb.as_deref().map(thumb_url).filter(|t| t.len() <= THUMB_MAX_CHARS),
    }
}

fn size(i: &StackItem) -> usize {
    serde_json::to_vec(i).map_or(usize::MAX, |v| v.len() + 1)
}

/// Splits the stack into `screen.stack` payloads of at most `budget` bytes of items each (a
/// thumbnail is ~25–40 KB, so usually one or two captures per frame). An item too big alone
/// loses its thumbnail. Always at least one part; `notice` goes on the first.
pub fn pack(rev: u64, items: Vec<StackItem>, notice: Option<String>, budget: usize) -> Vec<ScreenStack> {
    let mut parts: Vec<Vec<StackItem>> = vec![vec![]];
    let mut used = 0usize;
    for mut it in items {
        if size(&it) > budget {
            it.thumb = None;
        }
        let s = size(&it);
        if used + s > budget && !parts.last().unwrap().is_empty() {
            parts.push(vec![]);
            used = 0;
        }
        used += s;
        parts.last_mut().unwrap().push(it);
    }
    let n = parts.len() as u32;
    let notice = notice.map(|s| clip(s.trim(), 300)).filter(|s| !s.is_empty());
    parts
        .into_iter()
        .enumerate()
        .map(|(k, items)| ScreenStack {
            rev,
            part: k as u32,
            parts: n,
            max: MAX_STACK as u32,
            items,
            notice: if k == 0 { notice.clone() } else { None },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssc_core::protocol::{Envelope, Message};
    use ssc_core::types::{ScreenSnapshot, ScreenTextSource};

    fn grab(app: &str, title: &str, text: &str) -> Arc<ScreenGrab> {
        let mut g = ScreenGrab::from_snapshot(
            ScreenSnapshot {
                app: app.into(),
                window_title: title.into(),
                nodes: vec![],
                source: ScreenTextSource::Accessibility,
                captured_at_ms: 0,
            },
            None,
        );
        g.text = text.into();
        Arc::new(g)
    }

    #[test]
    fn one_capture_reads_like_the_screen_hotkey() {
        let g = [grab("Code", "a.py", "print(1)")];
        assert_eq!(question(&g, None), "Code — a.py");
        assert_eq!(question(&g, Some("  why?  ")), "Code — a.py\nThe user asks: why?");
        assert_eq!(question(&g, Some("   ")), "Code — a.py", "a blank question is no question");
        assert_eq!(window_text(&g), "print(1)");
    }

    #[test]
    fn several_captures_are_numbered_in_order() {
        let g = [grab("Chrome", "Docs", "top of page"), grab("", "", ""), grab("Chrome", "Docs", "bottom")];
        assert_eq!(
            question(&g, Some("What does it return?")),
            "3 screen captures, in the order the user took them:\n1. Chrome — Docs\n2. (unknown window)\n3. Chrome — Docs\nThe user asks: What does it return?"
        );
        assert_eq!(
            window_text(&g),
            "[Capture 1: Chrome — Docs]\ntop of page\n\n[Capture 2: ]\n(no text)\n\n[Capture 3: Chrome — Docs]\nbottom"
        );
    }

    #[test]
    fn window_text_shares_the_room_fairly() {
        let long = "y".repeat(STACK_TEXT_CHARS);
        let g = [grab("A", "1", &long), grab("B", "2", "zq tail capture")];
        let t = window_text(&g);
        assert!(t.contains("zq tail capture"), "the last capture's text survives a long first one");
        assert!(t.chars().count() < STACK_TEXT_CHARS + 100);
    }

    fn shot(thumb: Option<Vec<u8>>) -> Shot {
        let mut g = (*grab("Chrome", "Page", "t")).clone();
        g.thumb = thumb;
        Shot { id: Uuid::new_v4(), grab: Arc::new(g) }
    }

    fn assert_valid(parts: &[ScreenStack]) {
        for p in parts {
            let env = Envelope::new(1, 1, None, Message::ScreenStack(p.clone()));
            let bytes = env.to_bytes();
            assert!(bytes.len() < 62 * 1024, "{} bytes", bytes.len());
            Envelope::from_slice(&bytes).expect("schema-valid");
        }
    }

    #[test]
    fn a_full_stack_of_real_size_thumbnails_fits_the_frames() {
        // 30 KB is the thumbnail cap (grab::THUMB_MAX_BYTES).
        let items: Vec<_> = (0..MAX_STACK).map(|_| wire_item(&shot(Some(vec![7u8; 30_000])))).collect();
        assert!(items.iter().all(|i| i.thumb.is_some()));
        let parts = pack(3, items, Some("note".into()), PART_BUDGET);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.parts as usize == parts.len() && p.rev == 3 && p.max == MAX_STACK as u32));
        assert_eq!(parts.iter().map(|p| p.items.len()).sum::<usize>(), MAX_STACK, "nothing is lost");
        assert!(parts.iter().flat_map(|p| &p.items).all(|i| i.thumb.is_some()), "every thumbnail kept");
        assert_eq!(parts[0].notice.as_deref(), Some("note"));
        assert!(parts[1..].iter().all(|p| p.notice.is_none()));
        assert_valid(&parts);
    }

    #[test]
    fn empty_stack_is_one_part_and_oversized_thumbs_are_dropped() {
        let parts = pack(1, vec![], Some("The stack is empty.".into()), PART_BUDGET);
        assert_eq!((parts.len(), parts[0].parts, parts[0].items.len()), (1, 1, 0));
        assert_valid(&parts);
        let big = wire_item(&shot(Some(vec![0; 40_000])));
        assert!(big.thumb.is_none(), "over the schema's thumb limit");
        let none = wire_item(&shot(None));
        assert_eq!(none.title, "Chrome — Page");
        assert_valid(&pack(2, vec![big, none], None, PART_BUDGET));
    }
}
