//! Pure GFM Markdown parser for the headless feed (`pulldown-cmark`):
//! produces a lightweight, cacheable block/inline AST with real GFM tables, lists, task items,
//! quotes, headings, links, and fenced code blocks.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// One inline text run inside a paragraph, heading, list item, or table cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: Option<String>,
}

/// Column alignment of a GFM table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    Left,
    Center,
    Right,
}

/// One list item (bullet, numbered, or GFM task checkbox).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub task: Option<bool>,
    pub blocks: Vec<MdBlock>,
}

/// A parsed Markdown block cached in `FeedBuf` per assistant text item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
    },
    Paragraph(Vec<InlineSpan>),
    CodeBlock {
        lang: String,
        lines: Vec<String>,
    },
    Table {
        alignments: Vec<TableAlign>,
        headers: Vec<Vec<InlineSpan>>,
        rows: Vec<Vec<Vec<InlineSpan>>>,
    },
    List {
        start: Option<u64>,
        items: Vec<ListItem>,
    },
    Quote(Vec<MdBlock>),
    Rule,
}

/// Parse GFM Markdown into cached [`MdBlock`]s.
pub fn parse(input: &str) -> Vec<MdBlock> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let mut parser = Parser::new_ext(input, opts);
    parse_blocks(&mut parser, None)
}

#[derive(Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    link: Option<String>,
}

fn push_span(spans: &mut Vec<InlineSpan>, text: &str, style: &InlineStyle, code: bool) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.bold == style.bold
            && last.italic == style.italic
            && last.code == code
            && last.strike == style.strike
            && last.link == style.link
        {
            last.text.push_str(text);
            return;
        }
    }
    spans.push(InlineSpan {
        text: text.to_string(),
        bold: style.bold,
        italic: style.italic,
        code,
        strike: style.strike,
        link: style.link.clone(),
    });
}

fn parse_inlines<'a>(parser: &mut Parser<'a>, stop: impl Fn(&TagEnd) -> bool) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut style = InlineStyle::default();
    for ev in parser.by_ref() {
        match ev {
            Event::End(ref tag) if stop(tag) => break,
            Event::Start(Tag::Strong) => style.bold = true,
            Event::End(TagEnd::Strong) => style.bold = false,
            Event::Start(Tag::Emphasis) => style.italic = true,
            Event::End(TagEnd::Emphasis) => style.italic = false,
            Event::Start(Tag::Strikethrough) => style.strike = true,
            Event::End(TagEnd::Strikethrough) => style.strike = false,
            Event::Start(Tag::Link { dest_url, .. }) => {
                style.link = Some(dest_url.into_string());
            }
            Event::End(TagEnd::Link) => style.link = None,
            Event::Text(t) => push_span(&mut spans, &t, &style, false),
            Event::Code(c) => push_span(&mut spans, &c, &style, true),
            Event::SoftBreak => push_span(&mut spans, " ", &style, false),
            Event::HardBreak => push_span(&mut spans, "\n", &style, false),
            Event::Html(h) | Event::InlineHtml(h) => push_span(&mut spans, &h, &style, false),
            _ => {}
        }
    }
    autolink_spans(spans)
}

fn autolink_spans(spans: Vec<InlineSpan>) -> Vec<InlineSpan> {
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        if span.code || span.link.is_some() {
            out.push(span);
            continue;
        }
        split_bare_urls(span, &mut out);
    }
    out
}

fn split_bare_urls(span: InlineSpan, out: &mut Vec<InlineSpan>) {
    let s = span.text.as_str();
    let mut cursor = 0;

    while let Some((start, end)) = find_next_url(s, cursor) {
        if start > cursor {
            out.push(InlineSpan {
                text: s[cursor..start].to_string(),
                link: None,
                ..span.clone()
            });
        }
        let url = &s[start..end];
        out.push(InlineSpan {
            text: url.to_string(),
            link: Some(url.to_string()),
            ..span.clone()
        });
        cursor = end;
    }

    if cursor == 0 {
        out.push(span);
    } else if cursor < s.len() {
        out.push(InlineSpan {
            text: s[cursor..].to_string(),
            link: None,
            ..span
        });
    }
}

fn find_next_url(s: &str, from: usize) -> Option<(usize, usize)> {
    let mut search = from;
    while search < s.len() {
        let rest = &s[search..];
        let rel = match (rest.find("https://"), rest.find("http://")) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        let start = search + rel;
        let scheme_len = if s[start..].starts_with("https://") {
            "https://".len()
        } else {
            "http://".len()
        };

        // Don't match if immediately preceded by an ASCII alphanumeric char.
        if let Some(prev) = s[..start].chars().next_back() {
            if prev.is_ascii_alphanumeric() {
                search = start + scheme_len;
                continue;
            }
        }

        let mut end = s.len();
        for (off, ch) in s[start..].char_indices() {
            if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
                end = start + off;
                break;
            }
        }

        let trimmed = trim_url_trailing(&s[start..end]);
        let trimmed_end = start + trimmed.len();
        if trimmed.len() > scheme_len {
            return Some((start, trimmed_end));
        }
        search = start + scheme_len;
    }
    None
}

fn trim_url_trailing(mut url: &str) -> &str {
    loop {
        let Some(last) = url.chars().next_back() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => url.matches(')').count() > url.matches('(').count(),
            ']' => url.matches(']').count() > url.matches('[').count(),
            '}' => url.matches('}').count() > url.matches('{').count(),
            _ => false,
        };
        if strip {
            url = &url[..url.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    url
}

fn parse_blocks<'a>(parser: &mut Parser<'a>, stop_on: Option<TagEnd>) -> Vec<MdBlock> {
    let mut out = Vec::new();
    let mut loose_inlines: Vec<InlineSpan> = Vec::new();
    let mut style = InlineStyle::default();

    let flush_loose = |loose: &mut Vec<InlineSpan>, out: &mut Vec<MdBlock>| {
        if !loose.is_empty() {
            out.push(MdBlock::Paragraph(autolink_spans(std::mem::take(loose))));
        }
    };

    while let Some(ev) = parser.next() {
        if let Some(ref end) = stop_on {
            if matches!(&ev, Event::End(t) if t == end) {
                break;
            }
        }
        match ev {
            Event::Start(Tag::Heading { level, .. }) => {
                flush_loose(&mut loose_inlines, &mut out);
                let lvl = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                let spans = parse_inlines(parser, |t| matches!(t, TagEnd::Heading(_)));
                out.push(MdBlock::Heading { level: lvl, spans });
            }
            Event::Start(Tag::Paragraph) => {
                flush_loose(&mut loose_inlines, &mut out);
                let spans = parse_inlines(parser, |t| matches!(t, TagEnd::Paragraph));
                if !spans.is_empty() {
                    out.push(MdBlock::Paragraph(spans));
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                flush_loose(&mut loose_inlines, &mut out);
                let lang = match kind {
                    CodeBlockKind::Fenced(l) => {
                        l.split_whitespace().next().unwrap_or_default().to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                let mut raw = String::new();
                for cev in parser.by_ref() {
                    match cev {
                        Event::End(TagEnd::CodeBlock) => break,
                        Event::Text(t) | Event::Code(t) => raw.push_str(&t),
                        _ => {}
                    }
                }
                let raw = raw.strip_suffix('\n').unwrap_or(&raw);
                let lines = if raw.is_empty() {
                    vec![String::new()]
                } else {
                    raw.lines().map(str::to_string).collect()
                };
                out.push(MdBlock::CodeBlock { lang, lines });
            }
            Event::Start(Tag::BlockQuote(_)) => {
                flush_loose(&mut loose_inlines, &mut out);
                let inner = parse_blocks(parser, Some(TagEnd::BlockQuote(None)));
                if !inner.is_empty() {
                    out.push(MdBlock::Quote(inner));
                }
            }
            Event::Start(Tag::List(start)) => {
                flush_loose(&mut loose_inlines, &mut out);
                let items = parse_list(parser);
                if !items.is_empty() {
                    out.push(MdBlock::List { start, items });
                }
            }
            Event::Start(Tag::Table(aligns)) => {
                flush_loose(&mut loose_inlines, &mut out);
                let alignments = aligns
                    .into_iter()
                    .map(|a| match a {
                        Alignment::Center => TableAlign::Center,
                        Alignment::Right => TableAlign::Right,
                        Alignment::Left | Alignment::None => TableAlign::Left,
                    })
                    .collect();
                let (headers, rows) = parse_table(parser);
                out.push(MdBlock::Table {
                    alignments,
                    headers,
                    rows,
                });
            }
            Event::Rule => {
                flush_loose(&mut loose_inlines, &mut out);
                out.push(MdBlock::Rule);
            }
            // Tight list items emit inline events directly without a Paragraph wrapper.
            Event::Start(Tag::Strong) => style.bold = true,
            Event::End(TagEnd::Strong) => style.bold = false,
            Event::Start(Tag::Emphasis) => style.italic = true,
            Event::End(TagEnd::Emphasis) => style.italic = false,
            Event::Start(Tag::Strikethrough) => style.strike = true,
            Event::End(TagEnd::Strikethrough) => style.strike = false,
            Event::Start(Tag::Link { dest_url, .. }) => {
                style.link = Some(dest_url.into_string());
            }
            Event::End(TagEnd::Link) => style.link = None,
            Event::Text(t) => push_span(&mut loose_inlines, &t, &style, false),
            Event::Code(c) => push_span(&mut loose_inlines, &c, &style, true),
            Event::SoftBreak => push_span(&mut loose_inlines, " ", &style, false),
            Event::HardBreak => push_span(&mut loose_inlines, "\n", &style, false),
            Event::End(TagEnd::BlockQuote(_)) if matches!(stop_on, Some(TagEnd::BlockQuote(_))) => {
                break;
            }
            _ => {}
        }
    }
    flush_loose(&mut loose_inlines, &mut out);
    out
}

fn parse_list(parser: &mut Parser<'_>) -> Vec<ListItem> {
    let mut items = Vec::new();
    while let Some(ev) = parser.next() {
        match ev {
            Event::End(TagEnd::List(_)) => break,
            Event::Start(Tag::Item) => {
                let mut task = None;
                let mut blocks = Vec::new();
                let mut loose = Vec::new();
                let mut style = InlineStyle::default();
                while let Some(iev) = parser.next() {
                    match iev {
                        Event::End(TagEnd::Item) => break,
                        Event::TaskListMarker(done) => task = Some(done),
                        Event::Start(Tag::Paragraph) => {
                            if !loose.is_empty() {
                                blocks.push(MdBlock::Paragraph(autolink_spans(std::mem::take(
                                    &mut loose,
                                ))));
                            }
                            let spans = parse_inlines(parser, |t| matches!(t, TagEnd::Paragraph));
                            if !spans.is_empty() {
                                blocks.push(MdBlock::Paragraph(spans));
                            }
                        }
                        Event::Start(Tag::List(start)) => {
                            if !loose.is_empty() {
                                blocks.push(MdBlock::Paragraph(autolink_spans(std::mem::take(
                                    &mut loose,
                                ))));
                            }
                            let sub = parse_list(parser);
                            if !sub.is_empty() {
                                blocks.push(MdBlock::List { start, items: sub });
                            }
                        }
                        Event::Start(Tag::CodeBlock(kind)) => {
                            if !loose.is_empty() {
                                blocks.push(MdBlock::Paragraph(autolink_spans(std::mem::take(
                                    &mut loose,
                                ))));
                            }
                            let lang = match kind {
                                CodeBlockKind::Fenced(l) => {
                                    l.split_whitespace().next().unwrap_or_default().to_string()
                                }
                                CodeBlockKind::Indented => String::new(),
                            };
                            let mut raw = String::new();
                            for cev in parser.by_ref() {
                                match cev {
                                    Event::End(TagEnd::CodeBlock) => break,
                                    Event::Text(t) | Event::Code(t) => raw.push_str(&t),
                                    _ => {}
                                }
                            }
                            let raw = raw.strip_suffix('\n').unwrap_or(&raw);
                            blocks.push(MdBlock::CodeBlock {
                                lang,
                                lines: raw.lines().map(str::to_string).collect(),
                            });
                        }
                        Event::Start(Tag::Strong) => style.bold = true,
                        Event::End(TagEnd::Strong) => style.bold = false,
                        Event::Start(Tag::Emphasis) => style.italic = true,
                        Event::End(TagEnd::Emphasis) => style.italic = false,
                        Event::Start(Tag::Strikethrough) => style.strike = true,
                        Event::End(TagEnd::Strikethrough) => style.strike = false,
                        Event::Start(Tag::Link { dest_url, .. }) => {
                            style.link = Some(dest_url.into_string());
                        }
                        Event::End(TagEnd::Link) => style.link = None,
                        Event::Text(t) => push_span(&mut loose, &t, &style, false),
                        Event::Code(c) => push_span(&mut loose, &c, &style, true),
                        Event::SoftBreak => push_span(&mut loose, " ", &style, false),
                        Event::HardBreak => push_span(&mut loose, "\n", &style, false),
                        _ => {}
                    }
                }
                if !loose.is_empty() {
                    blocks.push(MdBlock::Paragraph(autolink_spans(loose)));
                }
                items.push(ListItem { task, blocks });
            }
            _ => {}
        }
    }
    items
}

type TableParts = (Vec<Vec<InlineSpan>>, Vec<Vec<Vec<InlineSpan>>>);

fn parse_table(parser: &mut Parser<'_>) -> TableParts {
    let mut headers = Vec::new();
    let mut rows = Vec::new();
    let mut in_head = false;
    let mut cur_row: Vec<Vec<InlineSpan>> = Vec::new();

    while let Some(ev) = parser.next() {
        match ev {
            Event::End(TagEnd::Table) => break,
            Event::Start(Tag::TableHead) => {
                in_head = true;
                cur_row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                in_head = false;
                if !cur_row.is_empty() {
                    headers = std::mem::take(&mut cur_row);
                }
            }
            Event::Start(Tag::TableRow) => cur_row.clear(),
            Event::End(TagEnd::TableRow) => {
                if !cur_row.is_empty() {
                    if in_head {
                        headers = std::mem::take(&mut cur_row);
                    } else {
                        rows.push(std::mem::take(&mut cur_row));
                    }
                }
            }
            Event::Start(Tag::TableCell) => {
                let cell = parse_inlines(parser, |t| matches!(t, TagEnd::TableCell));
                cur_row.push(cell);
            }
            _ => {}
        }
    }
    (headers, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_gfm_table_with_inline_code_and_alignment() {
        let md = "Summary:\n\n| File | Lines | Status |\n|:---|---:|:---:|\n| `feed.rs` | 42 | **ok** |\n";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 2);
        let MdBlock::Table {
            alignments,
            headers,
            rows,
        } = &blocks[1]
        else {
            panic!("expected Table block");
        };
        assert_eq!(
            alignments,
            &[TableAlign::Left, TableAlign::Right, TableAlign::Center]
        );
        assert_eq!(headers.len(), 3);
        assert_eq!(headers[0][0].text, "File");
        assert_eq!(rows.len(), 1);
        assert!(rows[0][0][0].code);
        assert_eq!(rows[0][0][0].text, "feed.rs");
        assert!(rows[0][2][0].bold);
        assert_eq!(rows[0][2][0].text, "ok");
    }

    #[test]
    fn parses_task_list_and_fenced_code() {
        let md = "- [x] Done\n- [ ] Todo\n\n```rust\nfn x() {}\n```\n";
        let blocks = parse(md);
        assert!(matches!(
            &blocks[0],
            MdBlock::List { items, .. } if items.len() == 2 && items[0].task == Some(true) && items[1].task == Some(false)
        ));
        assert!(matches!(
            &blocks[1],
            MdBlock::CodeBlock { lang, lines } if lang == "rust" && lines == &["fn x() {}"]
        ));
    }

    #[test]
    fn autolinks_bare_urls_and_trims_surrounding_punctuation() {
        let md = "PR открыт: https://github.com/mikeshukshin/protoagent/pull/696.\n\nSee (https://en.wikipedia.org/wiki/Rust_(programming_language)) and `https://example.com/code`.";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 2);

        let MdBlock::Paragraph(first) = &blocks[0] else {
            panic!("expected Paragraph");
        };
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].text, "PR открыт: ");
        assert_eq!(first[0].link, None);
        assert_eq!(
            first[1].text,
            "https://github.com/mikeshukshin/protoagent/pull/696"
        );
        assert_eq!(
            first[1].link.as_deref(),
            Some("https://github.com/mikeshukshin/protoagent/pull/696")
        );
        assert_eq!(first[2].text, ".");
        assert_eq!(first[2].link, None);

        let MdBlock::Paragraph(second) = &blocks[1] else {
            panic!("expected Paragraph");
        };
        assert!(second.iter().any(|s| {
            s.text == "https://en.wikipedia.org/wiki/Rust_(programming_language)"
                && s.link.as_deref()
                    == Some("https://en.wikipedia.org/wiki/Rust_(programming_language)")
        }));
        assert!(second
            .iter()
            .any(|s| s.code && s.text == "https://example.com/code" && s.link.is_none()));
    }
}
