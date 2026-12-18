-- Migration 0005 (contracts-v1.17, CR-29): teleprompter scripts keep their document's styling.
-- `rich`: JSON of ssc_memory::rich::RichDoc (styles: font, bold, italic, mono, colour, size;
-- blocks of styled runs with spacing and indent). NULL for typed or transcribed scripts, and
-- after the text is edited (an edit is plain text). `body` stays the plain text of `rich`.
-- `spoken`: JSON array of style indices the user reads aloud; NULL = the body style only.
ALTER TABLE scripts ADD COLUMN rich TEXT;
ALTER TABLE scripts ADD COLUMN spoken TEXT;
UPDATE schema_version SET version = 5;
