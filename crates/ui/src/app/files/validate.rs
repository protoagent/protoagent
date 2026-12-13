//! Real-time syntax validation and formatting for configuration files (JSON, JSONC, TOML, YAML),
//! producing [`iced_code_editor::Diagnostic`] spans with exact line and column positions.

use iced_code_editor::{Diagnostic, DiagnosticSeverity, LspPosition, LspRange};

/// Whether `path` supports built-in document formatting (`Shift+Alt+F`).
pub fn can_format_config(path: &str) -> bool {
    let ext = ext_lower(path);
    (ext == "json" && !is_jsonc_path(path)) || ext == "toml"
}

/// Formats a JSON or TOML configuration document.
/// Returns `None` when `path` is not a formattable config type.
pub fn format_config(path: &str, text: &str) -> Option<Result<String, String>> {
    let ext = ext_lower(path);
    if ext == "json" && !is_jsonc_path(path) {
        if text.trim().is_empty() {
            return Some(Ok(String::new()));
        }
        return Some(
            // checked by serde, re-indented token by token: keys keep their order
            serde_json::from_str::<serde::de::IgnoredAny>(text)
                .map(|_| pretty_json(text))
                .map_err(|e| e.to_string()),
        );
    }
    if ext == "toml" {
        return Some(
            text.parse::<toml_edit::DocumentMut>()
                .map(|mut doc| {
                    format_toml_table(doc.as_table_mut());
                    let mut out = trim_toml_lines(&doc.to_string());
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out
                })
                .map_err(|e| e.message().to_string()),
        );
    }
    None
}

/// Valid JSON `text` pretty-printed like `serde_json::to_string_pretty` (two spaces,
/// `"key": value`, empty `{}` / `[]`), with keys in their original order.
fn pretty_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut depth = 0usize;
    let mut chars = text.chars().peekable();
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push('"');
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                out.push(c);
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                if matches!(chars.peek(), Some('}' | ']')) {
                    out.extend(chars.next());
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(',');
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    out.push('\n');
    out
}

/// Trailing whitespace trimmed from each line of a TOML document, except on lines that start
/// or end inside a multi-line string (`"""` or `'''`), whose text is the value.
fn trim_toml_lines(doc: &str) -> String {
    let mut open: Option<&str> = None;
    let mut lines = Vec::new();
    for line in doc.lines() {
        let started_inside = open.is_some();
        let mut rest = line;
        loop {
            if let Some(delim) = open {
                match rest.find(delim) {
                    Some(i) => {
                        rest = &rest[i + 3..];
                        open = None;
                    }
                    None => break,
                }
            } else {
                // the next string or comment outside a multi-line string
                let Some(i) = rest.find(['"', '\'', '#']) else {
                    break;
                };
                let tail = &rest[i..];
                if tail.starts_with('#') {
                    break;
                }
                if tail.starts_with("\"\"\"") || tail.starts_with("'''") {
                    open = Some(&tail[..3]);
                    rest = &tail[3..];
                    continue;
                }
                let quote = &tail[..1];
                let mut end = None;
                let mut esc = false;
                for (j, c) in tail[1..].char_indices() {
                    if esc {
                        esc = false;
                    } else if c == '\\' && quote == "\"" {
                        esc = true;
                    } else if tail[1 + j..].starts_with(quote) {
                        end = Some(j + 2);
                        break;
                    }
                }
                match end {
                    Some(e) => rest = &tail[e..],
                    None => break,
                }
            }
        }
        if started_inside || open.is_some() {
            lines.push(line.to_string());
        } else {
            lines.push(line.trim_end().to_string());
        }
    }
    lines.join("\n")
}

fn format_toml_table(table: &mut toml_edit::Table) {
    table.fmt();
    for (mut key, item) in table.iter_mut() {
        if key
            .leaf_decor()
            .suffix()
            .and_then(|s| s.as_str())
            .is_none_or(|s| s.is_empty())
        {
            key.leaf_decor_mut().set_suffix(" ");
        }
        match item {
            toml_edit::Item::Table(sub) => format_toml_table(sub),
            toml_edit::Item::ArrayOfTables(arr) => {
                for sub in arr.iter_mut() {
                    format_toml_table(sub);
                }
            }
            toml_edit::Item::Value(v) => {
                if v.decor()
                    .prefix()
                    .and_then(|s| s.as_str())
                    .is_none_or(|s| s.is_empty())
                {
                    v.decor_mut().set_prefix(" ");
                }
            }
            toml_edit::Item::None => {}
        }
    }
}

/// Validates `text` according to `path`'s extension / syntax token.
/// Returns an empty vector for non-config files or valid documents.
pub fn validate_config(path: &str, text: &str) -> Vec<Diagnostic> {
    let ext = ext_lower(path);
    match ext.as_str() {
        "jsonc" => validate_jsonc(text),
        "json" if is_jsonc_path(path) => validate_jsonc(text),
        "json" => validate_json(text, "json"),
        "toml" => validate_toml(text),
        "yaml" | "yml" => validate_yaml(text),
        _ => Vec::new(),
    }
}

fn ext_lower(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Common config filenames that allow JSON with comments and trailing commas.
pub fn is_jsonc_path(path: &str) -> bool {
    let p = std::path::Path::new(path);
    if p.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonc"))
    {
        return true;
    }
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        name.as_str(),
        "tsconfig.json" | "jsconfig.json" | "devcontainer.json" | "biome.json"
    ) || name.starts_with("tsconfig.") && name.ends_with(".json")
    {
        return true;
    }
    path.contains("/.vscode/") || path.contains("/.zed/")
}

fn validate_jsonc(text: &str) -> Vec<Diagnostic> {
    let stripped = strip_jsonc_preserving_layout(text);
    validate_json(&stripped, "jsonc")
}

/// Strips `//` and `/* ... */` comments and trailing commas before `]` / `}` while preserving
/// newlines and character columns so `serde_json` error locations map 1:1 back to the original.
fn strip_jsonc_preserving_layout(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    out.push(b' ');
                    out.push(b' ');
                    i += 2;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push(b'\n');
                } else {
                    out.push(b' ');
                }
                i += 1;
            }
            continue;
        }
        out.push(b);
        i += 1;
    }

    // Blank trailing commas before `]` or `}` outside strings.
    let mut in_str = false;
    let mut esc = false;
    for idx in 0..out.len() {
        let b = out[idx];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
            continue;
        }
        if b == b',' {
            let prev_non_ws = out[..idx]
                .iter()
                .rev()
                .copied()
                .find(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'));
            let next_non_ws = out[idx + 1..]
                .iter()
                .copied()
                .find(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'));
            if matches!(next_non_ws, Some(b']' | b'}'))
                && !matches!(prev_non_ws, Some(b':' | b',' | b'[' | b'{'))
            {
                out[idx] = b' ';
            }
        }
    }

    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

fn validate_json(text: &str, source: &str) -> Vec<Diagnostic> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(_) => Vec::new(),
        Err(err) => {
            let line = err.line().saturating_sub(1) as u32;
            let col = err.column().saturating_sub(1) as u32;
            let end_col = line_end_col(text, line as usize).max(col.saturating_add(1));
            vec![Diagnostic {
                range: LspRange {
                    start: LspPosition {
                        line,
                        character: col,
                    },
                    end: LspPosition {
                        line,
                        character: end_col,
                    },
                },
                severity: DiagnosticSeverity::Error,
                message: err.to_string(),
                source: Some(source.to_string()),
            }]
        }
    }
}

fn validate_toml(text: &str) -> Vec<Diagnostic> {
    match toml::from_str::<toml::Value>(text) {
        Ok(_) => Vec::new(),
        Err(err) => {
            let range = match err.span() {
                Some(span) => byte_span_to_lsp_range(text, span.start, span.end),
                None => LspRange {
                    start: LspPosition {
                        line: 0,
                        character: 0,
                    },
                    end: LspPosition {
                        line: 0,
                        character: 1,
                    },
                },
            };
            vec![Diagnostic {
                range,
                severity: DiagnosticSeverity::Error,
                message: err.message().to_string(),
                source: Some("toml".to_string()),
            }]
        }
    }
}

/// Real YAML validation powered by `yaml_rust::YamlLoader` (reporting exact line/column markers),
/// plus an explicit leading-tab indentation check outside literal/folded block scalars.
fn validate_yaml(text: &str) -> Vec<Diagnostic> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    if let Err(err) = yaml_rust::YamlLoader::load_from_str(text) {
        let marker = err.marker();
        let line = marker.line().saturating_sub(1) as u32;
        let col = marker.col() as u32;
        let end_col = line_end_col(text, line as usize).max(col.saturating_add(1));
        return vec![Diagnostic {
            range: LspRange {
                start: LspPosition {
                    line,
                    character: col,
                },
                end: LspPosition {
                    line,
                    character: end_col,
                },
            },
            severity: DiagnosticSeverity::Error,
            message: err.to_string(),
            source: Some("yaml".to_string()),
        }];
    }
    let mut diags = Vec::new();
    let mut in_block_scalar_indent: Option<usize> = None;
    for (line_idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        let indent = raw_line.chars().take_while(|c| *c == ' ').count();
        if let Some(base_indent) = in_block_scalar_indent {
            if trimmed.is_empty() || indent > base_indent {
                continue;
            }
            in_block_scalar_indent = None;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(tab_pos) = raw_line
            .chars()
            .take_while(|c| c.is_whitespace())
            .position(|c| c == '\t')
        {
            diags.push(Diagnostic {
                range: LspRange {
                    start: LspPosition {
                        line: line_idx as u32,
                        character: tab_pos as u32,
                    },
                    end: LspPosition {
                        line: line_idx as u32,
                        character: (tab_pos + 1) as u32,
                    },
                },
                severity: DiagnosticSeverity::Error,
                message: "YAML indentation must use spaces, not tabs".to_string(),
                source: Some("yaml".to_string()),
            });
        }
        let no_comment = trimmed.split(" #").next().unwrap_or(trimmed).trim_end();
        if no_comment.ends_with(": |")
            || no_comment.ends_with(": |-")
            || no_comment.ends_with(": |+")
            || no_comment.ends_with(": >")
            || no_comment.ends_with(": >-")
            || no_comment.ends_with(": >+")
        {
            in_block_scalar_indent = Some(indent);
        }
    }
    diags
}

fn line_end_col(text: &str, line: usize) -> u32 {
    text.lines()
        .nth(line)
        .map_or(1, |l| l.chars().count() as u32)
}

fn byte_span_to_lsp_range(text: &str, start_byte: usize, end_byte: usize) -> LspRange {
    let start = byte_offset_to_pos(text, start_byte);
    let mut end = byte_offset_to_pos(text, end_byte.max(start_byte));
    if end == start {
        end.character = end.character.saturating_add(1);
    }
    LspRange { start, end }
}

fn byte_offset_to_pos(text: &str, byte_off: usize) -> LspPosition {
    let clamped = byte_off.min(text.len());
    let mut line = 0u32;
    let mut col = 0u32;
    for (idx, ch) in text.char_indices() {
        if idx >= clamped {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    LspPosition {
        line,
        character: col,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_validator_reports_exact_line_and_clears_when_valid() {
        assert!(validate_config("/p/settings.json", r#"{"ok": true}"#).is_empty());
        let errs = validate_config("/p/settings.json", "{\n  \"a\": 1,\n  \"b\": \n}");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].severity, DiagnosticSeverity::Error);
        assert_eq!(errs[0].range.start.line, 3);
        assert_eq!(errs[0].source.as_deref(), Some("json"));
    }

    #[test]
    fn jsonc_allows_comments_and_trailing_commas_and_preserves_error_line() {
        let valid = "{\n  // comment\n  /* multi\n     line */\n  \"url\": \"https://a//b\",\n  \"items\": [1, 2,],\n}\n";
        assert!(validate_config("/p/tsconfig.json", valid).is_empty());
        assert!(validate_config("/p/.vscode/settings.json", valid).is_empty());
        assert!(validate_config("/p/config.jsonc", valid).is_empty());

        let broken = "{\n  // ok\n  \"a\": 1,\n  \"b\": ,\n}\n";
        let errs = validate_config("/p/tsconfig.json", broken);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].range.start.line, 3);
        assert_eq!(errs[0].source.as_deref(), Some("jsonc"));
    }

    #[test]
    fn toml_validator_reports_span_on_syntax_error() {
        assert!(validate_config("/p/Cargo.toml", "[package]\nname = \"a\"\n").is_empty());
        let errs = validate_config("/p/Cargo.toml", "[package]\nname = \n");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].range.start.line, 1);
        assert_eq!(errs[0].source.as_deref(), Some("toml"));
    }

    #[test]
    fn yaml_validator_uses_real_parser_for_indentation_tabs_quotes_and_cyrillic() {
        let valid = "name: протоагент # комментарий с \"кавычкой\nscript: |\n  echo \"hi\"\n  \tindented inside block\n";
        assert!(validate_config("/p/ci.yml", valid).is_empty());

        let tab_err = validate_config("/p/ci.yml", "root:\n\tchild: 1\n");
        assert_eq!(tab_err.len(), 1);
        assert_eq!(tab_err[0].source.as_deref(), Some("yaml"));

        let bad_indent = validate_config("/p/ci.yml", "a:\n  b: 2\n c: 3\n");
        assert_eq!(bad_indent.len(), 1);
        assert_eq!(bad_indent[0].source.as_deref(), Some("yaml"));
        assert!(bad_indent[0].range.start.line >= 1);

        let quote_err = validate_config("/p/ci.yaml", "a: \"unterminated\n");
        assert_eq!(quote_err.len(), 1);
    }

    #[test]
    fn format_config_formats_json_and_toml_and_skips_jsonc() {
        assert!(can_format_config("/p/data.json"));
        assert!(can_format_config("/p/Cargo.toml"));
        assert!(!can_format_config("/p/tsconfig.json"));
        assert!(!can_format_config("/p/main.rs"));

        let json_out = format_config("/p/data.json", r#"{"b":2,"a":1}"#)
            .unwrap()
            .unwrap();
        assert_eq!(
            json_out, "{\n  \"b\": 2,\n  \"a\": 1\n}\n",
            "keys keep their order"
        );
        let nested = r#"{"z":{"y":[1, 2,{}],"x":"a:,{\"b"},"e":[ ]}"#;
        let got = format_config("/p/n.json", nested).unwrap().unwrap();
        assert_eq!(
            got,
            "{\n  \"z\": {\n    \"y\": [\n      1,\n      2,\n      {}\n    ],\n    \"x\": \"a:,{\\\"b\"\n  },\n  \"e\": []\n}\n"
        );

        let toml_out = format_config("/p/a.toml", "# keep comment\n[pkg]\nname=\"demo\"   \n")
            .unwrap()
            .unwrap();
        assert!(toml_out.contains("# keep comment"));
        assert!(toml_out.contains("name = \"demo\""));
        assert!(!toml_out.contains("\"demo\" "), "trailing spaces trimmed");
        // inside a multi-line string the spaces are part of the value
        let src = "body = \"\"\"\nhard break  \nnext\"\"\"\nlit = '''\nx  \n'''\n";
        let out = format_config("/p/a.toml", src).unwrap().unwrap();
        let v: toml::Table = out.parse().unwrap();
        assert_eq!(v["body"].as_str(), Some("hard break  \nnext"));
        assert_eq!(v["lit"].as_str(), Some("x  \n"));
    }

    #[test]
    fn ignores_non_config_extensions() {
        assert!(validate_config("/p/main.rs", "{{{").is_empty());
        assert!(validate_config("/p/README.md", "{{{").is_empty());
    }
}
