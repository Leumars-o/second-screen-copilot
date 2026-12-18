-- Migration 0004 (contracts-v1.16, CR-28): teleprompter scripts.
-- A script is text the user typed or pasted, text extracted from a document (txt, md, pdf, docx),
-- or the transcript of an audio or video file (transcribed on this PC; the media itself is never
-- stored). `source_name` is the imported file's name, NULL for typed scripts.
CREATE TABLE scripts (
  id           TEXT PRIMARY KEY,
  source       TEXT NOT NULL CHECK (source IN ('typed', 'file', 'media')),
  source_name  TEXT,
  title        TEXT NOT NULL,
  body         TEXT NOT NULL,
  words        INTEGER NOT NULL,           -- word count of body, for the library list
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);
UPDATE schema_version SET version = 4;
