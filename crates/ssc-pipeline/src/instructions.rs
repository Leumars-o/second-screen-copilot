//! CR-24: standing instructions in the pipeline — which ones reach a prompt (and with which
//! images), and how the saved list is split into `instruction.list` frames.
//!
//! The *active* set lives only in the running pipeline (see `Pipeline::set_instruction_active`):
//! it ends with the capture session or when the agent quits, so every session starts with all
//! instructions off. The saved instructions stay in `ssc-memory` until the user deletes them.

use crate::limits::clip;
use ssc_context::{InstructionSource, InstructionText};
use ssc_core::protocol::{InstructionItem, InstructionKind, InstructionList};
use ssc_core::types::PromptImage;
use ssc_memory::Instruction;
use std::collections::HashSet;

/// At most this many instruction screenshots ride along with an answer (each costs ~1.6k input
/// tokens against Groq's 8k tokens/min). Further active screenshots are sent as their window text.
pub const MAX_INSTRUCTION_IMAGES: usize = 2;

/// Bytes of serialised items per `instruction.list` frame. The transport's frame cap is 64 KB
/// including the envelope and encryption overhead (well under 2 KB).
pub const PART_BUDGET: usize = 56_000;

/// The prompt view of the active instructions plus the images to attach (in order, before any
/// screen image). `images` = false in local-only mode: screenshots go as their window text.
pub fn prompt_view(active: &[std::sync::Arc<Instruction>], images: bool) -> (Vec<InstructionText>, Vec<PromptImage>) {
    let mut texts = Vec::with_capacity(active.len());
    let mut imgs = Vec::new();
    for i in active {
        let source = match i.kind {
            InstructionKind::Text => InstructionSource::Typed,
            InstructionKind::File => InstructionSource::File,
            InstructionKind::Screen => InstructionSource::Screenshot,
        };
        let image = match (&i.image, images) {
            (Some(img), true) if imgs.len() < MAX_INSTRUCTION_IMAGES => {
                imgs.push(img.clone());
                Some(imgs.len())
            }
            _ => None,
        };
        texts.push(InstructionText { title: i.title.clone(), source, text: i.body.clone(), image });
    }
    (texts, imgs)
}

fn thumb_url(thumb: &[u8]) -> String {
    use base64::Engine;
    format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(thumb))
}

/// Max length of `thumb` in the schema.
const THUMB_MAX_CHARS: usize = 41_000;

/// The wire item for a saved instruction, clamped to the schema limits.
pub fn wire_item(i: &Instruction, active: &HashSet<uuid::Uuid>) -> InstructionItem {
    let title = clip(i.title.trim(), 200);
    InstructionItem {
        id: i.id,
        kind: i.kind,
        title: if title.is_empty() { "Instruction".into() } else { title },
        body: clip(&i.body, 8000),
        active: active.contains(&i.id),
        has_image: i.has_image,
        thumb: i.thumb.as_deref().map(thumb_url).filter(|t| t.len() <= THUMB_MAX_CHARS),
        created_at: i.created_at,
        updated_at: i.updated_at,
    }
}

fn size(i: &InstructionItem) -> usize {
    serde_json::to_vec(i).map_or(usize::MAX, |v| v.len() + 1)
}

/// Splits the list into `instruction.list` payloads of at most `budget` bytes of items each.
/// An item too big on its own loses its thumbnail, then text from its end, until it fits.
/// Always at least one part (an empty list is one empty part). `notice` goes on the first part.
pub fn pack(rev: u64, items: Vec<InstructionItem>, notice: Option<String>, budget: usize) -> Vec<InstructionList> {
    let mut parts: Vec<Vec<InstructionItem>> = vec![vec![]];
    let mut used = 0usize;
    for mut it in items {
        if size(&it) > budget {
            it.thumb = None;
        }
        while size(&it) > budget && !it.body.is_empty() {
            let keep = it.body.chars().count() / 2;
            it.body = clip(&it.body, keep);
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
        .map(|(k, items)| InstructionList {
            rev,
            part: k as u32,
            parts: n,
            items,
            notice: if k == 0 { notice.clone() } else { None },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssc_core::protocol::{Envelope, Message};
    use std::sync::Arc;
    use uuid::Uuid;

    fn ins(kind: InstructionKind, body: &str, image: bool) -> Instruction {
        Instruction {
            id: Uuid::new_v4(),
            kind,
            title: "t".into(),
            body: body.into(),
            has_image: image,
            image: image.then(|| PromptImage { mime: "image/jpeg".into(), data: vec![0xff, 0xd8] }),
            thumb: image.then(|| vec![0xff, 0xd8]),
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn images_are_capped_and_local_mode_sends_text() {
        let active: Vec<Arc<Instruction>> = vec![
            Arc::new(ins(InstructionKind::Screen, "shot 1", true)),
            Arc::new(ins(InstructionKind::Text, "typed", false)),
            Arc::new(ins(InstructionKind::Screen, "shot 2", true)),
            Arc::new(ins(InstructionKind::Screen, "shot 3", true)),
        ];
        let (t, imgs) = prompt_view(&active, true);
        assert_eq!(imgs.len(), MAX_INSTRUCTION_IMAGES);
        assert_eq!(t.iter().map(|x| x.image).collect::<Vec<_>>(), [Some(1), None, Some(2), None]);
        assert_eq!(t[1].source, InstructionSource::Typed);
        let (t, imgs) = prompt_view(&active, false);
        assert!(imgs.is_empty() && t.iter().all(|x| x.image.is_none()));
    }

    /// Every part must pass the schema and fit the 64 KB frame.
    fn assert_valid(parts: &[InstructionList]) {
        for p in parts {
            let env = Envelope::new(1, 1, None, Message::InstructionList(p.clone()));
            let bytes = env.to_bytes();
            assert!(bytes.len() < 62 * 1024, "{} bytes", bytes.len());
            Envelope::from_slice(&bytes).expect("schema-valid");
        }
    }

    #[test]
    fn packing_splits_big_lists_and_shrinks_oversized_items() {
        let active = HashSet::new();
        // 30 items of ~8 KB text plus a ~40 KB thumbnail each: many parts.
        let mut items = Vec::new();
        for _ in 0..30 {
            let mut i = ins(InstructionKind::Screen, &"x".repeat(8000), true);
            i.thumb = Some(vec![7u8; 29_000]);
            items.push(wire_item(&i, &active));
        }
        let parts = pack(5, items, Some("note".into()), PART_BUDGET);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.parts as usize == parts.len() && p.rev == 5));
        assert_eq!(parts.iter().map(|p| p.items.len()).sum::<usize>(), 30, "nothing is lost");
        assert_eq!(parts[0].notice.as_deref(), Some("note"));
        assert!(parts[1..].iter().all(|p| p.notice.is_none()));
        assert_valid(&parts);

        // One item whose text is 8000 escaped control characters (~48 KB of JSON) and a thumb.
        let mut i = ins(InstructionKind::Screen, &"\u{1}".repeat(8000), true);
        i.thumb = Some(vec![7u8; 29_000]);
        let parts = pack(1, vec![wire_item(&i, &active)], None, PART_BUDGET);
        assert_eq!(parts.len(), 1);
        assert!(parts[0].items[0].thumb.is_none(), "the thumbnail goes first");
        assert_valid(&parts);

        let parts = pack(2, vec![], None, PART_BUDGET);
        assert_eq!((parts.len(), parts[0].parts, parts[0].items.len()), (1, 1, 0));
        assert_valid(&parts);
    }

    #[test]
    fn wire_items_carry_active_and_thumbnail() {
        let i = ins(InstructionKind::Screen, "b", true);
        let w = wire_item(&i, &HashSet::from([i.id]));
        assert!(w.active && w.has_image);
        assert_eq!(w.thumb.as_deref(), Some("data:image/jpeg;base64,/9g="));
        let mut big = i.clone();
        big.thumb = Some(vec![0; 40_000]);
        assert!(wire_item(&big, &HashSet::new()).thumb.is_none(), "over the schema's thumb limit");
    }
}
