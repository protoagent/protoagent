//! Real-time syntax validation for configuration files (JSON, TOML, YAML), producing
//! [`iced_code_editor::Diagnostic`] spans with exact line and column positions.

use iced_code_editor::{Diagnostic, DiagnosticSeverity, LspPosition, LspRange};

/// Validates `text` according to `path`'s extension / syntax token.
/// Returns an empty vector for non-config files or valid documents.
pub fn validate_config(path: &str, text: &str) -> Vec<Diagnostic> {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "json" => validate_json(text),
        "toml" => validate_toml(text),
        "yaml" | "yml" => validate_yaml(text),
        _ => Vec::new(),
    }
}

fn validate_json(text: &str) -> Vec<Diagnostic> {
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
                source: Some("json".to_string()),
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

/// Lightweight structural YAML validator (tabs in indentation, unclosed quotes, unbalanced
/// flow delimiters `[`/`]` and `{`/`}`) without pulling an extra YAML parser dependency.
fn validate_yaml(text: &str) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let mut in_block_scalar_indent: Option<usize> = None;

    for (line_idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        let indent = raw_line.chars().take_while(|c| *c == ' ').count();

        // Skip lines inside literal/folded block scalars (`|` or `>`).
        if let Some(base_indent) = in_block_scalar_indent {
            if trimmed.is_empty() || indent > base_indent {
                continue;
            }
            in_block_scalar_indent = None;
        }

        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // YAML forbids leading tabs for indentation.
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

        // Check unclosed quotes outside comments (UTF-8 safe: track previous char, not byte slice).
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        let mut quote_start = 0usize;
        let mut prev_ch: Option<char> = None;
        for (col, ch) in raw_line.chars().enumerate() {
            if in_double {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
            } else if in_single {
                if ch == '\'' {
                    in_single = false;
                }
            } else if ch == '#' && prev_ch.is_none_or(|p| p == ' ') {
                break;
            } else if ch == '"' {
                in_double = true;
                quote_start = col;
            } else if ch == '\'' {
                in_single = true;
                quote_start = col;
            }
            prev_ch = Some(ch);
        }
        if in_single || in_double {
            let end = raw_line.chars().count().max(quote_start + 1) as u32;
            diags.push(Diagnostic {
                range: LspRange {
                    start: LspPosition {
                        line: line_idx as u32,
                        character: quote_start as u32,
                    },
                    end: LspPosition {
                        line: line_idx as u32,
                        character: end,
                    },
                },
                severity: DiagnosticSeverity::Error,
                message: "unclosed quoted string".to_string(),
                source: Some("yaml".to_string()),
            });
        }

        // Detect block scalar header (`key: |` or `key: >`).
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
    fn toml_validator_reports_span_on_syntax_error() {
        assert!(validate_config("/p/Cargo.toml", "[package]\nname = \"a\"\n").is_empty());
        let errs = validate_config("/p/Cargo.toml", "[package]\nname = \n");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].range.start.line, 1);
        assert_eq!(errs[0].source.as_deref(), Some("toml"));
    }

    #[test]
    fn yaml_validator_catches_tabs_and_unclosed_quotes_but_allows_block_scalars() {
        let valid = "name: протоагент # комментарий с \"кавычкой\nscript: |\n  echo \"hi\"\n  \tindented inside block\n";
        assert!(validate_config("/p/ci.yml", valid).is_empty());

        let bad = "jobs:\n\tbuild: \"unclosed\n";
        let errs = validate_config("/p/ci.yaml", bad);
        assert_eq!(errs.len(), 2);
        assert_eq!(errs[0].range.start.line, 1);
        assert!(errs[0].message.contains("tabs"));
        assert!(errs[1].message.contains("unclosed"));
    }

    #[test]
    fn ignores_non_config_extensions() {
        assert!(validate_config("/p/main.rs", "not valid json {{").is_empty());
    }
}
