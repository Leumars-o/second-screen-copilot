//! CR-28: teleprompter scripts (`contracts/db/0004_scripts.sql`).
//!
//! A script is the text the prompter shows: typed or pasted, extracted from a document, or the
//! transcript of an audio/video file (transcribed by the agent; only the text reaches here).

use crate::db::DbResult;
use crate::ingest::{self, DocKind};
use crate::store::{SqliteMemory, parse_uuid};
use rusqlite::{OptionalExtension, params};
use ssc_core::{Result, SscError};
use uuid::Uuid;

/// Max characters of a script (about 30 000 words: hours of reading).
pub const MAX_SCRIPT_CHARS: usize = 200_000;
/// Max characters of a title.
pub const MAX_SCRIPT_TITLE: usize = 200;
/// Max saved scripts.
pub const MAX_SCRIPTS: usize = 500;
const AUTO_TITLE_CHARS: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptSource {
    Typed,
    File,
    Media,
}

impl ScriptSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::File => "file",
            Self::Media => "media",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "typed" => Self::Typed,
            "file" => Self::File,
            "media" => Self::Media,
            _ => return None,
        })
    }
}

/// A script in the library list (no body).
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptSummary {
    pub id: Uuid,
    pub title: String,
    pub source: ScriptSource,
    pub source_name: Option<String>,
    pub words: usize,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub summary: ScriptSummary,
    pub body: String,
    pub created_at: u64,
}

fn clip_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// Line endings unified, trailing spaces and runs of 3+ blank lines removed, clipped.
pub fn normalize_body(body: &str) -> String {
    let mut out = String::new();
    let mut blanks = 0;
    for line in body.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blanks += 1;
            if blanks > 1 {
                continue;
            }
        } else {
            blanks = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    clip_chars(out.trim(), MAX_SCRIPT_CHARS)
}

pub fn word_count(body: &str) -> usize {
    body.split_whitespace().count()
}

/// Trimmed, clipped title; when empty, the body's first non-empty line.
pub fn title_for(title: &str, body: &str) -> String {
    let t = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if !t.is_empty() {
        return clip_chars(&t, MAX_SCRIPT_TITLE);
    }
    let first = body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Script");
    let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let short = clip_chars(&first, AUTO_TITLE_CHARS);
    if short.chars().count() < first.chars().count() { format!("{}…", short.trim_end()) } else { short }
}

/// A file name without its folders.
fn base_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

/// A file name without its folders and extension, as a title.
pub fn title_from_file(name: &str) -> String {
    let base = base_name(name);
    let stem = base.rsplit_once('.').map(|(s, _)| s).filter(|s| !s.is_empty()).unwrap_or(base);
    clip_chars(stem.trim(), MAX_SCRIPT_TITLE)
}

struct Raw {
    id: String,
    source: String,
    source_name: Option<String>,
    title: String,
    words: i64,
    updated: i64,
}

fn to_summary(r: Raw) -> Result<ScriptSummary> {
    Ok(ScriptSummary {
        id: parse_uuid(&r.id)?,
        title: r.title,
        source: ScriptSource::parse(&r.source)
            .ok_or_else(|| SscError::Invalid(format!("bad script source {}", r.source)))?,
        source_name: r.source_name,
        words: r.words.max(0) as usize,
        updated_at: r.updated.max(0) as u64,
    })
}

impl SqliteMemory {
    /// The library, most recently changed first.
    pub fn scripts(&self) -> Result<Vec<ScriptSummary>> {
        let conn = self.conn();
        let mut st = conn
            .prepare(
                "SELECT id, source, source_name, title, words, updated_at FROM scripts ORDER BY updated_at DESC, title",
            )
            .db()?;
        let rows = st
            .query_map([], |r| {
                Ok(Raw {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    source_name: r.get(2)?,
                    title: r.get(3)?,
                    words: r.get(4)?,
                    updated: r.get(5)?,
                })
            })
            .db()?
            .collect::<std::result::Result<Vec<_>, _>>()
            .db()?;
        rows.into_iter().map(to_summary).collect()
    }

    pub fn script(&self, id: Uuid) -> Result<Option<Script>> {
        let row = self
            .conn()
            .query_row(
                "SELECT id, source, source_name, title, words, updated_at, body, created_at FROM scripts WHERE id = ?1",
                params![id.to_string()],
                |r| {
                    Ok((
                        Raw {
                            id: r.get(0)?,
                            source: r.get(1)?,
                            source_name: r.get(2)?,
                            title: r.get(3)?,
                            words: r.get(4)?,
                            updated: r.get(5)?,
                        },
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                },
            )
            .optional()
            .db()?;
        row.map(|(raw, body, created)| {
            Ok(Script { summary: to_summary(raw)?, body, created_at: created.max(0) as u64 })
        })
        .transpose()
    }

    /// Saves a new script. Errors when it is empty or [`MAX_SCRIPTS`] are saved already.
    pub fn add_script(
        &self,
        source: ScriptSource,
        source_name: Option<&str>,
        title: &str,
        body: &str,
    ) -> Result<Script> {
        let body = normalize_body(body);
        if body.is_empty() {
            return Err(SscError::Invalid("the script is empty".into()));
        }
        let title = title_for(title, &body);
        let id = Uuid::new_v4();
        let now = self.now();
        {
            let conn = self.conn();
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM scripts", [], |r| r.get(0)).db()?;
            if count as usize >= MAX_SCRIPTS {
                return Err(SscError::Invalid(format!("{MAX_SCRIPTS} scripts are saved already; delete some first")));
            }
            conn.execute(
                "INSERT INTO scripts (id, source, source_name, title, body, words, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![
                    id.to_string(),
                    source.as_str(),
                    source_name.map(|n| clip_chars(base_name(n), MAX_SCRIPT_TITLE)),
                    title,
                    body,
                    word_count(&body) as i64,
                    now
                ],
            )
            .db()?;
        }
        self.script(id)?.ok_or(SscError::NotFound)
    }

    /// A document's text as a script (pdf, docx, md, txt), titled after the file.
    pub fn add_script_file(&self, name: &str, bytes: &[u8]) -> Result<Script> {
        let kind = DocKind::from_name(name)
            .ok_or_else(|| SscError::Invalid(format!("unsupported file type: {name} (pdf, docx, md, txt)")))?;
        let text = ingest::extract_text(kind, bytes)?;
        if text.trim().is_empty() {
            return Err(SscError::Invalid(format!("no text found in {}", base_name(name))));
        }
        self.add_script(ScriptSource::File, Some(name), &title_from_file(name), &text)
    }

    /// Edits title and text; the source stays.
    pub fn update_script(&self, id: Uuid, title: &str, body: &str) -> Result<Script> {
        let body = normalize_body(body);
        if body.is_empty() {
            return Err(SscError::Invalid("the script is empty".into()));
        }
        let title = title_for(title, &body);
        let now = self.now();
        let n = self
            .conn()
            .execute(
                "UPDATE scripts SET title = ?2, body = ?3, words = ?4, updated_at = ?5 WHERE id = ?1",
                params![id.to_string(), title, body, word_count(&body) as i64, now],
            )
            .db()?;
        if n == 0 {
            return Err(SscError::NotFound);
        }
        self.script(id)?.ok_or(SscError::NotFound)
    }

    pub fn delete_script(&self, id: Uuid) -> Result<()> {
        let n = self.conn().execute("DELETE FROM scripts WHERE id = ?1", params![id.to_string()]).db()?;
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

    #[test]
    fn add_list_get_update_delete() {
        let m = mem();
        let s = m
            .add_script(ScriptSource::Typed, None, "", "\n\nWelcome everyone.\r\nToday we cover Q3.\n\n\n\nThanks.")
            .unwrap();
        assert_eq!(s.summary.title, "Welcome everyone.");
        assert_eq!(s.body, "Welcome everyone.\nToday we cover Q3.\n\nThanks.");
        assert_eq!(s.summary.words, 7);
        let list = m.scripts().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, s.summary.id);

        let u = m.update_script(s.summary.id, "Q3 review", "Short now.").unwrap();
        assert_eq!((u.summary.title.as_str(), u.body.as_str(), u.summary.words), ("Q3 review", "Short now.", 2));
        assert_eq!(u.summary.source, ScriptSource::Typed);

        m.delete_script(s.summary.id).unwrap();
        assert!(m.script(s.summary.id).unwrap().is_none());
        assert!(matches!(m.delete_script(s.summary.id), Err(SscError::NotFound)));
    }

    #[test]
    fn empty_scripts_are_refused() {
        let m = mem();
        assert!(m.add_script(ScriptSource::Typed, None, "t", "  \n ").is_err());
        let s = m.add_script(ScriptSource::Typed, None, "t", "x").unwrap();
        assert!(m.update_script(s.summary.id, "t", "").is_err());
    }

    #[test]
    fn files_become_scripts_titled_after_the_file() {
        let m = mem();
        let s = m.add_script_file("/Users/x/Talks/keynote draft.md", b"# Keynote\n\nHello there.").unwrap();
        assert_eq!(s.summary.title, "keynote draft");
        assert_eq!(s.summary.source, ScriptSource::File);
        assert_eq!(s.summary.source_name.as_deref(), Some("keynote draft.md"));
        assert!(s.body.contains("Hello there."));
        assert!(m.add_script_file("clip.mov", b"...").is_err(), "media goes through transcription, not here");
    }

    #[test]
    fn long_scripts_are_clipped() {
        let body = "word ".repeat(MAX_SCRIPT_CHARS);
        let n = normalize_body(&body).chars().count();
        assert!(n <= MAX_SCRIPT_CHARS && n > MAX_SCRIPT_CHARS - 10, "{n}");
    }
}
