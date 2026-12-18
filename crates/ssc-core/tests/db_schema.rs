//! The SQLite migrations apply cleanly and never store raw audio or images (spec: Memory rules),
//! except the two CR-24 columns holding the screenshots the user saved as instructions.
//! 0002 (sqlite-vec) is skipped here: it needs the extension; ssc-memory tests apply it.

use std::path::Path;

fn read(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/db").join(name)).unwrap()
}

/// 0001 + 0003 + 0004 + 0005.
fn migration() -> String {
    ["0001_init.sql", "0003_instructions.sql", "0004_scripts.sql", "0005_script_styles.sql"].map(read).join("\n")
}

/// CR-24: the only columns allowed to hold image bytes.
const IMAGE_COLUMNS: [(&str, &str); 2] = [("instructions", "image"), ("instructions", "thumb")];

#[test]
fn migration_applies_and_has_expected_tables() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(&migration()).unwrap();
    let mut stmt = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
    let tables: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(
        tables,
        [
            "about_me",
            "accounts",
            "answer_feedback",
            "answers",
            "chunks",
            "contacts",
            "docs",
            "instructions",
            "pending_contact_suggestions",
            "profiles",
            "schema_version",
            "scripts",
            "session_items",
            "sessions",
            "transcripts",
        ]
    );
}

#[test]
fn no_audio_or_image_columns() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(&migration()).unwrap();
    let mut stmt = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").unwrap();
    let tables: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    for t in tables {
        let mut cols = db.prepare(&format!("PRAGMA table_info({t})")).unwrap();
        let rows: Vec<(String, String)> =
            cols.query_map([], |r| Ok((r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
        for (name, ty) in rows {
            if IMAGE_COLUMNS.contains(&(t.as_str(), name.as_str())) {
                continue;
            }
            assert_ne!(ty.to_uppercase(), "BLOB", "{t}.{name} is a BLOB");
            for bad in ["audio", "image", "screenshot", "wav", "png", "pcm"] {
                assert!(!name.to_lowercase().contains(bad), "{t}.{name} looks like raw media");
            }
        }
    }
}

#[test]
fn image_columns_hold_only_screen_instructions() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(&migration()).unwrap();
    let v: i64 = db.query_row("SELECT version FROM schema_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 5);
    db.execute(
        "INSERT INTO instructions (id, kind, title, mime, image, created_at, updated_at) VALUES ('a', 'screen', 't', 'image/jpeg', x'ffd8', 1, 1)",
        [],
    )
    .unwrap();
    let text_with_image = db.execute(
        "INSERT INTO instructions (id, kind, title, image, created_at, updated_at) VALUES ('b', 'text', 't', x'ffd8', 1, 1)",
        [],
    );
    assert!(text_with_image.is_err(), "only screen instructions may carry an image");
    let bad_kind = db.execute(
        "INSERT INTO instructions (id, kind, title, created_at, updated_at) VALUES ('c', 'audio', 't', 1, 1)",
        [],
    );
    assert!(bad_kind.is_err());
}

#[test]
fn foreign_keys_cascade_session_delete() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(&migration()).unwrap();
    db.execute_batch(
        "INSERT INTO sessions (id, mode, started_at) VALUES ('s1', 'cloud', 1);
         INSERT INTO session_items (id, session_id, kind, body, created_at) VALUES ('i1', 's1', 'summary', 'x', 1);
         INSERT INTO transcripts (session_id, speaker, text, t0, t1) VALUES ('s1', 'them', 'hi', 1, 2);
         DELETE FROM sessions WHERE id = 's1';",
    )
    .unwrap();
    let n: i64 = db
        .query_row("SELECT (SELECT COUNT(*) FROM session_items) + (SELECT COUNT(*) FROM transcripts)", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0, "deleting a session must delete its items (user can delete everything)");
}
