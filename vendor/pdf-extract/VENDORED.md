# pdf-extract 0.9.0 (vendored, patched)

Source: crates.io `pdf-extract` 0.9.0, https://github.com/jrmuizel/pdf-extract, by Jeff Muizelaar.
License: MIT (as declared in its Cargo.toml; the upstream repository ships no license file).

Used through `[patch.crates-io]` in the workspace `Cargo.toml`. Patch (CR-29, search `ssc patch`
in `src/lib.rs`), so the teleprompter import can keep a PDF's styling:

- `OutputDev::output_character_styled` (default forwards to `output_character`) receives a
  `CharStyle`: the font's BaseFont name and the fill colour as sRGB.
- The text state keeps the BaseFont name set by `Tf`.
- The `g`, `rg` and `k` fill operators now set the fill colour (upstream ignored them, so most
  PDFs reported no colour).

- `#![allow(warnings)]` at the top of `src/lib.rs` (upstream warnings would show in every build).

Everything else is unchanged. To update: copy the new release over this folder and re-apply the
three changes.
