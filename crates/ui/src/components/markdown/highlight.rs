//! Syntax highlighting of fenced code: one shared `syntect` engine with the `two-face` syntaxes.

use super::*;

pub(super) struct HighlightEngine {
    syntaxes: SyntaxSet,
    theme: Theme,
}

pub(super) fn highlighter() -> &'static HighlightEngine {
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

/// Infers a `syntect` / `two-face` syntax token from a file path.
pub fn lang_from_path(path: &str) -> &'static str {
    crate::files_model::syntax_for_path(path)
}

/// Highlights a single line of code into monospace `rich_text` spans via the shared `syntect` engine.
pub fn code_spans(lang: &str, line: &str) -> Vec<Span<'static, ()>> {
    if lang.trim().is_empty() {
        return vec![Span::new(line.to_string()).font(MONO).color(FG)];
    }
    highlight_code(line, lang)
        .into_iter()
        .next()
        .unwrap_or_else(|| vec![(line.to_string(), FG)])
        .into_iter()
        .map(|(text, color)| Span::new(text).font(MONO).color(color))
        .collect()
}

/// Highlights a multi-line code block with cross-line `syntect` state into `rich_text` spans.
pub fn code_block_spans(lang: &str, lines: &[String]) -> Vec<Vec<Span<'static, ()>>> {
    if lang.trim().is_empty() {
        return lines
            .iter()
            .map(|l| vec![Span::new(l.clone()).font(MONO).color(FG)])
            .collect();
    }
    let joined = lines.join("\n");
    highlight_code(&joined, lang)
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|(text, color)| Span::new(text).font(MONO).color(color))
                .collect()
        })
        .collect()
}
