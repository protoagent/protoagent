//! Syntax, Bash command, and composer (`/command`, `@file`) highlighting for the headless feed.
//!
//! Uses only the B4 syntax tokens in `theme` (`SYN_*`), with zero external grammar crates so
//! highlighting stays deterministic, instant per frame, and harmonious with the dark UI surfaces.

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
            Self::Comment => theme::ITALIC,
            _ => MONO,
        }
    }
}

/// Infer a language tag from a file path extension for syntax-highlighted diffs.
pub(crate) fn lang_from_path(path: &str) -> &'static str {
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => "ts",
        "py" | "pyi" => "python",
        "go" => "go",
        "c" | "h" | "cc" | "cpp" | "hpp" => "c",
        "sh" | "bash" | "zsh" => "bash",
        "json" | "jsonl" => "json",
        "toml" => "toml",
        "yml" | "yaml" => "yaml",
        "sql" => "sql",
        "md" | "markdown" => "md",
        _ => "",
    }
}

/// Convert tokenized code into monospace `rich_text` spans.
pub(crate) fn code_spans(lang: &str, line: &str) -> Vec<Span<'static, ()>> {
    let tokens = match normalize_lang(lang) {
        Lang::Bash => tokenize_bash(line),
        Lang::Json => tokenize_json(line),
        Lang::Toml => tokenize_toml(line),
        Lang::Code(kind) => tokenize_code(line, kind),
        Lang::Plain => return vec![Span::new(line.to_string()).font(MONO).color(FG)],
    };
    tokens
        .into_iter()
        .map(|(r, k)| {
            Span::new(line[r].to_string())
                .font(k.font_mono())
                .color(k.color())
        })
        .collect()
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

/// Highlight `/slash-commands` and `@file` mentions inside a sent user message.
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
        let bg = match kind {
            TokenKind::SlashCmd => SYN_CMD_BG,
            TokenKind::FileMention => SYN_FILE_BG,
            _ => SYN_CMD_BG,
        };
        out.push(
            Span::new(text[r.clone()].to_string())
                .font(MONO_SEMI)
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

/// Find `/command` and `@file/path` spans on a single line (or message).
pub(crate) fn scan_composer_tokens(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if at_boundary && bytes[i] == b'/' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':'))
            {
                i += 1;
            }
            if i > start + 1 {
                out.push((start..i, TokenKind::SlashCmd));
                continue;
            }
        } else if at_boundary && bytes[i] == b'@' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b',' | b';' | b')' | b']')
            {
                i += 1;
            }
            if i > start + 1 {
                out.push((start..i, TokenKind::FileMention));
                continue;
            }
        }
        i += 1;
    }
    out
}

#[derive(Clone, Copy)]
enum CodeDialect {
    Rust,
    Js,
    Python,
    Go,
    C,
    Sql,
}

#[derive(Clone, Copy)]
enum Lang {
    Bash,
    Json,
    Toml,
    Code(CodeDialect),
    Plain,
}

fn normalize_lang(lang: &str) -> Lang {
    match lang.trim().to_ascii_lowercase().as_str() {
        "sh" | "bash" | "zsh" | "shell" | "console" => Lang::Bash,
        "json" | "jsonl" => Lang::Json,
        "toml" | "ini" | "yaml" | "yml" => Lang::Toml,
        "rs" | "rust" => Lang::Code(CodeDialect::Rust),
        "js" | "jsx" | "ts" | "tsx" | "javascript" | "typescript" => Lang::Code(CodeDialect::Js),
        "py" | "python" => Lang::Code(CodeDialect::Python),
        "go" | "golang" => Lang::Code(CodeDialect::Go),
        "c" | "cpp" | "c++" | "cc" | "h" | "hpp" => Lang::Code(CodeDialect::C),
        "sql" => Lang::Code(CodeDialect::Sql),
        _ => Lang::Plain,
    }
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

fn tokenize_json(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n {
        let b = bytes[i];
        if b == b'"' {
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            // Look ahead past spaces for `:` to distinguish keys from values.
            let mut j = i;
            while j < n && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let kind = if j < n && bytes[j] == b':' {
                TokenKind::Type
            } else {
                TokenKind::String
            };
            out.push((start..i, kind));
        } else if b.is_ascii_digit() || (b == b'-' && i + 1 < n && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'+' | b'-'))
            {
                i += 1;
            }
            out.push((start..i, TokenKind::Number));
        } else if b.is_ascii_alphabetic() {
            let start = i;
            while i < n && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let kind = match &line[start..i] {
                "true" | "false" | "null" => TokenKind::Keyword,
                _ => TokenKind::Plain,
            };
            out.push((start..i, kind));
        } else {
            let start = i;
            i += 1;
            while i < n && !matches!(bytes[i], b'"' | b'-') && !bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            out.push((start..i, TokenKind::Operator));
        }
    }
    out
}

fn tokenize_toml(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![(0..line.len(), TokenKind::Comment)];
    }
    if trimmed.starts_with('[') && trimmed.trim_end().ends_with(']') {
        return vec![(0..line.len(), TokenKind::Keyword)];
    }
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut seen_eq = false;
    while i < n {
        let b = bytes[i];
        if b == b'#' {
            out.push((i..n, TokenKind::Comment));
            break;
        }
        if b == b'"' || b == b'\'' {
            let q = b;
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && q == b'"' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push((start..i, TokenKind::String));
        } else if b == b'=' || b == b':' {
            out.push((i..i + 1, TokenKind::Operator));
            seen_eq = true;
            i += 1;
        } else if !seen_eq && (b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
            let start = i;
            while i < n
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-' | b'.'))
            {
                i += 1;
            }
            out.push((start..i, TokenKind::Type));
        } else if seen_eq && b.is_ascii_digit() {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            out.push((start..i, TokenKind::Number));
        } else if seen_eq && b.is_ascii_alphabetic() {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || b == b'_') {
                i += 1;
            }
            let k = match &line[start..i] {
                "true" | "false" => TokenKind::Keyword,
                _ => TokenKind::Plain,
            };
            out.push((start..i, k));
        } else {
            let start = i;
            let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
            out.push((start..i, TokenKind::Plain));
        }
    }
    out
}

fn tokenize_code(line: &str, dialect: CodeDialect) -> Vec<(Range<usize>, TokenKind)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0;

    while i < n {
        let b = bytes[i];
        // Line comments
        let is_comment = match dialect {
            CodeDialect::Python => b == b'#',
            CodeDialect::Sql => b == b'-' && i + 1 < n && bytes[i + 1] == b'-',
            _ => b == b'/' && i + 1 < n && bytes[i + 1] == b'/',
        };
        if is_comment {
            out.push((i..n, TokenKind::Comment));
            break;
        }
        // Rust attribute `#[...]`
        if matches!(dialect, CodeDialect::Rust) && b == b'#' && i + 1 < n && bytes[i + 1] == b'[' {
            let start = i;
            while i < n && bytes[i] != b']' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            out.push((start..i, TokenKind::Type));
            continue;
        }
        // Strings
        if b == b'"' || (b == b'\'' && !matches!(dialect, CodeDialect::Rust)) || b == b'`' {
            let q = b;
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push((start..i, TokenKind::String));
            continue;
        }
        // Numbers
        if b.is_ascii_digit() {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            out.push((start..i, TokenKind::Number));
            continue;
        }
        // Identifiers / keywords / function calls / PascalCase types
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            // Rust macros (`println!`)
            let is_macro = matches!(dialect, CodeDialect::Rust) && i < n && bytes[i] == b'!';
            if is_macro {
                i += 1;
            }
            let word = &line[start..i];
            let next_non_ws = bytes[i..]
                .iter()
                .find(|c| !c.is_ascii_whitespace())
                .copied();
            let kind = if is_macro {
                TokenKind::Function
            } else if is_keyword(word, dialect) {
                TokenKind::Keyword
            } else if next_non_ws == Some(b'(') {
                TokenKind::Function
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                TokenKind::Type
            } else {
                TokenKind::Plain
            };
            out.push((start..i, kind));
            continue;
        }
        // Whitespace or punctuation (UTF-8 safe)
        let start = i;
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
        let kind = if b.is_ascii_punctuation() {
            TokenKind::Operator
        } else {
            TokenKind::Plain
        };
        out.push((start..i, kind));
    }
    out
}

fn is_keyword(word: &str, dialect: CodeDialect) -> bool {
    match dialect {
        CodeDialect::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "use"
                | "mod"
                | "match"
                | "if"
                | "else"
                | "for"
                | "while"
                | "loop"
                | "return"
                | "break"
                | "continue"
                | "const"
                | "static"
                | "type"
                | "where"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "crate"
                | "super"
                | "self"
                | "Self"
                | "true"
                | "false"
                | "in"
                | "as"
        ),
        CodeDialect::Js => matches!(
            word,
            "function"
                | "const"
                | "let"
                | "var"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "import"
                | "export"
                | "from"
                | "default"
                | "async"
                | "await"
                | "class"
                | "extends"
                | "interface"
                | "type"
                | "new"
                | "try"
                | "catch"
                | "throw"
                | "true"
                | "false"
                | "null"
                | "undefined"
                | "switch"
                | "case"
                | "break"
                | "in"
                | "of"
        ),
        CodeDialect::Python => matches!(
            word,
            "def"
                | "class"
                | "return"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "while"
                | "in"
                | "is"
                | "not"
                | "and"
                | "or"
                | "import"
                | "from"
                | "as"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "pass"
                | "break"
                | "continue"
                | "yield"
                | "lambda"
                | "async"
                | "await"
                | "True"
                | "False"
                | "None"
        ),
        CodeDialect::Go => matches!(
            word,
            "func"
                | "var"
                | "const"
                | "type"
                | "struct"
                | "interface"
                | "package"
                | "import"
                | "return"
                | "if"
                | "else"
                | "for"
                | "range"
                | "switch"
                | "case"
                | "default"
                | "defer"
                | "go"
                | "chan"
                | "select"
                | "map"
                | "true"
                | "false"
                | "nil"
        ),
        CodeDialect::C => matches!(
            word,
            "if" | "else"
                | "for"
                | "while"
                | "return"
                | "struct"
                | "enum"
                | "typedef"
                | "const"
                | "static"
                | "void"
                | "int"
                | "char"
                | "bool"
                | "auto"
                | "class"
                | "public"
                | "private"
                | "namespace"
                | "template"
                | "typename"
                | "true"
                | "false"
                | "nullptr"
        ),
        CodeDialect::Sql => matches!(
            word.to_ascii_uppercase().as_str(),
            "SELECT"
                | "FROM"
                | "WHERE"
                | "INSERT"
                | "INTO"
                | "VALUES"
                | "UPDATE"
                | "SET"
                | "DELETE"
                | "CREATE"
                | "TABLE"
                | "INDEX"
                | "JOIN"
                | "LEFT"
                | "RIGHT"
                | "INNER"
                | "ON"
                | "GROUP"
                | "ORDER"
                | "BY"
                | "LIMIT"
                | "AND"
                | "OR"
                | "NOT"
                | "NULL"
                | "AS"
        ),
    }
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
}
