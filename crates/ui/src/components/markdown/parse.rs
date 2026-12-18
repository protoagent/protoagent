//! Markdown source to `MdDoc`: the block builder over `pulldown-cmark` events, line starts,
//! the outline and estimated block heights.

use super::*;

fn next_url_start(text: &str) -> Option<(usize, usize)> {
    match (text.find("http://"), text.find("https://")) {
        (Some(a), Some(b)) => {
            if a <= b {
                Some((a, "http://".len()))
            } else {
                Some((b, "https://".len()))
            }
        }
        (Some(a), None) => Some((a, "http://".len())),
        (None, Some(b)) => Some((b, "https://".len())),
        (None, None) => None,
    }
}

pub(super) fn estimate_block_height(block: &MdBlock) -> f32 {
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

pub(super) fn collect_outline(blocks: &[MdBlock], out: &mut Vec<MdHeading>) {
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

pub(super) fn build_line_starts(src: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, b) in src.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

#[derive(Debug)]
pub(super) enum Frame {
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

pub(super) struct Builder {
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
    pub(super) fn new(line_starts: Vec<usize>) -> Self {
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

    pub(super) fn push(&mut self, ev: Event<'_>, range: Range<usize>) {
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
                if self.link.is_some() {
                    let run = self.make_inline(s.to_string(), false);
                    self.emit_inline(run);
                } else {
                    self.emit_text_with_autolinks(&s);
                }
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

    fn emit_text_with_autolinks(&mut self, text: &str) {
        let mut rest = text;
        while let Some((pos, scheme_len)) = next_url_start(rest) {
            if pos > 0 {
                let run = self.make_inline(rest[..pos].to_string(), false);
                self.emit_inline(run);
            }
            let after = &rest[pos..];
            let end = after
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                .unwrap_or(after.len());
            let mut url = &after[..end];
            while let Some(last) = url.chars().last() {
                let trim = match last {
                    '.' | ',' | ';' | ':' | '!' | '?' | '}' => true,
                    ')' => url.matches(')').count() > url.matches('(').count(),
                    ']' => url.matches(']').count() > url.matches('[').count(),
                    _ => false,
                };
                if trim {
                    url = &url[..url.len() - last.len_utf8()];
                } else {
                    break;
                }
            }
            if url.len() > scheme_len {
                let mut run = self.make_inline(url.to_string(), false);
                run.link = Some(url.to_string());
                self.emit_inline(run);
                rest = &after[url.len()..];
            } else {
                let run = self.make_inline(after[..end].to_string(), false);
                self.emit_inline(run);
                rest = &after[end..];
            }
        }
        if !rest.is_empty() {
            let run = self.make_inline(rest.to_string(), false);
            self.emit_inline(run);
        }
    }

    pub(super) fn finish(mut self) -> MdDoc {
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
