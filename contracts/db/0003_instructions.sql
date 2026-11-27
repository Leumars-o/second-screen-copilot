-- Migration 0003 (contracts-v1.12, CR-24): standing instructions.
-- An instruction is text the user typed, text extracted from a file, or a screenshot of a window.
-- It applies to every live answer while it is active. Being active is not stored here: it lives in
-- the running agent only, so it ends with the capture session (or when the agent quits) and every
-- session starts with all instructions off. Rows stay until the user deletes them.
--
-- Exception to 0001's "no column stores raw audio or images" (CR-24, lead's decision): a screen
-- instruction keeps the screenshot the user chose to save (`image`, JPEG ≤1600 px) and its phone
-- thumbnail (`thumb`, ≤480 px, ≤30 KB). Only these two columns may hold image bytes
-- (ssc-core db_schema test). Deleting the row deletes them.
CREATE TABLE instructions (
  id          TEXT PRIMARY KEY,
  kind        TEXT NOT NULL CHECK (kind IN ('text', 'file', 'screen')),
  title       TEXT NOT NULL,
  body        TEXT NOT NULL DEFAULT '',   -- the instruction text; for a screenshot, the window text
  mime        TEXT,                       -- of `image`
  image       BLOB,
  thumb       BLOB,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL,
  CHECK ((kind = 'screen') OR (image IS NULL AND thumb IS NULL))
);
UPDATE schema_version SET version = 3;
