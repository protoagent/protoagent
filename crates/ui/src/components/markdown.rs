//! Full GFM Markdown parser and B4-styled iced renderer: headings (with slugs & line numbers for
//! outline/anchors), paragraphs, emphasis, strikethrough, inline code, links, lists (ordered,
//! bullet, and interactive tasklists with source byte ranges), blockquotes, rules, real GFM
//! tables, images, and `syntect` + `two-face` syntax-highlighted fenced code blocks.
//!
//! Parsing and syntax highlighting run once into an owned [`MdDoc`], so `view()` stays cheap.

use crate::components::{edge, hline, icon_btn_s, surface, t, Kind, ICON_COPY};
use crate::theme::{
    self, CANVAS, FG, FG_2, FG_3, HOVER, LINE, LINE_2, MD_LINK, MONO, MONO_SEMI, NEG, POS, RAISED,
    R_M, R_S, SANS, SANS_SEMI, SP1, SP2, SP3, SP4, T_BODY, T_CAP, T_HEAD, T_META, T_PAGE, T_TITLE,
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

struct HighlightEngine {
    syntaxes: SyntaxSet,
    theme: Theme,
}

fn highlighter() -> &'static HighlightEngine {
    static ENGINE: OnceLock<HighlightEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let syntaxes = two_face::syntax::extra_newlines();
        let themes = ThemeSet::load_defaults();
        let theme = themes
            .themes
            .get("base16-ocean.dark")
            .cloned()
            .unwrap_or_default();
        HighlightEngine { syntaxes, theme }
    })
}

/// Highlights `code` in `lang` into owned per-line `(text, color)` runs.
pub fn highlight_code(code: &str, lang: &str) -> Vec<Vec<(String, Color)>> {
    let engine = highlighter();
    let token = lang.split_whitespace().next().unwrap_or("");
    let is_diff = token.eq_ignore_ascii_case("diff");
    let syntax = if token.is_empty() {
        None
    } else {
        engine
            .syntaxes
            .find_syntax_by_token(token)
            .or_else(|| engine.syntaxes.find_syntax_by_extension(token))
    };

    if is_diff {
        return code
            .lines()
            .map(|l| {
                let col = match l.chars().next() {
                    Some('+') => POS,
                    Some('-') => NEG,
                    Some('@') => FG_3,
                    _ => FG,
                };
                vec![(l.to_string(), col)]
            })
            .collect();
    }

    let Some(syn) = syntax else {
        return code.lines().map(|l| vec![(l.to_string(), FG)]).collect();
    };

    let mut hl = HighlightLines::new(syn, &engine.theme);
    let mut out = Vec::new();
    for line in LinesWithEndings::from(code) {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        match hl.highlight_line(line, &engine.syntaxes) {
            Ok(ranges) => {
                let mut spans = Vec::new();
                for (st, seg) in ranges {
                    let s = seg.trim_end_matches(['\r', '\n']);
                    if s.is_empty() {
                        continue;
                    }
                    let c = Color::from_rgb8(st.foreground.r, st.foreground.g, st.foreground.b);
                    spans.push((s.to_string(), c));
                }
                if spans.is_empty() {
                    spans.push((String::new(), FG));
                }
                out.push(spans);
            }
            Err(_) => out.push(vec![(trimmed.to_string(), FG)]),
        }
    }
    if out.is_empty() {
        out.push(vec![(String::new(), FG)]);
    }
    out
}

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
}

/// Pre-parsed, pre-highlighted Markdown document ready for cheap rendering.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MdDoc {
    pub blocks: Vec<MdBlock>,
    /// 0-based source line where each top-level block in `blocks` begins.
    pub block_lines: Vec<usize>,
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
    /// using per-block estimated visual heights (so images, tables, and code blocks stay aligned).
    pub fn scroll_fraction_for_line(&self, source_line: usize) -> f32 {
        if self.blocks.is_empty() || source_line == 0 {
            return 0.0;
        }
        let mut cum_y = Vec::with_capacity(self.blocks.len() + 1);
        let mut y = 0.0f32;
        for b in &self.blocks {
            cum_y.push(y);
            y += estimate_block_height(b) + SP3;
        }
        let total_h = y.max(1.0);
        cum_y.push(total_h);

        let total_lines = self.total_lines.max(1);
        if source_line >= total_lines.saturating_sub(1) {
            return 1.0;
        }

        let mut idx = 0usize;
        for (i, &ln) in self.block_lines.iter().enumerate() {
            if ln <= source_line {
                idx = i;
            } else {
                break;
            }
        }
        let start_line = self.block_lines.get(idx).copied().unwrap_or(0);
        let end_line = self
            .block_lines
            .get(idx + 1)
            .copied()
            .unwrap_or(total_lines)
            .max(start_line + 1);
        let t = ((source_line.saturating_sub(start_line)) as f32 / (end_line - start_line) as f32)
            .clamp(0.0, 1.0);
        let y0 = cum_y.get(idx).copied().unwrap_or(0.0);
        let y1 = cum_y.get(idx + 1).copied().unwrap_or(total_h);
        ((y0 + (y1 - y0) * t) / total_h).clamp(0.0, 1.0)
    }
}

fn estimate_block_height(block: &MdBlock) -> f32 {
    match block {
        MdBlock::Heading { level, .. } => match level {
            1 => 44.0,
            2 => 36.0,
            _ => 28.0,
        },
        MdBlock::Paragraph(inlines) => {
            let chars: usize = inlines.iter().map(|i| i.text.chars().count()).sum();
            let lines = (chars / 72).max(1) as f32;
            lines * 20.0
        }
        MdBlock::CodeBlock { lines, .. } => 36.0 + (lines.len().max(1) as f32) * 18.0,
        MdBlock::List { items, .. } => items
            .iter()
            .map(|it| {
                it.blocks
                    .iter()
                    .map(estimate_block_height)
                    .sum::<f32>()
                    .max(22.0)
                    + SP1
            })
            .sum(),
        MdBlock::BlockQuote(inner) => inner
            .iter()
            .map(estimate_block_height)
            .sum::<f32>()
            .max(24.0),
        MdBlock::Table { rows, .. } => 32.0 + (rows.len() as f32) * 28.0,
        MdBlock::Rule => 16.0,
        MdBlock::Image { .. } => 220.0,
    }
}

fn collect_outline(blocks: &[MdBlock], out: &mut Vec<MdHeading>) {
    for b in blocks {
        match b {
            MdBlock::Heading {
                level,
                inlines,
                slug,
                line,
            } => {
                let text: String = inlines.iter().map(|i| i.text.as_str()).collect();
                out.push(MdHeading {
                    level: *level,
                    text,
                    slug: slug.clone(),
                    line: *line,
                });
            }
            MdBlock::BlockQuote(inner) => collect_outline(inner, out),
            _ => {}
        }
    }
}

fn build_line_starts(src: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, b) in src.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

#[derive(Debug)]
enum Frame {
    Root(Vec<MdBlock>),
    Heading {
        level: u8,
        inlines: Vec<MdInline>,
        line: usize,
    },
    Paragraph(Vec<MdInline>),
    CodeBlock {
        lang: String,
        raw: String,
    },
    List {
        start: Option<u64>,
        items: Vec<MdListItem>,
    },
    ListItem {
        task: Option<bool>,
        task_range: Option<Range<usize>>,
        blocks: Vec<MdBlock>,
        inline_buf: Vec<MdInline>,
    },
    BlockQuote(Vec<MdBlock>),
    Table {
        alignments: Vec<MdAlign>,
        headers: Vec<Vec<MdInline>>,
        rows: Vec<Vec<Vec<MdInline>>>,
        in_head: bool,
        cur_row: Vec<Vec<MdInline>>,
    },
    TableCell(Vec<MdInline>),
    Image {
        url: String,
        alt: String,
    },
}

struct Builder {
    stack: Vec<Frame>,
    line_starts: Vec<usize>,
    block_lines: Vec<usize>,
    root_start_line: usize,
    strong: usize,
    emphasis: usize,
    strike: usize,
    link: Option<String>,
    images: Vec<String>,
}

impl Builder {
    fn new(line_starts: Vec<usize>) -> Self {
        Self {
            stack: vec![Frame::Root(Vec::new())],
            line_starts,
            block_lines: Vec::new(),
            root_start_line: 0,
            strong: 0,
            emphasis: 0,
            strike: 0,
            link: None,
            images: Vec::new(),
        }
    }

    fn line_of(&self, byte_off: usize) -> usize {
        match self.line_starts.binary_search(&byte_off) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        }
    }

    fn emit_block(&mut self, block: MdBlock) {
        let mut pushed_root = false;
        match self.stack.last_mut() {
            Some(Frame::Root(v)) => {
                v.push(block);
                pushed_root = true;
            }
            Some(Frame::BlockQuote(v)) => v.push(block),
            Some(Frame::ListItem {
                blocks, inline_buf, ..
            }) => {
                if !inline_buf.is_empty() {
                    let taken = std::mem::take(inline_buf);
                    blocks.push(MdBlock::Paragraph(taken));
                }
                blocks.push(block);
            }
            _ => {
                if let Some(Frame::Root(v)) = self.stack.first_mut() {
                    v.push(block);
                    pushed_root = true;
                }
            }
        }
        if pushed_root {
            self.block_lines.push(self.root_start_line);
        }
    }

    fn emit_inline(&mut self, run: MdInline) {
        match self.stack.last_mut() {
            Some(Frame::Heading { inlines, .. })
            | Some(Frame::Paragraph(inlines))
            | Some(Frame::TableCell(inlines))
            | Some(Frame::ListItem {
                inline_buf: inlines,
                ..
            }) => inlines.push(run),
            Some(Frame::Image { alt, .. }) => alt.push_str(&run.text),
            Some(Frame::CodeBlock { raw, .. }) => raw.push_str(&run.text),
            _ => {}
        }
    }

    fn make_inline(&self, text: String, code: bool) -> MdInline {
        MdInline {
            text,
            strong: self.strong > 0,
            emphasis: self.emphasis > 0,
            strike: self.strike > 0,
            code,
            link: self.link.clone(),
        }
    }

    fn push(&mut self, ev: Event<'_>, range: Range<usize>) {
        if self.stack.len() == 1 {
            self.root_start_line = self.line_of(range.start);
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    let lvl = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    };
                    let line = self.line_of(range.start);
                    self.stack.push(Frame::Heading {
                        level: lvl,
                        inlines: Vec::new(),
                        line,
                    });
                }
                Tag::Paragraph => self.stack.push(Frame::Paragraph(Vec::new())),
                Tag::CodeBlock(kind) => {
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => info.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    self.stack.push(Frame::CodeBlock {
                        lang,
                        raw: String::new(),
                    });
                }
                Tag::List(start) => self.stack.push(Frame::List {
                    start,
                    items: Vec::new(),
                }),
                Tag::Item => self.stack.push(Frame::ListItem {
                    task: None,
                    task_range: None,
                    blocks: Vec::new(),
                    inline_buf: Vec::new(),
                }),
                Tag::BlockQuote(_) => self.stack.push(Frame::BlockQuote(Vec::new())),
                Tag::Table(aligns) => self.stack.push(Frame::Table {
                    alignments: aligns.into_iter().map(MdAlign::from).collect(),
                    headers: Vec::new(),
                    rows: Vec::new(),
                    in_head: false,
                    cur_row: Vec::new(),
                }),
                Tag::TableHead => {
                    if let Some(Frame::Table {
                        in_head, cur_row, ..
                    }) = self.stack.last_mut()
                    {
                        *in_head = true;
                        cur_row.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(Frame::Table { cur_row, .. }) = self.stack.last_mut() {
                        cur_row.clear();
                    }
                }
                Tag::TableCell => self.stack.push(Frame::TableCell(Vec::new())),
                Tag::Strong => self.strong += 1,
                Tag::Emphasis => self.emphasis += 1,
                Tag::Strikethrough => self.strike += 1,
                Tag::Link { dest_url, .. } => self.link = Some(dest_url.to_string()),
                Tag::Image { dest_url, .. } => {
                    let url = dest_url.to_string();
                    if !url.is_empty() && !self.images.contains(&url) {
                        self.images.push(url.clone());
                    }
                    self.stack.push(Frame::Image {
                        url,
                        alt: String::new(),
                    });
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    if let Some(Frame::Heading {
                        level,
                        inlines,
                        line,
                    }) = self.stack.pop()
                    {
                        let plain: String = inlines.iter().map(|i| i.text.as_str()).collect();
                        let slug = heading_slug(&plain);
                        self.emit_block(MdBlock::Heading {
                            level,
                            inlines,
                            slug,
                            line,
                        });
                    }
                }
                TagEnd::Paragraph => {
                    if let Some(Frame::Paragraph(inlines)) = self.stack.pop() {
                        if !inlines.is_empty() {
                            self.emit_block(MdBlock::Paragraph(inlines));
                        }
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some(Frame::CodeBlock { lang, raw }) = self.stack.pop() {
                        let lines = highlight_code(&raw, &lang);
                        self.emit_block(MdBlock::CodeBlock { lang, raw, lines });
                    }
                }
                TagEnd::List(_) => {
                    if let Some(Frame::List { start, items }) = self.stack.pop() {
                        self.emit_block(MdBlock::List { start, items });
                    }
                }
                TagEnd::Item => {
                    if let Some(Frame::ListItem {
                        task,
                        task_range,
                        mut blocks,
                        inline_buf,
                    }) = self.stack.pop()
                    {
                        if !inline_buf.is_empty() {
                            blocks.push(MdBlock::Paragraph(inline_buf));
                        }
                        if let Some(Frame::List { items, .. }) = self.stack.last_mut() {
                            items.push(MdListItem {
                                task,
                                task_range,
                                blocks,
                            });
                        }
                    }
                }
                TagEnd::BlockQuote(_) => {
                    if let Some(Frame::BlockQuote(blocks)) = self.stack.pop() {
                        self.emit_block(MdBlock::BlockQuote(blocks));
                    }
                }
                TagEnd::TableCell => {
                    if let Some(Frame::TableCell(inlines)) = self.stack.pop() {
                        if let Some(Frame::Table {
                            in_head,
                            headers,
                            cur_row,
                            ..
                        }) = self.stack.last_mut()
                        {
                            if *in_head {
                                headers.push(inlines);
                            } else {
                                cur_row.push(inlines);
                            }
                        }
                    }
                }
                TagEnd::TableHead => {
                    if let Some(Frame::Table { in_head, .. }) = self.stack.last_mut() {
                        *in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(Frame::Table { rows, cur_row, .. }) = self.stack.last_mut() {
                        if !cur_row.is_empty() {
                            rows.push(std::mem::take(cur_row));
                        }
                    }
                }
                TagEnd::Table => {
                    if let Some(Frame::Table {
                        alignments,
                        headers,
                        rows,
                        ..
                    }) = self.stack.pop()
                    {
                        self.emit_block(MdBlock::Table {
                            alignments,
                            headers,
                            rows,
                        });
                    }
                }
                TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
                TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
                TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
                TagEnd::Link => self.link = None,
                TagEnd::Image => {
                    if let Some(Frame::Image { url, alt }) = self.stack.pop() {
                        let sole_in_para = matches!(
                            self.stack.last(),
                            Some(Frame::Paragraph(v)) if v.is_empty()
                        );
                        if sole_in_para {
                            let para = self.stack.pop();
                            self.emit_block(MdBlock::Image { url, alt });
                            if let Some(p) = para {
                                self.stack.push(p);
                            }
                        } else {
                            let label = if alt.is_empty() {
                                format!("[image: {url}]")
                            } else {
                                format!("[{alt}]")
                            };
                            let run = self.make_inline(label, false);
                            self.emit_inline(run);
                        }
                    }
                }
                _ => {}
            },
            Event::Text(s) => {
                let run = self.make_inline(s.to_string(), false);
                self.emit_inline(run);
            }
            Event::Code(s) => {
                let run = self.make_inline(s.to_string(), true);
                self.emit_inline(run);
            }
            Event::SoftBreak => {
                let run = self.make_inline(" ".to_string(), false);
                self.emit_inline(run);
            }
            Event::HardBreak => {
                let run = self.make_inline("\n".to_string(), false);
                self.emit_inline(run);
            }
            Event::Rule => self.emit_block(MdBlock::Rule),
            Event::TaskListMarker(done) => {
                if let Some(Frame::ListItem {
                    task, task_range, ..
                }) = self.stack.last_mut()
                {
                    *task = Some(done);
                    *task_range = Some(range);
                }
            }
            Event::Html(s) | Event::InlineHtml(s) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    let run = self.make_inline(trimmed.to_string(), true);
                    self.emit_inline(run);
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> MdDoc {
        let blocks = match self.stack.drain(..).next() {
            Some(Frame::Root(b)) => b,
            _ => Vec::new(),
        };
        MdDoc {
            blocks,
            block_lines: self.block_lines,
            total_lines: self.line_starts.len().max(1),
            images: self.images,
        }
    }
}

/// Renders a pre-parsed [`MdDoc`] as a scrollable full-document preview (with optional
/// interactive task toggles, copy-code buttons, and resolved images).
pub fn view_markdown<'a, M, FLink, FImg, FCopy, FTask>(
    doc: &MdDoc,
    on_link: FLink,
    image_for: FImg,
    on_copy_code: FCopy,
    on_toggle_task: Option<FTask>,
    scroll_id: Option<iced::widget::Id>,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
    FImg: Fn(&str) -> Option<iced::widget::image::Handle>,
    FCopy: Fn(String) -> M,
    FTask: Fn(Range<usize>) -> M,
{
    if doc.blocks.is_empty() {
        return container(t("Empty Markdown document", T_META, FG_3))
            .padding(SP4)
            .width(Length::Fill)
            .into();
    }
    let ctx = RenderCtx {
        on_link,
        image_for: &image_for,
        on_copy_code: Some(&on_copy_code),
        on_toggle_task: on_toggle_task.as_ref(),
        compact: false,
        _marker: std::marker::PhantomData,
    };
    let body = render_blocks(&doc.blocks, &ctx, SP3);
    let mut sc = scrollable(
        container(body)
            .padding([SP4, SP4 + SP2])
            .width(Length::Fill)
            .max_width(880.0),
    )
    .width(Length::Fill)
    .height(Length::Fill);
    if let Some(id) = scroll_id {
        sc = sc.id(id);
    }
    sc.into()
}

/// Renders a pre-parsed [`MdDoc`] inline without an outer `scrollable` (for embedding inside
/// feed turns or cards). Borrows `doc` only during widget construction, so it works behind locks.
pub fn view_markdown_blocks<'a, M, FLink>(doc: &MdDoc, on_link: FLink) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
{
    let no_img = |_: &str| None;
    let no_copy: Option<&fn(String) -> M> = None;
    let no_task: Option<&fn(Range<usize>) -> M> = None;
    let ctx = RenderCtx {
        on_link,
        image_for: &no_img,
        on_copy_code: no_copy,
        on_toggle_task: no_task,
        compact: true,
        _marker: std::marker::PhantomData,
    };
    render_blocks(&doc.blocks, &ctx, SP2)
}

struct RenderCtx<'c, M, FLink, FImg, FCopy, FTask> {
    on_link: FLink,
    image_for: &'c FImg,
    on_copy_code: Option<&'c FCopy>,
    on_toggle_task: Option<&'c FTask>,
    compact: bool,
    _marker: std::marker::PhantomData<M>,
}

fn render_blocks<'a, 'c, M, FLink, FImg, FCopy, FTask>(
    blocks: &[MdBlock],
    ctx: &RenderCtx<'c, M, FLink, FImg, FCopy, FTask>,
    spacing: f32,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
    FImg: Fn(&str) -> Option<iced::widget::image::Handle>,
    FCopy: Fn(String) -> M,
    FTask: Fn(Range<usize>) -> M,
{
    Column::with_children(blocks.iter().map(|b| render_block(b, ctx)))
        .spacing(spacing)
        .width(Length::Fill)
        .into()
}

fn render_inlines<'a, M, FLink>(
    inlines: &[MdInline],
    size: f32,
    base_color: Color,
    heading: bool,
    on_link: FLink,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
{
    let spans: Vec<Span<'static, String>> = inlines
        .iter()
        .map(|r| {
            let font: Font = if r.code {
                if r.strong || heading {
                    MONO_SEMI
                } else {
                    MONO
                }
            } else if r.strong || heading {
                SANS_SEMI
            } else if r.emphasis {
                theme::ITALIC
            } else {
                SANS
            };
            let color = if r.link.is_some() {
                MD_LINK
            } else if r.code {
                FG
            } else {
                base_color
            };
            let mut sp = Span::new(r.text.clone()).font(font).color(color);
            if r.code {
                sp = sp
                    .background(RAISED)
                    .padding(Padding::from([1.0, 4.0]))
                    .border(iced::border::rounded(R_S));
            }
            if r.strike {
                sp = sp.strikethrough(true);
            }
            if let Some(url) = &r.link {
                sp = sp.link(url.clone()).underline(true);
            }
            sp
        })
        .collect();

    rich_text(spans)
        .size(size)
        .color(base_color)
        .wrapping(Wrapping::Word)
        .on_link_click(on_link)
        .into()
}

fn render_block<'a, 'c, M, FLink, FImg, FCopy, FTask>(
    block: &MdBlock,
    ctx: &RenderCtx<'c, M, FLink, FImg, FCopy, FTask>,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
    FImg: Fn(&str) -> Option<iced::widget::image::Handle>,
    FCopy: Fn(String) -> M,
    FTask: Fn(Range<usize>) -> M,
{
    match block {
        MdBlock::Heading { level, inlines, .. } => {
            let size = if ctx.compact {
                match level {
                    1 => T_PAGE,
                    2 => T_HEAD,
                    _ => T_TITLE,
                }
            } else {
                match level {
                    1 => T_PAGE + 4.0,
                    2 => T_PAGE,
                    3 => T_HEAD,
                    4 => T_TITLE,
                    _ => T_BODY,
                }
            };
            let color = if *level <= 4 { FG } else { FG_2 };
            let text_el = render_inlines(inlines, size, color, true, ctx.on_link);
            if !ctx.compact && *level <= 2 {
                Column::new()
                    .spacing(SP1)
                    .push(text_el)
                    .push(hline())
                    .width(Length::Fill)
                    .into()
            } else {
                text_el
            }
        }
        MdBlock::Paragraph(inlines) => render_inlines(inlines, T_BODY, FG, false, ctx.on_link),
        MdBlock::CodeBlock { lang, raw, lines } => {
            let code_rows = Column::with_children(lines.iter().map(|line| {
                let spans: Vec<Span<'static, ()>> = line
                    .iter()
                    .map(|(txt, col)| Span::new(txt.clone()).font(MONO).color(*col))
                    .collect();
                rich_text(spans)
                    .size(T_META)
                    .color(FG)
                    .wrapping(Wrapping::None)
                    .into()
            }))
            .spacing(1.0)
            .padding(if ctx.compact {
                Padding::from(SP2)
            } else {
                Padding::from([SP2, SP3])
            });

            let code_scroll = scrollable(code_rows).direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(4).scroller_width(4),
            ));

            if let Some(on_copy) = ctx.on_copy_code {
                let lang_label = if lang.trim().is_empty() {
                    "text".to_string()
                } else {
                    lang.split_whitespace().next().unwrap_or("text").to_string()
                };
                let header = container(
                    row![
                        t(lang_label, T_CAP, FG_3).font(MONO),
                        space::horizontal(),
                        icon_btn_s(ICON_COPY, Kind::Quiet, on_copy(raw.clone())),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding([SP1, SP2])
                .width(Length::Fill);

                container(
                    Column::new()
                        .push(header)
                        .push(hline())
                        .push(code_scroll)
                        .width(Length::Fill),
                )
                .width(Length::Fill)
                .style(|_| surface(RAISED, LINE, R_M))
                .into()
            } else {
                container(code_scroll)
                    .width(Length::Fill)
                    .style(|_| surface(RAISED, LINE, R_S))
                    .into()
            }
        }
        MdBlock::List { start, items } => {
            Column::with_children(items.iter().enumerate().map(|(idx, item)| {
                let marker: Element<'a, M> = match (item.task, &item.task_range, ctx.on_toggle_task)
                {
                    (Some(done), Some(range), Some(on_toggle)) => {
                        let glyph = if done { "[x]" } else { "[ ]" };
                        let col = if done { POS } else { FG_3 };
                        button(t(glyph, T_META, col).font(MONO))
                            .padding([0.0, 2.0])
                            .style(|_, st| button::Style {
                                background: Some(
                                    if matches!(
                                        st,
                                        button::Status::Hovered | button::Status::Pressed
                                    ) {
                                        HOVER
                                    } else {
                                        Color::TRANSPARENT
                                    }
                                    .into(),
                                ),
                                border: edge(Color::TRANSPARENT, R_S),
                                ..Default::default()
                            })
                            .on_press(on_toggle(range.clone()))
                            .into()
                    }
                    (Some(true), _, _) => container(t("[x]", T_META, POS).font(MONO))
                        .width(Length::Fixed(26.0))
                        .into(),
                    (Some(false), _, _) => container(t("[ ]", T_META, FG_3).font(MONO))
                        .width(Length::Fixed(26.0))
                        .into(),
                    (None, _, _) => {
                        let s = match start {
                            Some(n) => format!("{}.", n + idx as u64),
                            None => "•".to_string(),
                        };
                        container(t(s, T_BODY, FG_3))
                            .width(Length::Fixed(20.0))
                            .into()
                    }
                };
                row![marker, render_blocks(&item.blocks, ctx, SP1)]
                    .spacing(SP2)
                    .width(Length::Fill)
                    .into()
            }))
            .spacing(SP1)
            .padding(Padding {
                left: if ctx.compact { 0.0 } else { SP2 },
                ..Padding::ZERO
            })
            .width(Length::Fill)
            .into()
        }
        MdBlock::BlockQuote(inner) => container(
            row![rule::vertical(2), render_blocks(inner, ctx, SP2)]
                .spacing(SP3)
                .height(Length::Shrink),
        )
        .padding([SP1, SP2])
        .width(Length::Fill)
        .into(),
        MdBlock::Rule => container(space())
            .height(1)
            .width(Length::Fill)
            .style(|_| surface(LINE_2, LINE_2, 0.0))
            .into(),
        MdBlock::Table {
            alignments,
            headers,
            rows,
        } => render_table(alignments, headers, rows, ctx.on_link),
        MdBlock::Image { url, alt } => {
            if let Some(handle) = (ctx.image_for)(url) {
                let mut col = Column::new()
                    .spacing(SP1)
                    .push(iced::widget::image(handle).width(Length::Shrink));
                if !alt.is_empty() {
                    col = col.push(t(alt.clone(), T_CAP, FG_3));
                }
                container(col)
                    .padding(SP2)
                    .style(|_| surface(RAISED, LINE, R_M))
                    .into()
            } else {
                let label = if alt.is_empty() {
                    format!("Image: {url}")
                } else {
                    format!("{alt} ({url})")
                };
                container(t(label, T_META, FG_3))
                    .padding([SP2, SP3])
                    .style(|_| surface(RAISED, LINE, R_S))
                    .into()
            }
        }
    }
}

fn render_table<'a, M, FLink>(
    alignments: &[MdAlign],
    headers: &[Vec<MdInline>],
    rows: &[Vec<Vec<MdInline>>],
    on_link: FLink,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
{
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(1);

    let cell_align = |idx: usize| match alignments.get(idx).copied().unwrap_or(MdAlign::None) {
        MdAlign::Center => Alignment::Center,
        MdAlign::Right => Alignment::End,
        MdAlign::Left | MdAlign::None => Alignment::Start,
    };

    let mut table_col = Column::new().width(Length::Fill);

    if !headers.is_empty() {
        let mut hrow = Row::new().width(Length::Fill);
        for c in 0..col_count {
            let inlines = headers.get(c).map(Vec::as_slice).unwrap_or(&[]);
            let cell = container(render_inlines(inlines, T_META, FG, true, on_link))
                .padding([SP1 + 2.0, SP2 + 2.0])
                .width(Length::FillPortion(1))
                .align_x(cell_align(c));
            hrow = hrow.push(cell);
        }
        table_col = table_col
            .push(
                container(hrow)
                    .width(Length::Fill)
                    .style(|_| surface(RAISED, LINE, 0.0)),
            )
            .push(hline());
    }

    for (r_idx, r) in rows.iter().enumerate() {
        let mut row_w = Row::new().width(Length::Fill);
        for c in 0..col_count {
            let inlines = r.get(c).map(Vec::as_slice).unwrap_or(&[]);
            let cell = container(render_inlines(inlines, T_META, FG_2, false, on_link))
                .padding([SP1 + 2.0, SP2 + 2.0])
                .width(Length::FillPortion(1))
                .align_x(cell_align(c));
            row_w = row_w.push(cell);
        }
        let bg = if r_idx % 2 == 1 { RAISED } else { CANVAS };
        table_col = table_col.push(
            container(row_w)
                .width(Length::Fill)
                .style(move |_| surface(bg, bg, 0.0)),
        );
        if r_idx + 1 < rows.len() {
            table_col = table_col.push(hline());
        }
    }

    container(table_col)
        .width(Length::Fill)
        .style(|_| surface(CANVAS, LINE_2, R_M))
        .into()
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
}
