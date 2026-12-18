//! CR-29: a document's text *with its styling* (font weight and slant, monospace, colour, size,
//! paragraph spacing and indents), so the teleprompter can show a script the way it was written:
//! many scripts tell speech from directions only by style.
//!
//! - PDF: every character comes with its position, font and colour (vendored pdf-extract with a
//!   small patch, `vendor/pdf-extract/VENDORED.md`). Lines are rebuilt from the baselines and
//!   ordered by position (content-stream order can put a list's numbers pages away from their
//!   items), joined into paragraphs by line spacing, size changes and list markers.
//! - DOCX: run properties (bold, italic, colour, size, font) and heading / list paragraphs.
//!
//! Only plain data comes out (style fields are validated numbers, flags and `#rrggbb` strings);
//! nothing from the document is ever markup.

use serde::{Deserialize, Serialize};
use ssc_core::{Result, SscError};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RichDoc {
    pub styles: Vec<Style>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Style {
    /// Font family as named in the document, without subset prefix or weight suffix.
    pub font: String,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    /// The document's colour (`#rrggbb`), if it has one.
    pub color: Option<String>,
    /// The colour to show on the overlay's dark background: same hue, light enough to read.
    /// `None` = the default text colour (black, greys and near-neutral colours).
    pub shown: Option<String>,
    /// Points, rounded to 0.5.
    pub size: f32,
    /// Size relative to the body text (the style with the most words).
    pub rel: f32,
    pub words: usize,
    /// The first words set in this style, for the Settings list.
    pub sample: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    /// Extra space above, in em of the body text.
    pub gap: f32,
    /// Left indent, in em of the body text.
    pub indent: f32,
    pub runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// Index into [`RichDoc::styles`].
    pub s: u16,
    pub t: String,
}

impl RichDoc {
    /// A plain script as a one-style document (paragraphs at blank lines), so typed and
    /// transcribed scripts take the same path as styled ones.
    pub fn from_plain(body: &str) -> Self {
        let mut b = Builder::default();
        let s =
            b.style(StyleKey { font: String::new(), bold: false, italic: false, mono: false, rgb: None, half_pt: 24 });
        let mut first = true;
        for para in body.replace("\r\n", "\n").split("\n\n") {
            // Each line its own block (typed lists and verse keep their lines).
            let mut para_start = true;
            for line in para.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let gap = if first {
                    0.0
                } else if para_start {
                    1.6
                } else {
                    0.0
                };
                b.block(gap, 0.0, vec![(s, line.to_string())]);
                first = false;
                para_start = false;
            }
        }
        b.finish().unwrap_or(RichDoc { styles: Vec::new(), blocks: Vec::new() })
    }

    /// The text without styling: blocks separated by a blank line.
    pub fn plain(&self) -> String {
        self.blocks
            .iter()
            .map(|b| b.runs.iter().map(|r| r.t.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The style with the most words (the body text).
    pub fn body_style(&self) -> Option<u16> {
        self.styles.iter().enumerate().max_by_key(|(_, s)| s.words).map(|(i, _)| i as u16)
    }

    /// Checks indices and values, so stored JSON can be trusted by the page.
    pub fn validate(&self) -> Result<()> {
        let bad = |w: &str| Err(SscError::Invalid(format!("styled script: {w}")));
        if self.styles.len() > u16::MAX as usize {
            return bad("too many styles");
        }
        for s in &self.styles {
            for c in [&s.color, &s.shown].into_iter().flatten() {
                if !is_hex_color(c) {
                    return bad("bad colour");
                }
            }
            if !(s.size.is_finite() && s.rel.is_finite() && s.size > 0.0 && s.rel > 0.0) {
                return bad("bad size");
            }
        }
        for b in &self.blocks {
            if !(b.gap.is_finite() && b.indent.is_finite()) {
                return bad("bad spacing");
            }
            if b.runs.iter().any(|r| r.s as usize >= self.styles.len()) {
                return bad("run without a style");
            }
        }
        Ok(())
    }
}

pub fn is_hex_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

// ---------- styles ----------

/// What a run looks like before it gets an index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct StyleKey {
    font: String,
    bold: bool,
    italic: bool,
    mono: bool,
    rgb: Option<[u8; 3]>,
    /// Half points.
    half_pt: u32,
}

impl StyleKey {
    /// From a PDF BaseFont name such as `PHVFWU+Carlito-Bold` or `Arial,BoldItalic`.
    fn from_font_name(name: &str, rgb: Option<[u8; 3]>, size_pt: f64) -> Self {
        let name = name.split_once('+').filter(|(p, _)| p.len() == 6).map(|(_, n)| n).unwrap_or(name);
        let lower = name.to_ascii_lowercase();
        let has = |ws: &[&str]| ws.iter().any(|w| lower.contains(w));
        let bold = has(&["bold", "black", "heavy", "semibold", "demi"]);
        let italic = has(&["italic", "oblique"]) || lower.ends_with("-it");
        let mono = has(&["mono", "courier", "consol", "menlo", "code"]);
        let family = name.split(['-', ',']).next().unwrap_or(name).trim();
        let family = family.strip_suffix("MT").unwrap_or(family).to_string();
        Self { font: family, bold, italic, mono, rgb, half_pt: half_points(size_pt) }
    }
}

fn half_points(size_pt: f64) -> u32 {
    if size_pt.is_finite() { (size_pt * 2.0).round().clamp(1.0, 400.0) as u32 } else { 24 }
}

fn hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// The overlay's background (`--bg` in overlay.css, without its alpha).
const OVERLAY_BG: [u8; 3] = [0x11, 0x14, 0x18];
/// WCAG AAA (7:1): prompter text is read at a glance, from a distance, often dimmed.
const MIN_CONTRAST: f64 = 7.0;

fn luminance(rgb: [u8; 3]) -> f64 {
    let lin = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn to_hsl(rgb: [u8; 3]) -> (f64, f64, f64) {
    let [r, g, b] = rgb.map(|c| f64::from(c) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0, s, l)
}

fn from_hsl(h: f64, s: f64, l: f64) -> [u8; 3] {
    let f = |n: f64| {
        let k = (n + h * 12.0) % 12.0;
        let a = s * l.min(1.0 - l);
        let c = l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
        (c * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [f(0.0), f(8.0), f(4.0)]
}

/// The colour to show on the dark overlay: neutral colours become the default text colour;
/// others keep their hue and saturation and get just light enough to read (contrast ≥ 7).
pub fn shown_color(rgb: [u8; 3]) -> Option<[u8; 3]> {
    let (h, s, l) = to_hsl(rgb);
    if s < 0.18 || (l < 0.12 && s < 0.4) {
        return None;
    }
    if contrast(rgb, OVERLAY_BG) >= MIN_CONTRAST {
        return Some(rgb);
    }
    let mut l2 = l;
    while l2 < 0.92 {
        l2 += 0.01;
        let c = from_hsl(h, s, l2);
        if contrast(c, OVERLAY_BG) >= MIN_CONTRAST {
            return Some(c);
        }
    }
    Some(from_hsl(h, s, 0.92))
}

/// Collects runs and assigns style indices; counts words and keeps a sample per style.
#[derive(Default)]
struct Builder {
    keys: Vec<StyleKey>,
    index: HashMap<StyleKey, u16>,
    words: Vec<usize>,
    samples: Vec<String>,
    sample_words: Vec<usize>,
    blocks: Vec<Block>,
}

const SAMPLE_CHARS: usize = 70;

impl Builder {
    fn style(&mut self, k: StyleKey) -> u16 {
        if let Some(&i) = self.index.get(&k) {
            return i;
        }
        let i = self.keys.len().min(u16::MAX as usize) as u16;
        self.keys.push(k.clone());
        self.index.insert(k, i);
        self.words.push(0);
        self.samples.push(String::new());
        self.sample_words.push(0);
        i
    }

    /// Adds a block of (style, text) pieces: adjacent pieces of one style merge, whitespace is
    /// collapsed, the ends are trimmed. Empty blocks are dropped.
    fn block(&mut self, gap: f32, indent: f32, pieces: Vec<(u16, String)>) {
        let mut runs: Vec<Run> = Vec::new();
        for (s, t) in pieces {
            let t = clean(&t);
            if t.is_empty() {
                continue;
            }
            match runs.last_mut() {
                Some(r) if r.s == s => r.t.push_str(&t),
                // Whitespace-only pieces join the previous run whatever their style.
                Some(r) if t.trim().is_empty() => r.t.push_str(&t),
                _ => runs.push(Run { s, t }),
            }
        }
        // Collapse runs of spaces across run boundaries, trim the block.
        let mut prev_space = true;
        for r in &mut runs {
            let mut out = String::with_capacity(r.t.len());
            for ch in r.t.chars() {
                let sp = ch.is_whitespace();
                if !(sp && prev_space) {
                    out.push(if sp { ' ' } else { ch });
                }
                prev_space = sp;
            }
            r.t = out;
        }
        if let Some(r) = runs.last_mut() {
            r.t.truncate(r.t.trim_end().len());
        }
        runs.retain(|r| !r.t.is_empty());
        if runs.is_empty() {
            return;
        }
        for r in &runs {
            let i = r.s as usize;
            self.words[i] += r.t.split_whitespace().count();
            // The sample is the style's longest run: for speech a whole line, not a list fragment.
            let n = r.t.split_whitespace().count();
            if n > self.sample_words[i] {
                self.sample_words[i] = n;
                let t = r.t.trim();
                self.samples[i] = if t.chars().count() > SAMPLE_CHARS {
                    t.chars().take(SAMPLE_CHARS).collect::<String>() + "…"
                } else {
                    t.to_string()
                };
            }
        }
        self.blocks.push(Block { gap, indent, runs });
    }

    fn finish(self) -> Result<RichDoc> {
        if self.blocks.is_empty() {
            return Err(SscError::Invalid("document contains no extractable text".into()));
        }
        let body = self.words.iter().enumerate().max_by_key(|(_, w)| **w).map(|(i, _)| i).unwrap_or(0);
        let body_size = self.keys[body].half_pt as f32 / 2.0;
        let styles = self
            .keys
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let size = k.half_pt as f32 / 2.0;
                Style {
                    font: k.font.clone(),
                    bold: k.bold,
                    italic: k.italic,
                    mono: k.mono,
                    color: k.rgb.map(hex),
                    shown: k.rgb.and_then(shown_color).map(hex),
                    size,
                    rel: ((size / body_size) * 100.0).round() / 100.0,
                    words: self.words[i],
                    sample: self.samples[i].clone(),
                }
            })
            .collect();
        let doc = RichDoc { styles, blocks: self.blocks };
        doc.validate()?;
        Ok(doc)
    }
}

/// Ligatures and soft hyphens out, other text kept.
fn clean(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for ch in t.chars() {
        match ch {
            '\u{00ad}' | '\u{feff}' | '\u{0}' => {}
            '\u{fb00}' => out.push_str("ff"),
            '\u{fb01}' => out.push_str("fi"),
            '\u{fb02}' => out.push_str("fl"),
            '\u{fb03}' => out.push_str("ffi"),
            '\u{fb04}' => out.push_str("ffl"),
            '\u{fb05}' | '\u{fb06}' => out.push_str("st"),
            c if c.is_control() && c != '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

// ---------- PDF ----------

pub mod pdf {
    use super::*;
    use pdf_extract::{CharStyle, MediaBox, OutputDev, OutputError, Transform};

    /// One drawn character, page coordinates with y growing downwards.
    #[derive(Debug, Clone)]
    pub struct Glyph {
        pub page: u32,
        pub x: f64,
        pub y: f64,
        /// Advance width.
        pub w: f64,
        pub size: f64,
        pub text: String,
        pub font: String,
        pub rgb: Option<[u8; 3]>,
    }

    #[derive(Default)]
    struct Collect {
        page: u32,
        height: f64,
        glyphs: Vec<Glyph>,
    }

    impl OutputDev for Collect {
        fn begin_page(
            &mut self,
            page: u32,
            media_box: &MediaBox,
            _: Option<(f64, f64, f64, f64)>,
        ) -> std::result::Result<(), OutputError> {
            self.page = page;
            self.height = media_box.ury - media_box.lly;
            Ok(())
        }
        fn end_page(&mut self) -> std::result::Result<(), OutputError> {
            Ok(())
        }
        fn output_character(
            &mut self,
            _: &Transform,
            _: f64,
            _: f64,
            _: f64,
            _: &str,
        ) -> std::result::Result<(), OutputError> {
            Ok(())
        }
        fn output_character_styled(
            &mut self,
            trm: &Transform,
            width: f64,
            _spacing: f64,
            font_size: f64,
            ch: &str,
            style: &CharStyle,
        ) -> std::result::Result<(), OutputError> {
            // Size as drawn: the font size through the text matrix (as pdf-extract's own text output).
            let (vx, vy) = (font_size * (trm.m11 + trm.m21), font_size * (trm.m12 + trm.m22));
            let size = (vx * vy).abs().sqrt();
            if !size.is_finite() || size <= 0.0 {
                return Ok(());
            }
            self.glyphs.push(Glyph {
                page: self.page,
                x: trm.m31,
                y: self.height - trm.m32,
                w: width * size,
                size,
                text: ch.to_string(),
                font: style.font_name.to_string(),
                rgb: style.fill_rgb.map(|c| c.map(|v| (v * 255.0).round() as u8)),
            });
            Ok(())
        }
        fn begin_word(&mut self) -> std::result::Result<(), OutputError> {
            Ok(())
        }
        fn end_word(&mut self) -> std::result::Result<(), OutputError> {
            Ok(())
        }
        fn end_line(&mut self) -> std::result::Result<(), OutputError> {
            Ok(())
        }
    }

    /// All characters of a PDF with position and style.
    pub fn glyphs(bytes: &[u8]) -> Result<Vec<Glyph>> {
        let bytes = bytes.to_vec();
        // pdf-extract can panic on malformed files; a bad upload must not take the agent down.
        std::panic::catch_unwind(move || -> std::result::Result<Vec<Glyph>, String> {
            let doc = pdf_extract::Document::load_mem(&bytes).map_err(|e| e.to_string())?;
            let mut c = Collect::default();
            pdf_extract::output_doc(&doc, &mut c).map_err(|e| e.to_string())?;
            Ok(c.glyphs)
        })
        .map_err(|_| SscError::Invalid("unreadable PDF".into()))?
        .map_err(|e| SscError::Invalid(format!("unreadable PDF: {e}")))
    }

    /// A rebuilt line of text.
    #[derive(Debug, Clone)]
    pub(super) struct Line {
        pub page: u32,
        pub y: f64,
        pub x0: f64,
        pub size: f64,
        pub glyphs: Vec<Glyph>,
    }

    impl Line {
        pub(super) fn text(&self) -> String {
            let mut s = String::new();
            let mut prev: Option<&Glyph> = None;
            for g in &self.glyphs {
                if let Some(p) = prev {
                    let gap = g.x - (p.x + p.w);
                    if gap > 0.15 * g.size.min(p.size) && !p.text.ends_with(' ') && !g.text.starts_with(' ') {
                        s.push(' ');
                    }
                }
                s.push_str(&g.text);
                prev = Some(g);
            }
            s
        }
    }

    /// Groups glyphs into lines by baseline (per page) and orders lines top to bottom and
    /// glyphs left to right. Fake-bold double strikes (same character at the same spot) count once.
    pub(super) fn lines(glyphs: Vec<Glyph>) -> Vec<Line> {
        let mut lines: Vec<Line> = Vec::new();
        let mut page_start = 0;
        for g in glyphs {
            if g.text.is_empty() {
                continue;
            }
            if lines.last().is_some_and(|l| l.page != g.page) {
                page_start = lines.len();
            }
            let tol = 0.35 * g.size;
            match lines[page_start..].iter_mut().rev().find(|l| (l.y - g.y).abs() <= tol.min(0.35 * l.size)) {
                Some(l) => l.glyphs.push(g),
                None => lines.push(Line { page: g.page, y: g.y, x0: 0.0, size: g.size, glyphs: vec![g] }),
            }
        }
        for l in &mut lines {
            l.glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
            l.glyphs.dedup_by(|b, a| {
                a.text == b.text && (a.x - b.x).abs() < 0.1 * a.size && (a.y - b.y).abs() < 0.1 * a.size
            });
            l.x0 = l.glyphs.iter().find(|g| !g.text.trim().is_empty()).map(|g| g.x).unwrap_or(0.0);
            // The line's size: the most common glyph size (by character count).
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for g in &l.glyphs {
                *counts.entry(half_points(g.size)).or_default() += 1;
            }
            l.size =
                counts.into_iter().max_by_key(|(hp, n)| (*n, *hp)).map(|(hp, _)| f64::from(hp) / 2.0).unwrap_or(l.size);
        }
        lines.retain(|l| !l.text().trim().is_empty());
        lines.sort_by(|a, b| a.page.cmp(&b.page).then(a.y.total_cmp(&b.y)));
        lines
    }

    fn is_page_number(text: &str) -> bool {
        let t = text.trim().to_ascii_lowercase();
        let t = t.strip_prefix("page").map(str::trim).unwrap_or(&t);
        let mut parts = t.split(|c: char| c == '/' || c.is_whitespace()).filter(|p| !p.is_empty() && *p != "of");
        let first = parts.next().unwrap_or("");
        !first.is_empty()
            && first.chars().all(|c| c.is_ascii_digit())
            && parts.all(|p| p.chars().all(|c| c.is_ascii_digit()))
            && t.len() <= 16
    }

    fn starts_list_item(text: &str) -> bool {
        let t = text.trim_start();
        let mut chars = t.chars();
        match chars.next() {
            Some('•' | '●' | '▪' | '◦' | '‣' | '–' | '—' | '*' | '-') => {
                chars.next().is_some_and(char::is_whitespace)
            }
            Some(c) if c.is_ascii_digit() || c.is_ascii_alphabetic() => {
                let head: String = t.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
                let rest = &t[head.len()..];
                (head.chars().all(|c| c.is_ascii_digit()) || head.len() == 1)
                    && head.len() <= 3
                    && (rest.starts_with(". ") || rest.starts_with(") "))
            }
            _ => false,
        }
    }

    /// Median of the baseline steps between consecutive lines of the same size, per size.
    fn line_steps(lines: &[Line]) -> HashMap<u32, f64> {
        let mut steps: HashMap<u32, Vec<f64>> = HashMap::new();
        for w in lines.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            let d = b.y - a.y;
            if a.page == b.page && half_points(a.size) == half_points(b.size) && d > 0.5 * a.size && d < 2.5 * a.size {
                steps.entry(half_points(a.size)).or_default().push(d);
            }
        }
        steps
            .into_iter()
            .map(|(k, mut v)| {
                v.sort_by(f64::total_cmp);
                (k, v[v.len() / 2])
            })
            .collect()
    }

    pub fn to_rich(glyphs: Vec<Glyph>) -> Result<RichDoc> {
        let mut lines = lines(glyphs);
        // Page numbers: a bare number as the first or last line of a page.
        let mut drop = vec![false; lines.len()];
        for i in 0..lines.len() {
            let first = i == 0 || lines[i - 1].page != lines[i].page;
            let last = i + 1 == lines.len() || lines[i + 1].page != lines[i].page;
            if (first || last) && is_page_number(&lines[i].text()) {
                drop[i] = true;
            }
        }
        let mut keep = drop.iter().map(|d| !d);
        lines.retain(|_| keep.next().unwrap_or(true));

        let steps = line_steps(&lines);
        let step_for = |size: f64| steps.get(&half_points(size)).copied().unwrap_or(1.25 * size);
        // Body size: the size with the most characters.
        let mut by_size: HashMap<u32, usize> = HashMap::new();
        for l in &lines {
            *by_size.entry(half_points(l.size)).or_default() += l.glyphs.len();
        }
        let body =
            by_size.into_iter().max_by_key(|(hp, n)| (*n, *hp)).map(|(hp, _)| f64::from(hp) / 2.0).unwrap_or(10.0);
        // Left margin per page: the leftmost line start.
        let mut margin: HashMap<u32, f64> = HashMap::new();
        for l in &lines {
            let m = margin.entry(l.page).or_insert(f64::MAX);
            *m = m.min(l.x0);
        }

        let mut b = Builder::default();
        let mut pieces: Vec<(u16, String)> = Vec::new();
        let (mut gap, mut indent) = (0.0f32, 0.0f32);
        let mut prev: Option<&Line> = None;
        for line in &lines {
            let text = line.text();
            let new_block = match prev {
                None => true,
                Some(p) if p.page != line.page => {
                    // A paragraph may run on over a page break.
                    let ended = pieces
                        .last()
                        .map(|(_, t)| t.trim_end().ends_with(['.', ':', '!', '?', '"', '”', ')']))
                        .unwrap_or(true);
                    ended || half_points(p.size) != half_points(line.size) || starts_list_item(&text)
                }
                Some(p) => {
                    let d = line.y - p.y;
                    d > 1.3 * step_for(p.size.max(line.size))
                        || (half_points(p.size) != half_points(line.size) && (p.size - line.size).abs() > 0.75)
                        || starts_list_item(&text)
                }
            };
            if new_block {
                if !pieces.is_empty() {
                    b.block(gap, indent, std::mem::take(&mut pieces));
                }
                gap = match prev {
                    Some(p) if p.page == line.page => {
                        let extra = (line.y - p.y) - step_for(p.size.max(line.size));
                        ((extra / body) as f32).clamp(0.0, 3.0)
                    }
                    Some(_) => 0.8,
                    None => 0.0,
                };
                gap = (gap * 10.0).round() / 10.0;
                let m = margin.get(&line.page).copied().unwrap_or(line.x0);
                indent = ((((line.x0 - m) / body) as f32).clamp(0.0, 12.0) * 10.0).round() / 10.0;
            } else if let Some((_, last)) = pieces.last_mut() {
                // Join the lines: a hyphen at a line end before a lowercase letter stays, without a space.
                let hyphen = last.ends_with('-') && last.chars().rev().nth(1).is_some_and(char::is_alphanumeric);
                let lower_next = text.trim_start().chars().next().is_some_and(char::is_lowercase);
                let joined_word = hyphen && lower_next;
                if !joined_word && !last.ends_with(' ') {
                    last.push(' ');
                }
            }
            push_line(&mut b, &mut pieces, line);
            prev = Some(line);
        }
        if !pieces.is_empty() {
            b.block(gap, indent, pieces);
        }
        b.finish()
    }

    /// The line's glyphs as styled pieces (spaces inserted where the glyphs leave a gap).
    fn push_line(b: &mut Builder, pieces: &mut Vec<(u16, String)>, line: &Line) {
        let mut prev: Option<&Glyph> = None;
        for g in &line.glyphs {
            let s = b.style(StyleKey::from_font_name(&g.font, g.rgb, g.size));
            if let Some(p) = prev {
                let gap = g.x - (p.x + p.w);
                if gap > 0.15 * g.size.min(p.size) && !p.text.ends_with(' ') && !g.text.starts_with(' ') {
                    // The space belongs to the text before it ("SAY: " then the speech).
                    if let Some((_, lt)) = pieces.last_mut() {
                        lt.push(' ');
                    }
                }
            }
            let t = g.text.clone();
            match pieces.last_mut() {
                Some((ls, lt)) if *ls == s => lt.push_str(&t),
                _ => pieces.push((s, t)),
            }
            prev = Some(g);
        }
    }

    pub fn extract(bytes: &[u8]) -> Result<RichDoc> {
        to_rich(glyphs(bytes)?)
    }
}

// ---------- DOCX ----------

pub mod docx {
    use super::*;
    use quick_xml::events::{BytesStart, Event};
    use std::io::Read;

    #[derive(Debug, Clone, Default)]
    struct RunProps {
        bold: Option<bool>,
        italic: Option<bool>,
        color: Option<[u8; 3]>,
        half_pt: Option<u32>,
        font: Option<String>,
    }

    fn attr(e: &BytesStart, name: &[u8]) -> Option<String> {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == name)
            .and_then(|a| a.unescape_value().ok())
            .map(|v| v.into_owned())
    }

    /// `<w:b/>` is on; `<w:b w:val="0"/>` (or false / none) is off.
    fn flag(e: &BytesStart) -> bool {
        !matches!(attr(e, b"w:val").as_deref(), Some("0" | "false" | "none" | "off"))
    }

    fn parse_hex(v: &str) -> Option<[u8; 3]> {
        if v.len() != 6 || v.eq_ignore_ascii_case("auto") {
            return None;
        }
        let n = u32::from_str_radix(v, 16).ok()?;
        Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
    }

    fn read_part(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str) -> Option<String> {
        let mut s = String::new();
        zip.by_name(name).ok()?.read_to_string(&mut s).ok()?;
        Some(s)
    }

    /// Paragraph style id → (run props, heading level; 0 = title).
    type ParaStyles = HashMap<String, (RunProps, Option<u8>)>;

    /// Paragraph styles from styles.xml, plus the default size (half points) and font.
    fn styles(xml: &str) -> (ParaStyles, Option<u32>, Option<String>) {
        let mut out = HashMap::new();
        let mut reader = quick_xml::Reader::from_str(xml);
        let (mut cur, mut props, mut level): (Option<String>, RunProps, Option<u8>) = (None, RunProps::default(), None);
        let (mut default_sz, mut default_font, mut in_defaults) = (None, None, false);
        loop {
            let ev = match reader.read_event() {
                Ok(Event::Eof) | Err(_) => break,
                Ok(ev) => ev,
            };
            match ev {
                Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                    b"w:docDefaults" => in_defaults = true,
                    b"w:style" => {
                        cur = attr(&e, b"w:styleId");
                        props = RunProps::default();
                        level = None;
                    }
                    b"w:name" => {
                        if let Some(n) = attr(&e, b"w:val") {
                            let n = n.to_ascii_lowercase();
                            if let Some(d) = n.strip_prefix("heading ").and_then(|d| d.trim().parse::<u8>().ok()) {
                                level = Some(d);
                            } else if n == "title" {
                                level = Some(0);
                            }
                        }
                    }
                    b"w:b" => props.bold = Some(flag(&e)),
                    b"w:i" => props.italic = Some(flag(&e)),
                    b"w:color" => props.color = attr(&e, b"w:val").and_then(|v| parse_hex(&v)),
                    b"w:sz" => {
                        let sz = attr(&e, b"w:val").and_then(|v| v.parse().ok());
                        if in_defaults {
                            default_sz = sz;
                        } else {
                            props.half_pt = sz;
                        }
                    }
                    b"w:rFonts" => {
                        let f = attr(&e, b"w:ascii");
                        if in_defaults {
                            default_font = f;
                        } else {
                            props.font = f;
                        }
                    }
                    _ => {}
                },
                Event::End(e) => match e.name().as_ref() {
                    b"w:docDefaults" => in_defaults = false,
                    b"w:style" => {
                        if let Some(id) = cur.take() {
                            out.insert(id, (std::mem::take(&mut props), level.take()));
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        (out, default_sz, default_font)
    }

    pub fn extract(bytes: &[u8]) -> Result<RichDoc> {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .map_err(|e| SscError::Invalid(format!("not a DOCX file: {e}")))?;
        let doc = read_part(&mut zip, "word/document.xml")
            .ok_or_else(|| SscError::Invalid("DOCX without word/document.xml".into()))?;
        let (pstyles, default_sz, default_font) =
            read_part(&mut zip, "word/styles.xml").map(|x| styles(&x)).unwrap_or_default();
        let base_hp = default_sz.unwrap_or(22);
        let base_font = default_font.unwrap_or_else(|| "Calibri".into());

        let mut b = Builder::default();
        let mut reader = quick_xml::Reader::from_str(&doc);
        let mut pieces: Vec<(u16, String)> = Vec::new();
        let (mut ppr, mut rpr) = (RunProps::default(), RunProps::default());
        let (mut heading, mut list_level, mut in_rpr, mut in_ppr, mut in_text) =
            (None::<u8>, None::<u32>, false, false, false);
        let style_of = |ppr: &RunProps, rpr: &RunProps, heading: Option<u8>| {
            let heading_hp = heading.map(|h| match h {
                0 => base_hp * 2,
                1 => base_hp * 16 / 10,
                2 => base_hp * 13 / 10,
                _ => base_hp * 11 / 10,
            });
            let hp = rpr.half_pt.or(ppr.half_pt).or(heading_hp).unwrap_or(base_hp);
            let font = rpr.font.clone().or(ppr.font.clone()).unwrap_or(base_font.clone());
            let lower = font.to_ascii_lowercase();
            StyleKey {
                mono: ["mono", "courier", "consol", "menlo", "code"].iter().any(|w| lower.contains(w)),
                font,
                bold: rpr.bold.or(ppr.bold).unwrap_or(heading.is_some()),
                italic: rpr.italic.or(ppr.italic).unwrap_or(false),
                rgb: rpr.color.or(ppr.color),
                half_pt: hp,
            }
        };
        loop {
            let ev = reader.read_event().map_err(|e| SscError::Invalid(format!("DOCX XML: {e}")))?;
            match ev {
                Event::Eof => break,
                Event::Start(e) if e.name().as_ref() == b"w:pPr" => in_ppr = true,
                Event::Start(e) => match e.name().as_ref() {
                    b"w:p" => {
                        ppr = RunProps::default();
                        heading = None;
                        list_level = None;
                    }
                    b"w:rPr" => in_rpr = true,
                    b"w:r" => rpr = RunProps::default(),
                    b"w:t" => in_text = true,
                    _ => {}
                },
                Event::Empty(e) => match e.name().as_ref() {
                    b"w:pStyle" if in_ppr => {
                        if let Some((p, lvl)) = attr(&e, b"w:val").and_then(|v| pstyles.get(&v)) {
                            ppr = p.clone();
                            heading = *lvl;
                        }
                    }
                    b"w:ilvl" if in_ppr => list_level = attr(&e, b"w:val").and_then(|v| v.parse().ok()).or(Some(0)),
                    b"w:numId" if in_ppr => list_level = list_level.or(Some(0)),
                    b"w:b" if in_rpr && !in_ppr => rpr.bold = Some(flag(&e)),
                    b"w:i" if in_rpr && !in_ppr => rpr.italic = Some(flag(&e)),
                    b"w:color" if in_rpr && !in_ppr => rpr.color = attr(&e, b"w:val").and_then(|v| parse_hex(&v)),
                    b"w:sz" if in_rpr && !in_ppr => rpr.half_pt = attr(&e, b"w:val").and_then(|v| v.parse().ok()),
                    b"w:rFonts" if in_rpr && !in_ppr => rpr.font = attr(&e, b"w:ascii"),
                    b"w:tab" => {
                        let s = b.style(style_of(&ppr, &rpr, heading));
                        pieces.push((s, " ".into()));
                    }
                    b"w:br" | b"w:cr" => {
                        let s = b.style(style_of(&ppr, &rpr, heading));
                        pieces.push((s, " ".into()));
                    }
                    _ => {}
                },
                Event::End(e) => match e.name().as_ref() {
                    b"w:pPr" => in_ppr = false,
                    b"w:rPr" => in_rpr = false,
                    b"w:t" => in_text = false,
                    b"w:p" => {
                        if let Some(lvl) = list_level {
                            let s = b.style(style_of(&ppr, &RunProps::default(), heading));
                            pieces.insert(0, (s, "• ".into()));
                            let gap = 0.2;
                            b.block(gap, 1.2 * (lvl as f32 + 1.0), std::mem::take(&mut pieces));
                        } else {
                            let gap = if heading.is_some() { 1.0 } else { 0.5 };
                            b.block(gap, 0.0, std::mem::take(&mut pieces));
                        }
                    }
                    _ => {}
                },
                Event::Text(t) if in_text => {
                    let t = t.unescape().map_err(|e| SscError::Invalid(format!("DOCX XML: {e}")))?;
                    let s = b.style(style_of(&ppr, &rpr, heading));
                    pieces.push((s, t.into_owned()));
                }
                _ => {}
            }
        }
        if let Some(first) = b.blocks.first_mut() {
            first.gap = 0.0;
        }
        b.finish()
    }
}

/// The styled text of a document, for kinds that carry styling (PDF, DOCX).
pub fn extract(kind: crate::ingest::DocKind, bytes: &[u8]) -> Option<Result<RichDoc>> {
    use crate::ingest::DocKind;
    match kind {
        DocKind::Pdf => Some(pdf::extract(bytes)),
        DocKind::Docx => Some(docx::extract(bytes)),
        DocKind::Text | DocKind::Markdown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::pdf::Glyph;
    use super::*;

    /// Glyphs for `text` at (x, y), 0.5 em advance each.
    fn word(page: u32, x: f64, y: f64, size: f64, font: &str, rgb: Option<[u8; 3]>, text: &str) -> Vec<Glyph> {
        text.chars()
            .enumerate()
            .map(|(i, c)| Glyph {
                page,
                x: x + i as f64 * size * 0.5,
                y,
                w: size * 0.5,
                size,
                text: c.to_string(),
                font: font.into(),
                rgb,
            })
            .collect()
    }

    const GREEN: Option<[u8; 3]> = Some([0x0a, 0x3d, 0x2d]);
    const INK: Option<[u8; 3]> = Some([0x21, 0x21, 0x21]);

    fn page_of_script() -> Vec<Glyph> {
        let mut g = Vec::new();
        g.extend(word(1, 72., 80., 18., "ABCDEF+Carlito-Bold", GREEN, "RECORDING SCRIPT"));
        // A paragraph over two lines: bold label, then speech.
        g.extend(word(1, 72., 130., 10., "PHVFWU+Carlito-Bold", GREEN, "SAY:"));
        g.extend(word(1, 96., 130., 10., "GICQRP+Carlito", INK, "\"I'm designing a booth for a company exhibiting"));
        g.extend(word(1, 72., 143., 10., "GICQRP+Carlito", INK, "at the Expo.\""));
        // A direction, after a paragraph gap.
        g.extend(word(1, 72., 165., 10., "KDNXFV+Carlito-Italic", INK, "(pause 1 second)"));
        // A list whose numbers arrive at the end of the content stream.
        g.extend(word(1, 90., 190., 10., "GICQRP+Carlito", INK, "AutoCAD Web"));
        g.extend(word(1, 90., 203., 10., "GICQRP+Carlito", INK, "Google Sheets"));
        g.extend(word(1, 900., 700., 10., "GICQRP+Carlito", INK, "1"));
        g.extend(word(1, 78., 190., 10., "GICQRP+Carlito", INK, "1."));
        g.extend(word(1, 78., 203., 10., "GICQRP+Carlito", INK, "2."));
        g
    }

    #[test]
    fn pdf_lines_paragraphs_and_styles() {
        let doc = pdf::to_rich(page_of_script()).unwrap();
        let texts: Vec<String> = doc.blocks.iter().map(|b| b.runs.iter().map(|r| r.t.as_str()).collect()).collect();
        assert_eq!(
            texts,
            [
                "RECORDING SCRIPT",
                "SAY: \"I'm designing a booth for a company exhibiting at the Expo.\"",
                "(pause 1 second)",
                "1. AutoCAD Web",
                "2. Google Sheets",
            ],
            "{texts:#?}"
        );
        // Styles: the speech is the body; the label is bold green; the direction italic.
        let body = doc.body_style().unwrap() as usize;
        assert_eq!(doc.styles[body].font, "Carlito");
        assert!(!doc.styles[body].bold && !doc.styles[body].italic);
        let say = &doc.blocks[1].runs;
        assert_eq!(say[0].t, "SAY: ");
        let label = &doc.styles[say[0].s as usize];
        assert!(label.bold && label.color.as_deref() == Some("#0a3d2d"));
        let dir = &doc.styles[doc.blocks[2].runs[0].s as usize];
        assert!(dir.italic && !dir.bold);
        let title = &doc.styles[doc.blocks[0].runs[0].s as usize];
        assert_eq!((title.size, title.rel), (18.0, 1.8));
        // Spacing: the direction follows a gap; list items are indented past the margin.
        assert!(doc.blocks[2].gap > 0.5, "{:?}", doc.blocks[2]);
        assert!(doc.blocks[3].indent > 0.0);
        // The page number is gone and the plain text is what the prompter counts.
        assert!(!doc.plain().contains("\n1\n") && doc.plain().ends_with("2. Google Sheets"));
        doc.validate().unwrap();
    }

    #[test]
    fn paragraphs_continue_over_a_page_break() {
        let mut g = word(1, 72., 700., 10., "Carlito", INK, "the analysis drives");
        g.extend(word(2, 72., 72., 10., "Carlito", INK, "the design."));
        g.extend(word(2, 72., 110., 10., "Carlito", INK, "Next one."));
        let doc = pdf::to_rich(g).unwrap();
        assert_eq!(doc.plain(), "the analysis drives the design.\n\nNext one.");
    }

    #[test]
    fn fake_bold_and_ligatures() {
        let mut g = word(1, 72., 100., 10., "Carlito", INK, "of");
        g.extend(word(1, 72.05, 100., 10., "Carlito", INK, "of")); // drawn twice for a bold look
        g.extend(word(1, 90., 100., 10., "Carlito", INK, "\u{fb01}ntech"));
        assert_eq!(pdf::to_rich(g).unwrap().plain(), "of fintech");
    }

    #[test]
    fn line_end_hyphens() {
        let mut g = word(1, 72., 100., 10., "Carlito", INK, "a 6-by-6-");
        g.extend(word(1, 72., 113., 10., "Carlito", INK, "metre booth, well-"));
        g.extend(word(1, 72., 126., 10., "Carlito", INK, "Known"));
        assert_eq!(pdf::to_rich(g).unwrap().plain(), "a 6-by-6-metre booth, well- Known");
    }

    #[test]
    fn plain_text_as_a_document() {
        let d = RichDoc::from_plain("Hello there.\n\nFirst point\nsecond point\n\n\n  Last.  ");
        assert_eq!(d.plain(), "Hello there.\n\nFirst point\n\nsecond point\n\nLast.");
        assert_eq!(d.blocks.iter().map(|b| b.gap).collect::<Vec<_>>(), [0.0, 1.6, 0.0, 1.6]);
        assert_eq!(d.styles.len(), 1);
        d.validate().unwrap();
        assert!(RichDoc::from_plain("  ").blocks.is_empty());
    }

    #[test]
    fn font_names() {
        let k = StyleKey::from_font_name("PHVFWU+Carlito-BoldItalic", None, 10.2);
        assert_eq!((k.font.as_str(), k.bold, k.italic, k.mono, k.half_pt), ("Carlito", true, true, false, 20));
        let k = StyleKey::from_font_name("IKCJUC+DejaVu-Sans-Mono", None, 9.0);
        assert!(k.mono && k.font == "DejaVu");
        let k = StyleKey::from_font_name("Arial,Bold", None, 9.0);
        assert!(k.bold && k.font == "Arial");
        let k = StyleKey::from_font_name("TimesNewRomanPSMT", None, 9.0);
        assert!(!k.bold && !k.italic);
    }

    #[test]
    fn colors_for_the_dark_overlay() {
        // Neutral ink becomes the default text colour.
        assert_eq!(shown_color([0x21, 0x21, 0x21]), None);
        assert_eq!(shown_color([0x33, 0x33, 0x33]), None);
        // Dark green stays green and becomes readable.
        let g = shown_color([0x0a, 0x3d, 0x2d]).unwrap();
        assert!(contrast(g, OVERLAY_BG) >= MIN_CONTRAST, "{g:?}");
        assert!(g[1] > g[0] && g[1] > g[2], "still green: {g:?}");
        // A colour that already reads well is kept.
        assert_eq!(shown_color([0xff, 0x80, 0x00]), Some([0xff, 0x80, 0x00]));
        // Every hue ends readable.
        for h in 0..36 {
            let c = from_hsl(f64::from(h) / 36.0, 0.8, 0.15);
            let s = shown_color(c).unwrap();
            assert!(contrast(s, OVERLAY_BG) >= MIN_CONTRAST, "{c:?} → {s:?}");
        }
    }

    #[test]
    fn validation_rejects_bad_data() {
        let mut doc = pdf::to_rich(word(1, 72., 100., 10., "Carlito", INK, "hello")).unwrap();
        doc.validate().unwrap();
        doc.styles[0].shown = Some("red;background:url(x)".into());
        assert!(doc.validate().is_err());
        let mut doc = pdf::to_rich(word(1, 72., 100., 10., "Carlito", INK, "hello")).unwrap();
        doc.blocks[0].runs[0].s = 9;
        assert!(doc.validate().is_err());
    }

    fn docx_bytes(document: &str, styles: &str) -> Vec<u8> {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default();
            z.start_file("word/document.xml", o).unwrap();
            z.write_all(document.as_bytes()).unwrap();
            z.start_file("word/styles.xml", o).unwrap();
            z.write_all(styles.as_bytes()).unwrap();
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn docx_runs_headings_and_lists() {
        let styles = r#"<w:styles xmlns:w="w"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri"/><w:sz w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>
<w:style w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:color w:val="2F5496"/></w:rPr></w:style></w:styles>"#;
        let document = r#"<w:document xmlns:w="w"><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Phase 1</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:b/><w:color w:val="0A3D2D"/></w:rPr><w:t xml:space="preserve">SAY: </w:t></w:r><w:r><w:t>"Hello there."</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:i/></w:rPr><w:t>(pause)</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>AutoCAD Web</w:t></w:r></w:p>
</w:body></w:document>"#;
        let doc = docx::extract(&docx_bytes(document, styles)).unwrap();
        assert_eq!(doc.plain(), "Phase 1\n\nSAY: \"Hello there.\"\n\n(pause)\n\n• AutoCAD Web");
        let h = &doc.styles[doc.blocks[0].runs[0].s as usize];
        assert!(h.bold && h.rel > 1.4 && h.color.as_deref() == Some("#2f5496"));
        let label = &doc.styles[doc.blocks[1].runs[0].s as usize];
        assert!(label.bold && label.color.as_deref() == Some("#0a3d2d"));
        let speech = &doc.styles[doc.blocks[1].runs[1].s as usize];
        assert!(!speech.bold && speech.rel == 1.0);
        assert!(doc.styles[doc.blocks[2].runs[0].s as usize].italic);
        assert!(doc.blocks[3].indent > 0.0);
    }

    /// A real document: `SSC_RICH_FILE=<pdf|docx> [SSC_RICH_OUT=<json>] cargo test -p ssc-memory
    /// rich::tests::real_document -- --ignored --nocapture` prints the styles and the first blocks.
    #[test]
    #[ignore = "needs a document"]
    fn real_document() {
        let path = std::env::var("SSC_RICH_FILE").expect("SSC_RICH_FILE");
        let bytes = std::fs::read(&path).unwrap();
        let kind = crate::ingest::DocKind::from_name(&path).unwrap();
        let t = std::time::Instant::now();
        let doc = extract(kind, &bytes).unwrap().unwrap();
        eprintln!("{} blocks, {} words in {:?}", doc.blocks.len(), doc.plain().split_whitespace().count(), t.elapsed());
        for (i, s) in doc.styles.iter().enumerate() {
            eprintln!(
                "style {i}: {} b={} i={} mono={} {:?}→{:?} {}pt ×{} words={} «{}»",
                s.font, s.bold, s.italic, s.mono, s.color, s.shown, s.size, s.rel, s.words, s.sample
            );
        }
        for b in doc.blocks.iter().take(30) {
            let t: Vec<String> = b.runs.iter().map(|r| format!("[{}]{}", r.s, r.t)).collect();
            eprintln!("gap {:.1} ind {:.1} | {}", b.gap, b.indent, t.join(""));
        }
        if let Ok(out) = std::env::var("SSC_RICH_OUT") {
            std::fs::write(out, serde_json::to_string(&doc).unwrap()).unwrap();
        }
    }
}
