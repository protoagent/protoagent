//! Syntax, Bash command, and composer (`/command`, `@file`) highlighting for the headless feed.
//!
//! Fenced code blocks and file diffs share the app's `syntect` + `two-face` engine (150+ languages),
//! while Bash command headers and composer `/command` / `@file` tokens use the B4 `SYN_*` palette.

use crate::theme::{
    self, FG, MONO, MONO_SEMI, R_S, SANS, SYN_CMD_BG, SYN_COMMENT, SYN_FILE_BG, SYN_FN, SYN_KW,
    SYN_NUM, SYN_OP, SYN_STR, SYN_TYPE,
};
use iced::advanced::text::highlighter::{self, Highlighter};
use iced::widget::text::Span;
use iced::{Border, Color, Font, Padding};
use std::ops::Range;

/// Semantic token kind for syntax and command highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Plain,
    Keyword,
    Function,
    String,
    Number,
    Type,
    Comment,
    Operator,
    SlashCmd,
    FileMention,
}

impl TokenKind {
    pub(crate) fn color(self) -> Color
    where
        Self: Sized,
    {
        match self {
            Self::Plain => FG,
            Self::Keyword | Self::SlashCmd => SYN_KW,
            Self::Function | Self::FileMention => SYN_FN,
            Self::String => SYN_STR,
            Self::Number => SYN_NUM,
            Self::Type => SYN_TYPE,
            Self::Comment => SYN_COMMENT,
            Self::Operator => SYN_OP,
        }
    }

    fn font_mono(self) -> Font {
        match self {
            Self::Keyword | Self::SlashCmd => MONO_SEMI,
            Self::Comment => theme::MONO_ITALIC,
            _ => MONO,
        }
    }
}

/// Infer a `syntect` / `two-face` syntax token from a file path for syntax-highlighted diffs.
pub(crate) fn lang_from_path(path: &str) -> &'static str {
    protoagent_ui_lib::components::markdown::lang_from_path(path)
}

fn is_shell_lang(lang: &str) -> bool {
    matches!(
        lang.trim().to_ascii_lowercase().as_str(),
        "sh" | "bash" | "zsh" | "shell" | "console"
    )
}

/// Highlight a multi-line fenced code block with cross-line `syntect` + `two-face` state.
pub(crate) fn code_block_spans(lang: &str, lines: &[String]) -> Vec<Vec<Span<'static, ()>>> {
    if is_shell_lang(lang) {
        return lines.iter().map(|l| bash_spans(l)).collect();
    }
    protoagent_ui_lib::components::markdown::code_block_spans(lang, lines)
}

/// Highlight a slice of borrowed lines with one shared `syntect` state (or the Bash tokenizer
/// for shell languages).
pub(crate) fn code_lines_spans(lang: &str, lines: &[&str]) -> Vec<Vec<Span<'static, ()>>> {
    if is_shell_lang(lang) {
        return lines.iter().map(|l| bash_spans(l)).collect();
    }
    protoagent_ui_lib::components::markdown::highlight_lines_spans(lang, lines.iter().copied())
}

/// Highlight a Bash command string into monospace `rich_text` spans.
pub(crate) fn bash_spans(cmd: &str) -> Vec<Span<'static, ()>> {
    tokenize_bash(cmd)
        .into_iter()
        .map(|(r, k)| {
            Span::new(cmd[r].to_string())
                .font(k.font_mono())
                .color(k.color())
        })
        .collect()
}

/// Highlight `/slash-commands`, `@file` mentions, and filesystem paths inside a sent user message.
pub(crate) fn user_message_spans(text: &str) -> Vec<Span<'static, ()>> {
    let ranges = scan_composer_tokens(text);
    if ranges.is_empty() {
        return vec![Span::new(text.to_string()).font(SANS).color(FG)];
    }
    let mut out = Vec::new();
    let mut pos = 0;
    for (r, kind) in ranges {
        if r.start > pos {
            out.push(
                Span::new(text[pos..r.start].to_string())
                    .font(SANS)
                    .color(FG),
            );
        }
        let (bg, font) = match kind {
            TokenKind::SlashCmd => (SYN_CMD_BG, MONO_SEMI),
            TokenKind::FileMention => (SYN_FILE_BG, MONO),
            _ => (SYN_CMD_BG, MONO_SEMI),
        };
        out.push(
            Span::new(text[r.clone()].to_string())
                .font(font)
                .color(kind.color())
                .background(bg)
                .border(Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: R_S.into(),
                })
                .padding(Padding::from([0.0, 3.0])),
        );
        pos = r.end;
    }
    if pos < text.len() {
        out.push(Span::new(text[pos..].to_string()).font(SANS).color(FG));
    }
    out
}

/// Live `text_editor` highlighter for the headless composer: highlights `/commands` and `@files`.
#[derive(Debug, Default)]
pub(crate) struct ComposerHighlighter {
    line: usize,
}

impl Highlighter for ComposerHighlighter {
    type Settings = ();
    type Highlight = TokenKind;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, TokenKind)>;

    fn new(_settings: &Self::Settings) -> Self {
        Self { line: 0 }
    }

    fn update(&mut self, _new_settings: &Self::Settings) {}

    fn change_line(&mut self, line: usize) {
        self.line = self.line.min(line);
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        self.line += 1;
        scan_composer_tokens(line).into_iter()
    }

    fn current_line(&self) -> usize {
        self.line
    }
}

pub(crate) fn composer_format(kind: &TokenKind, _theme: &iced::Theme) -> highlighter::Format<Font> {
    match kind {
        TokenKind::SlashCmd => highlighter::Format {
            color: Some(SYN_KW),
            font: Some(MONO_SEMI),
        },
        TokenKind::FileMention => highlighter::Format {
            color: Some(SYN_FN),
            font: Some(MONO),
        },
        _ => highlighter::Format::default(),
    }
}

/// Scan forward from `start` until whitespace or a token delimiter, then trim trailing sentence punctuation.
fn scan_path_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len()
        && !bytes[end].is_ascii_whitespace()
        && !matches!(bytes[end], b',' | b';' | b')' | b']' | b'"' | b'\'' | b'`')
    {
        end += 1;
    }
    while end > start
        && matches!(
            bytes[end - 1],
            b'.' | b',' | b';' | b':' | b')' | b']' | b'?' | b'!'
        )
    {
        end -= 1;
    }
    end
}

/// Find `/command`, `@file/path`, and filesystem path spans on a single line (or message).
pub(crate) fn scan_composer_tokens(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if at_boundary && bytes[i] == b'/' {
            let start = i;
            let end = scan_path_end(bytes, start);
            let rest = &line[start + 1..end];
            if !rest.is_empty() {
                if rest.contains('/') || rest.contains('.') {
                    out.push((start..end, TokenKind::FileMention));
                } else if rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
                {
                    out.push((start..end, TokenKind::SlashCmd));
                }
                i = end;
                continue;
            }
        } else if at_boundary {
            let prefix_len = if line[i..].starts_with("~/") || line[i..].starts_with("./") {
                Some(2)
            } else if line[i..].starts_with("../") {
                Some(3)
            } else {
                None
            };
            if let Some(prefix_len) = prefix_len {
                let start = i;
                let end = scan_path_end(bytes, start);
                if end > start + prefix_len {
                    out.push((start..end, TokenKind::FileMention));
                    i = end;
                    continue;
                }
            } else if bytes[i] == b'@' {
                let start = i;
                let end = scan_path_end(bytes, start);
                if end > start + 1 {
                    out.push((start..end, TokenKind::FileMention));
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Tokenize a shell / Bash command line: commands, flags, strings, env vars, pipes, comments.
pub(crate) fn tokenize_bash(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut expect_cmd = true;

    while i < n {
        let b = bytes[i];
        // Whitespace
        if b.is_ascii_whitespace() {
            let start = i;
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push((start..i, TokenKind::Plain));
            continue;
        }
        // Comment
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            out.push((i..n, TokenKind::Comment));
            break;
        }
        // Quoted strings
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && quote == b'"' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push((start..i, TokenKind::String));
            expect_cmd = false;
            continue;
        }
        // Pipes and command separators
        if matches!(b, b'|' | b'&' | b';' | b'>' | b'<') {
            let start = i;
            if i + 1 < n && bytes[i + 1] == b {
                i += 2;
            } else {
                i += 1;
            }
            out.push((start..i, TokenKind::Operator));
            if matches!(b, b'|' | b'&' | b';') {
                expect_cmd = true;
            }
            continue;
        }
        // Environment variable `$FOO` or `${FOO}`
        if b == b'$' {
            let start = i;
            i += 1;
            if i < n && bytes[i] == b'{' {
                while i < n && bytes[i] != b'}' {
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            } else {
                while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            out.push((start..i, TokenKind::Number));
            expect_cmd = false;
            continue;
        }
        // Regular word (command, flag, env assignment, or argument)
        let start = i;
        while i < n
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'|' | b'&' | b';' | b'>' | b'<')
        {
            i += 1;
        }
        let word = &line[start..i];
        let kind = if expect_cmd && word.contains('=') && !word.starts_with('-') {
            // VAR=val prefix before command
            TokenKind::Type
        } else if expect_cmd {
            expect_cmd = matches!(
                word,
                "sudo" | "env" | "time" | "nohup" | "exec" | "if" | "then" | "do"
            );
            if is_shell_kw(word) {
                TokenKind::Keyword
            } else {
                TokenKind::Function
            }
        } else if word.starts_with('-') {
            TokenKind::Type
        } else if is_shell_kw(word) {
            TokenKind::Keyword
        } else {
            TokenKind::Plain
        };
        out.push((start..i, kind));
    }
    out
}

fn is_shell_kw(w: &str) -> bool {
    matches!(
        w,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "for"
            | "in"
            | "do"
            | "done"
            | "while"
            | "case"
            | "esac"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_slash_commands_and_file_mentions() {
        let s = "/review @crates/ui/src/views/feed.rs and /compact";
        let tokens = scan_composer_tokens(s);
        let parts: Vec<(&str, TokenKind)> = tokens.into_iter().map(|(r, k)| (&s[r], k)).collect();
        assert_eq!(
            parts,
            vec![
                ("/review", TokenKind::SlashCmd),
                ("@crates/ui/src/views/feed.rs", TokenKind::FileMention),
                ("/compact", TokenKind::SlashCmd),
            ]
        );
    }

    #[test]
    fn classifies_paths_as_file_mentions_not_slash_commands() {
        let s = "Read /home/mike/projects/protoagent/.protoagent/runs/3a014c61/task.md.";
        let parts: Vec<(&str, TokenKind)> = scan_composer_tokens(s)
            .into_iter()
            .map(|(r, k)| (&s[r], k))
            .collect();
        assert_eq!(
            parts,
            vec![(
                "/home/mike/projects/protoagent/.protoagent/runs/3a014c61/task.md",
                TokenKind::FileMention
            )]
        );

        let slash = "/rust-engineer /review /compact. /plugin:cmd";
        let slash_parts: Vec<(&str, TokenKind)> = scan_composer_tokens(slash)
            .into_iter()
            .map(|(r, k)| (&slash[r], k))
            .collect();
        assert_eq!(
            slash_parts,
            vec![
                ("/rust-engineer", TokenKind::SlashCmd),
                ("/review", TokenKind::SlashCmd),
                ("/compact", TokenKind::SlashCmd),
                ("/plugin:cmd", TokenKind::SlashCmd),
            ]
        );

        let rel = "Check ~/projects/app, ./scripts/run.sh and ../Cargo.toml.";
        let rel_parts: Vec<(&str, TokenKind)> = scan_composer_tokens(rel)
            .into_iter()
            .map(|(r, k)| (&rel[r], k))
            .collect();
        assert_eq!(
            rel_parts,
            vec![
                ("~/projects/app", TokenKind::FileMention),
                ("./scripts/run.sh", TokenKind::FileMention),
                ("../Cargo.toml", TokenKind::FileMention),
            ]
        );

        let mixed = "Work as /rust-engineer and read /home/mike/projects/protoagent/.protoagent/runs/3a014c61/task.md. Also check and/or and /.env and `/tmp/out.txt`.";
        let mixed_parts: Vec<(&str, TokenKind)> = scan_composer_tokens(mixed)
            .into_iter()
            .map(|(r, k)| (&mixed[r], k))
            .collect();
        assert_eq!(
            mixed_parts,
            vec![
                ("/rust-engineer", TokenKind::SlashCmd),
                (
                    "/home/mike/projects/protoagent/.protoagent/runs/3a014c61/task.md",
                    TokenKind::FileMention
                ),
                ("/.env", TokenKind::FileMention),
            ]
        );

        // Prose with slashes like `and/or` is not highlighted.
        assert!(scan_composer_tokens("Choose either and/or both.").is_empty());
    }

    #[test]
    fn highlights_bash_command_flags_and_pipes() {
        let cmd = "cargo test -p protoagent-ui --nocapture | head -n 20";
        let tokens: Vec<(&str, TokenKind)> = tokenize_bash(cmd)
            .into_iter()
            .filter(|(r, _)| !cmd[r.clone()].trim().is_empty())
            .map(|(r, k)| (&cmd[r], k))
            .collect();
        assert_eq!(tokens[0], ("cargo", TokenKind::Function));
        assert_eq!(tokens[2], ("-p", TokenKind::Type));
        assert_eq!(tokens[4], ("--nocapture", TokenKind::Type));
        assert_eq!(tokens[5], ("|", TokenKind::Operator));
        assert_eq!(tokens[6], ("head", TokenKind::Function));
    }

    #[test]
    fn highlights_code_blocks_with_two_face_and_maps_paths() {
        assert_eq!(lang_from_path("/work/Dockerfile"), "dockerfile");
        assert_eq!(lang_from_path("/work/Cargo.toml"), "toml");
        assert_eq!(lang_from_path("/work/src/main.rs"), "rs");
        let lines = vec![
            "pub fn greet(name: &str) -> String {".to_string(),
            "    format!(\"hi {name}\")".to_string(),
            "}".to_string(),
        ];
        let rows = code_block_spans("rust", &lines);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].len() > 2);
    }
}
