//! CR-24: standing instructions (`contracts/db/0003_instructions.sql`).
//!
//! The store keeps what the user saved: typed text, text from a file, or a window screenshot
//! (image + window text). Whether an instruction is *active* is not stored: the running pipeline
//! holds that, so every session starts with all instructions off.

use crate::db::DbResult;
use crate::ingest::{self, DocKind};
use crate::store::{SqliteMemory, parse_uuid};
use rusqlite::{OptionalExtension, params};
use ssc_core::protocol::InstructionKind;
use ssc_core::types::PromptImage;
use ssc_core::{Result, SscError};
use uuid::Uuid;

/// Max characters of an instruction's text (a longer file is cut here).
pub const MAX_INSTRUCTION_BODY: usize = 8000;
/// Max characters of a title.
pub const MAX_INSTRUCTION_TITLE: usize = 200;
/// Max saved instructions (the phone's list is one message of at most this many items).
pub const MAX_INSTRUCTIONS: usize = 200;
/// Characters of the first line used as the title when none is given.
const AUTO_TITLE_CHARS: usize = 60;

/// A saved instruction. `image` is loaded only by [`SqliteMemory::instruction`]; lists leave it
/// out (`has_image` says whether there is one).
#[derive(Debug, Clone, PartialEq)]
pub struct Instruction {
    pub id: Uuid,
    pub kind: InstructionKind,
    pub title: String,
    pub body: String,
    pub has_image: bool,
    pub image: Option<PromptImage>,
    /// Phone thumbnail (JPEG), screenshots only.
    pub thumb: Option<Vec<u8>>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// What to save.
#[derive(Debug, Clone, PartialEq)]
pub struct NewInstruction {
    pub kind: InstructionKind,
    /// Empty = derived from the body's first line.
    pub title: String,
    pub body: String,
    /// Screenshots only.
    pub image: Option<PromptImage>,
    pub thumb: Option<Vec<u8>>,
}

/// First `max` characters of `s` (on a char boundary).
fn clip_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// Trimmed, clipped title; when empty, the body's first non-empty line (or a kind label).
pub fn title_for(title: &str, body: &str, kind: InstructionKind) -> String {
    let t = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if !t.is_empty() {
        return clip_chars(&t, MAX_INSTRUCTION_TITLE);
    }
    let first = body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if first.is_empty() {
        return match kind {
            InstructionKind::Screen => "Screenshot".into(),
            _ => "Instruction".into(),
        };
    }
    let short = clip_chars(&first, AUTO_TITLE_CHARS);
    if short.chars().count() < first.chars().count() { format!("{}…", short.trim_end()) } else { short }
}

fn normalize_body(body: &str) -> String {
    clip_chars(body.replace("\r\n", "\n").trim(), MAX_INSTRUCTION_BODY)
}

const COLUMNS: &str = "id, kind, title, body, image IS NOT NULL, thumb, created_at, updated_at";

/// A row as read, before the id and kind are checked.
struct RawRow {
    id: String,
    kind: String,
    title: String,
    body: String,
    has_image: bool,
    thumb: Option<Vec<u8>>,
    created: i64,
    updated: i64,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok(RawRow {
        id: r.get(0)?,
        kind: r.get(1)?,
        title: r.get(2)?,
        body: r.get(3)?,
        has_image: r.get(4)?,
        thumb: r.get(5)?,
        created: r.get(6)?,
        updated: r.get(7)?,
    })
}

fn to_instruction(r: RawRow) -> Result<Instruction> {
    let kind =
        InstructionKind::parse(&r.kind).ok_or_else(|| SscError::Invalid(format!("bad instruction kind {}", r.kind)))?;
    Ok(Instruction {
        id: parse_uuid(&r.id)?,
        kind,
        title: r.title,
        body: r.body,
        has_image: r.has_image,
        image: None,
        thumb: r.thumb,
        created_at: r.created.max(0) as u64,
        updated_at: r.updated.max(0) as u64,
    })
}

impl SqliteMemory {
    /// Saves an instruction. Errors when [`MAX_INSTRUCTIONS`] are already saved, when a non-screen
    /// instruction has no text, or when an image is given for a non-screen kind.
    pub fn add_instruction(&self, n: NewInstruction) -> Result<Instruction> {
        let body = normalize_body(&n.body);
        if n.kind != InstructionKind::Screen && (n.image.is_some() || n.thumb.is_some()) {
            return Err(SscError::Invalid("only a screenshot instruction can carry an image".into()));
        }
        if n.kind != InstructionKind::Screen && body.is_empty() {
            return Err(SscError::Invalid("the instruction is empty".into()));
        }
        if n.kind == InstructionKind::Screen && n.image.is_none() && body.is_empty() {
            return Err(SscError::Invalid("the screenshot has neither an image nor text".into()));
        }
        let title = title_for(&n.title, &body, n.kind);
        let id = Uuid::new_v4();
        let now = self.now();
        {
            let conn = self.conn();
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM instructions", [], |r| r.get(0)).db()?;
            if count as usize >= MAX_INSTRUCTIONS {
                return Err(SscError::Invalid(format!(
                    "{MAX_INSTRUCTIONS} instructions are saved already; delete some first"
                )));
            }
            conn.execute(
                "INSERT INTO instructions (id, kind, title, body, mime, image, thumb, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![
                    id.to_string(),
                    n.kind.as_str(),
                    title,
                    body,
                    n.image.as_ref().map(|i| i.mime.clone()),
                    n.image.as_ref().map(|i| i.data.clone()),
                    n.thumb,
                    now
                ],
            )
            .db()?;
        }
        self.instruction(id)?.ok_or(SscError::NotFound)
    }

    /// Saves a file's text as an instruction (pdf, docx, md, txt). The title is the file name;
    /// text past [`MAX_INSTRUCTION_BODY`] characters is cut.
    pub fn add_instruction_file(&self, name: &str, bytes: &[u8]) -> Result<Instruction> {
        let kind = DocKind::from_name(name)
            .ok_or_else(|| SscError::Invalid(format!("unsupported file type: {name} (pdf, docx, md, txt)")))?;
        let text = ingest::extract_text(kind, bytes)?;
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        self.add_instruction(NewInstruction {
            kind: InstructionKind::File,
            title: base.to_string(),
            body: text,
            image: None,
            thumb: None,
        })
    }

    /// Edits title and text. The image of a screenshot stays.
    pub fn update_instruction(&self, id: Uuid, title: &str, body: &str) -> Result<Instruction> {
        let cur = self.instruction(id)?.ok_or(SscError::NotFound)?;
        let body = normalize_body(body);
        if cur.kind != InstructionKind::Screen && body.is_empty() {
            return Err(SscError::Invalid("the instruction is empty".into()));
        }
        let title = title_for(title, &body, cur.kind);
        let now = self.now();
        self.conn()
            .execute(
                "UPDATE instructions SET title = ?2, body = ?3, updated_at = ?4 WHERE id = ?1",
                params![id.to_string(), title, body, now],
            )
            .db()?;
        self.instruction(id)?.ok_or(SscError::NotFound)
    }

    /// One instruction, with its image.
    pub fn instruction(&self, id: Uuid) -> Result<Option<Instruction>> {
        let conn = self.conn();
        let found = conn
            .query_row(
                &format!("SELECT {COLUMNS}, mime, image FROM instructions WHERE id = ?1"),
                params![id.to_string()],
                |r| {
                    let mime: Option<String> = r.get(8)?;
                    let data: Option<Vec<u8>> = r.get(9)?;
                    Ok((row(r)?, mime, data))
                },
            )
            .optional()
            .db()?;
        let Some((r, mime, data)) = found else { return Ok(None) };
        let mut i = to_instruction(r)?;
        i.image = match (mime, data) {
            (Some(mime), Some(data)) => Some(PromptImage { mime, data }),
            (None, Some(data)) => Some(PromptImage { mime: "image/jpeg".into(), data }),
            _ => None,
        };
        Ok(Some(i))
    }

    /// Every saved instruction, newest first, without images.
    pub fn instructions(&self) -> Result<Vec<Instruction>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare(&format!("SELECT {COLUMNS} FROM instructions ORDER BY created_at DESC, rowid DESC")).db()?;
        let rows = stmt.query_map([], row).db()?.collect::<std::result::Result<Vec<_>, _>>().db()?;
        rows.into_iter().map(to_instruction).collect()
    }

    /// Deletes an instruction and its image. `NotFound` when there is none.
    pub fn delete_instruction(&self, id: Uuid) -> Result<()> {
        let n = self.conn().execute("DELETE FROM instructions WHERE id = ?1", params![id.to_string()]).db()?;
        if n == 0 { Err(SscError::NotFound) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssc_core::mock::MockEmbedder;
    use std::sync::Arc;

    fn mem() -> SqliteMemory {
        SqliteMemory::open_in_memory(Arc::new(MockEmbedder::default())).unwrap()
    }

    fn text(body: &str) -> NewInstruction {
        NewInstruction {
            kind: InstructionKind::Text,
            title: String::new(),
            body: body.into(),
            image: None,
            thumb: None,
        }
    }

    #[test]
    fn add_list_update_delete() {
        let m = mem();
        let a = m.add_instruction(text("Answer in Spanish.\nInformal tone.")).unwrap();
        assert_eq!(a.title, "Answer in Spanish.");
        assert_eq!(a.body, "Answer in Spanish.\nInformal tone.");
        assert!(!a.has_image && a.image.is_none());
        let shot = m
            .add_instruction(NewInstruction {
                kind: InstructionKind::Screen,
                title: "Notion — Rules".into(),
                body: "STAR format".into(),
                image: Some(PromptImage { mime: "image/jpeg".into(), data: vec![0xff, 0xd8, 1, 2] }),
                thumb: Some(vec![0xff, 0xd8]),
            })
            .unwrap();
        assert!(shot.has_image);
        assert_eq!(shot.image.as_ref().unwrap().data, vec![0xff, 0xd8, 1, 2]);

        let list = m.instructions().unwrap();
        assert_eq!(list.iter().map(|i| i.id).collect::<Vec<_>>(), [shot.id, a.id], "newest first");
        assert!(list[0].has_image && list[0].image.is_none(), "lists leave the image out");
        assert_eq!(list[0].thumb.as_deref(), Some(&[0xff, 0xd8][..]));

        let e = m.update_instruction(a.id, "  Spanish  ", "Spanish, formal.").unwrap();
        assert_eq!((e.title.as_str(), e.body.as_str()), ("Spanish", "Spanish, formal."));
        let s2 = m.update_instruction(shot.id, "", "").unwrap();
        assert_eq!(s2.title, "Screenshot");
        assert!(s2.image.is_some(), "editing the text keeps the image");

        m.delete_instruction(a.id).unwrap();
        assert!(matches!(m.delete_instruction(a.id), Err(SscError::NotFound)));
        assert!(m.instruction(a.id).unwrap().is_none());
        assert_eq!(m.instructions().unwrap().len(), 1);
    }

    #[test]
    fn rejects_empty_and_misplaced_images() {
        let m = mem();
        assert!(m.add_instruction(text("   ")).is_err());
        let mut t = text("x");
        t.image = Some(PromptImage { mime: "image/jpeg".into(), data: vec![1] });
        assert!(m.add_instruction(t).is_err());
        let empty_shot = NewInstruction {
            kind: InstructionKind::Screen,
            title: String::new(),
            body: String::new(),
            image: None,
            thumb: None,
        };
        assert!(m.add_instruction(empty_shot).is_err());
        let a = m.add_instruction(text("x")).unwrap();
        assert!(m.update_instruction(a.id, "t", " ").is_err());
        assert!(matches!(m.update_instruction(Uuid::new_v4(), "t", "b"), Err(SscError::NotFound)));
    }

    #[test]
    fn long_text_and_titles_are_cut() {
        let m = mem();
        let long = "é".repeat(MAX_INSTRUCTION_BODY + 50);
        let a = m.add_instruction(text(&long)).unwrap();
        assert_eq!(a.body.chars().count(), MAX_INSTRUCTION_BODY);
        assert!(a.title.ends_with('…') && a.title.chars().count() == AUTO_TITLE_CHARS + 1);
        assert_eq!(title_for("", "", InstructionKind::Text), "Instruction");
        assert_eq!(title_for("a\n  b", "", InstructionKind::Text), "a b");
    }

    #[test]
    fn files_become_instructions() {
        let m = mem();
        let i = m.add_instruction_file("/tmp/rules.md", b"# Rules\n\nAlways answer in two sentences.").unwrap();
        assert_eq!((i.kind, i.title.as_str()), (InstructionKind::File, "rules.md"));
        assert!(i.body.contains("two sentences"));
        assert!(m.add_instruction_file("x.exe", b"MZ").is_err());
        assert!(m.add_instruction_file("blank.txt", b"  \n").is_err());
    }

    #[test]
    fn caps_the_number_saved() {
        let m = mem();
        for n in 0..MAX_INSTRUCTIONS {
            m.add_instruction(text(&format!("rule {n}"))).unwrap();
        }
        assert!(m.add_instruction(text("one more")).is_err());
    }
}
