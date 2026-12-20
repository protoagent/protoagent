//! Full GFM Markdown parser and B4-styled iced renderer: headings (with slugs & line numbers for
//! outline/anchors), paragraphs, emphasis, strikethrough, inline code, links, lists (ordered,
//! bullet, and interactive tasklists with source byte ranges), blockquotes, rules, real GFM
//! tables, images, and `syntect` + `two-face` syntax-highlighted fenced code blocks.
//!
//! Parsing and syntax highlighting run once into an owned [`MdDoc`], so `view()` stays cheap.

use crate::components::{edge, hline, icon_btn_s, surface, t, Kind, ICON_COPY};
use crate::theme::{
    self, CANVAS, FG, FG_2, FG_3, HOVER, LINE, LINE_2, MD_LINK, MONO, NEG, POS, RAISED, R_L, R_M,
    R_S, SANS, SANS_SEMI, SP1, SP2, SP3, SP4, T_BODY, T_CAP, T_HEAD, T_META, T_PAGE, T_TITLE,
};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{button, container, rich_text, row, rule, scrollable, space, Column, Row};
use iced::{Alignment, Color, Element, Font, Length, Padding};
use pulldown_cmark::{
    Alignment as CmAlign, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};
use std::ops::Range;
use std::sync::OnceLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

pub mod autolink;
mod highlight;
mod parse;
mod render;
pub mod style;
pub use autolink::{split_autolinks, AutolinkIter, AutolinkSegment};
pub use highlight::*;
use parse::*;
pub use render::*;

/// Computes a GitHub-style heading anchor slug (`"My Heading 1!"` -> `"my-heading-1"`).
pub fn heading_slug(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_dash = false;
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Toggles a Markdown task marker (`[ ]` <-> `[x]`) inside `src` at `range`, returning the
/// updated source string if `range` still points at a valid bracketed task marker.
pub fn toggle_task_in_source(src: &str, range: &Range<usize>) -> Option<String> {
    let slice = src.get(range.clone())?;
    let replacement = if slice.eq_ignore_ascii_case("[x]") {
        "[ ]"
    } else if slice == "[ ]" {
        "[x]"
    } else {
        return None;
    };
    let mut out = String::with_capacity(src.len());
    out.push_str(&src[..range.start]);
    out.push_str(replacement);
    out.push_str(&src[range.end..]);
    Some(out)
}

/// One heading entry extracted from [`MdDoc::outline`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdHeading {
    pub level: u8,
    pub text: String,
    pub slug: String,
    /// Zero-based line number in the Markdown source.
    pub line: usize,
}

/// Column alignment in a GFM Markdown table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MdAlign {
    None,
    Left,
    Center,
    Right,
}

impl From<CmAlign> for MdAlign {
    fn from(a: CmAlign) -> Self {
        match a {
            CmAlign::None => Self::None,
            CmAlign::Left => Self::Left,
            CmAlign::Center => Self::Center,
            CmAlign::Right => Self::Right,
        }
    }
}

/// One inline text run inside a Markdown block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdInline {
    pub text: String,
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

/// One item in an ordered, bullet, or task list.
#[derive(Debug, Clone, PartialEq)]
pub struct MdListItem {
    pub task: Option<bool>,
    /// Byte span of `[ ]` / `[x]` in the source text for interactive toggling.
    pub task_range: Option<Range<usize>>,
    pub blocks: Vec<MdBlock>,
}

/// Block-level AST node parsed from Markdown.
#[derive(Debug, Clone, PartialEq)]
pub enum MdBlock {
    Heading {
        level: u8,
        inlines: Vec<MdInline>,
        slug: String,
        /// Zero-based line index in the source text.
        line: usize,
    },
    Paragraph(Vec<MdInline>),
    CodeBlock {
        lang: String,
        raw: String,
        lines: Vec<Vec<(String, Color)>>,
    },
    List {
        start: Option<u64>,
        items: Vec<MdListItem>,
    },
    BlockQuote(Vec<MdBlock>),
    Rule,
    Table {
        alignments: Vec<MdAlign>,
        headers: Vec<Vec<MdInline>>,
        rows: Vec<Vec<Vec<MdInline>>>,
    },
    Image {
        url: String,
        alt: String,
    },
    Frontmatter {
        lines: Vec<Vec<(String, Color)>>,
    },
}

/// Pre-parsed, pre-highlighted Markdown document ready for cheap rendering.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MdDoc {
    pub blocks: Vec<MdBlock>,
    /// 0-based source line where each top-level block in `blocks` begins.
    pub block_lines: Vec<usize>,
    /// Prefix-sum estimated Y offsets for each block (`len == blocks.len() + 1`, last = total height).
    pub block_cum_y: Vec<f32>,
    /// Total source line count (at least 1).
    pub total_lines: usize,
    /// All image URLs referenced in the document (in encounter order, deduplicated).
    pub images: Vec<String>,
}

impl MdDoc {
    /// Parses `src` with GFM extensions (tables, strikethrough, tasklists, footnotes) and
    /// pre-highlights fenced code blocks.
    pub fn parse(src: &str) -> Self {
        let mut opts = Options::empty();
        opts.insert(Options::ENABLE_TABLES);
        opts.insert(Options::ENABLE_STRIKETHROUGH);
        opts.insert(Options::ENABLE_TASKLISTS);
        opts.insert(Options::ENABLE_FOOTNOTES);
        opts.insert(Options::ENABLE_HEADING_ATTRIBUTES);
        opts.insert(Options::ENABLE_YAML_STYLE_METADATA_BLOCKS);

        let line_starts = build_line_starts(src);
        let mut builder = Builder::new(line_starts);
        for (ev, range) in Parser::new_ext(src, opts).into_offset_iter() {
            builder.push(ev, range);
        }
        builder.finish()
    }

    /// Returns document headings (for an outline popover and `#anchor` lookup).
    pub fn outline(&self) -> Vec<MdHeading> {
        let mut out = Vec::new();
        collect_outline(&self.blocks, &mut out);
        out
    }

    /// Finds the 0-based source line of the heading matching `#anchor` (with or without `#`).
    pub fn line_for_anchor(&self, anchor: &str) -> Option<usize> {
        let target = anchor.trim().trim_start_matches('#');
        let slug = heading_slug(target);
        self.outline()
            .into_iter()
            .find(|h| h.slug == slug || h.slug == target)
            .map(|h| h.line)
    }

    /// Maps a 0-based Markdown source line to a rendered preview scroll fraction (`0.0..=1.0`)
    /// using precomputed per-block estimated visual height prefix sums (zero allocations per call).
    pub fn scroll_fraction_for_line(&self, source_line: usize) -> f32 {
        if self.blocks.is_empty() || source_line == 0 {
            return 0.0;
        }
        let total_lines = self.total_lines.max(1);
        if source_line >= total_lines.saturating_sub(1) {
            return 1.0;
        }
        let total_h = self.block_cum_y.last().copied().unwrap_or(1.0).max(1.0);
        let idx = self
            .block_lines
            .partition_point(|&ln| ln <= source_line)
            .saturating_sub(1);
        let start_line = self.block_lines.get(idx).copied().unwrap_or(0);
        let end_line = self
            .block_lines
            .get(idx + 1)
            .copied()
            .unwrap_or(total_lines)
            .max(start_line + 1);
        let t = ((source_line.saturating_sub(start_line)) as f32 / (end_line - start_line) as f32)
            .clamp(0.0, 1.0);
        let y0 = self.block_cum_y.get(idx).copied().unwrap_or(0.0);
        let y1 = self.block_cum_y.get(idx + 1).copied().unwrap_or(total_h);
        ((y0 + (y1 - y0) * t) / total_h).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_outline_tables_tasks_and_code_blocks() {
        let md = r#"# Main Title

Some **bold**, *italic*, `code`, and [link](https://example.com).

## Section Two

- [x] Done task
- [ ] Open task

| Key | Value |
| --- | ----: |
| a   | 1     |
| b   | 2     |

```toml
[package]
name = "protoagent"
```

![arch](./arch.png)
"#;
        let doc = MdDoc::parse(md);
        assert_eq!(doc.images, vec!["./arch.png"]);
        let outline = doc.outline();
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].slug, "main-title");
        assert_eq!(outline[0].line, 0);
        assert_eq!(outline[1].slug, "section-two");
        assert_eq!(outline[1].line, 4);
        assert_eq!(doc.line_for_anchor("#section-two"), Some(4));

        // Interactive task range toggles exact checkbox bytes in source
        if let MdBlock::List { items, .. } = &doc.blocks[3] {
            let r0 = items[0].task_range.as_ref().expect("done task range");
            let r1 = items[1].task_range.as_ref().expect("open task range");
            assert_eq!(&md[r0.clone()], "[x]");
            assert_eq!(&md[r1.clone()], "[ ]");
            let toggled = toggle_task_in_source(md, r1).expect("toggle succeeds");
            assert!(toggled.contains("- [x] Open task"));
        } else {
            panic!("expected List block");
        }
        assert!(matches!(
            &doc.blocks[4],
            MdBlock::Table { alignments, headers, rows }
            if alignments == &[MdAlign::None, MdAlign::Right]
                && headers.len() == 2
                && rows.len() == 2
        ));
    }

    #[test]
    fn highlights_config_languages_with_two_face() {
        let toml_lines = highlight_code("[server]\nport = 8080\n", "toml");
        assert_eq!(toml_lines.len(), 2);
        let diff_lines = highlight_code("+added\n-removed\n@@ hunk @@\n", "diff");
        assert_eq!(diff_lines[0][0].1, POS);
        assert_eq!(diff_lines[1][0].1, NEG);
        assert_eq!(diff_lines[2][0].1, FG_3);
    }

    #[test]
    fn heading_slug_handles_unicode_and_punctuation() {
        assert_eq!(heading_slug("Hello, World!"), "hello-world");
        assert_eq!(heading_slug("  Шаг 1: Настройка  "), "шаг-1-настройка");
    }

    #[test]
    fn autolinks_bare_urls_and_preserves_balanced_parens() {
        let doc = MdDoc::parse(
            "Linear: https://linear.app/cancore/issue/BUG-1972. \
             (http://example.com/a(b)) [site](https://example.com) https:// ",
        );
        let MdBlock::Paragraph(inlines) = &doc.blocks[0] else {
            panic!("expected Paragraph block");
        };
        let links: Vec<(&str, &str)> = inlines
            .iter()
            .filter_map(|i| i.link.as_deref().map(|u| (i.text.as_str(), u)))
            .collect();
        assert_eq!(
            links,
            vec![
                (
                    "https://linear.app/cancore/issue/BUG-1972",
                    "https://linear.app/cancore/issue/BUG-1972",
                ),
                ("http://example.com/a(b)", "http://example.com/a(b)"),
                ("site", "https://example.com"),
            ]
        );
        let full: String = inlines.iter().map(|i| i.text.as_str()).collect();
        assert!(full.contains("BUG-1972. (http://example.com/a(b))"));
        assert!(full.ends_with("https://"));
    }

    #[test]
    fn scroll_fraction_for_line_matches_cached_prefix_sums() {
        let empty = MdDoc::parse("");
        assert_eq!(empty.scroll_fraction_for_line(0), 0.0);
        assert_eq!(empty.scroll_fraction_for_line(5), 0.0);

        let src = "# Title\n\nParagraph text.\n\n![hero](a.png)\n\n```rust\nfn a() {}\nfn b() {}\n```\n\n| A | B |\n| - | - |\n| 1 | 2 |\n\nEnd.\n";
        let md = MdDoc::parse(src);
        assert_eq!(md.block_cum_y.len(), md.blocks.len() + 1);
        assert_eq!(md.block_cum_y[0], 0.0);

        // Compare against naive recomputation for every source line.
        let mut naive = Vec::with_capacity(md.blocks.len() + 1);
        let mut y = 0.0f32;
        for b in &md.blocks {
            naive.push(y);
            y += estimate_block_height(b) + SP3;
        }
        let total_h = y.max(1.0);
        naive.push(total_h);
        assert_eq!(md.block_cum_y, naive);

        let mut prev = 0.0f32;
        for line in 0..=md.total_lines {
            let frac = md.scroll_fraction_for_line(line);
            assert!(
                (0.0..=1.0).contains(&frac),
                "fraction out of range at line {line}: {frac}"
            );
            assert!(
                frac + f32::EPSILON >= prev,
                "fraction regressed at line {line}: {prev} -> {frac}"
            );
            prev = frac;
        }
        assert_eq!(md.scroll_fraction_for_line(0), 0.0);
        assert_eq!(md.scroll_fraction_for_line(md.total_lines), 1.0);
    }

    #[test]
    fn yaml_frontmatter_renders_as_metadata_not_heading() {
        let src =
            "---\nname: rust-engineer\ndescription: Writes Rust\n---\n\n# Rust Engineer\n\nBody.\n";
        let doc = MdDoc::parse(src);
        assert!(
            matches!(&doc.blocks[0], MdBlock::Frontmatter { lines } if !lines.is_empty()),
            "expected Frontmatter block first, got {:?}",
            doc.blocks.first()
        );
        assert!(
            matches!(&doc.blocks[1], MdBlock::Heading { level: 1, .. }),
            "expected H1 heading after frontmatter, got {:?}",
            doc.blocks.get(1)
        );
        let outline = doc.outline();
        assert_eq!(outline.len(), 1);
        assert_eq!(outline[0].text, "Rust Engineer");
    }
}
