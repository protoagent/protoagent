//! Architecture guard ensuring transcript, activity, extraction, summary, spawn, watchdog,
//! storage, config-dir, preflight, and UI launch/feed/resource/persistence modules route through
//! `AgentBackend` / `AgentKind` / `AgentCaps` / `AgentUiSpec` helpers instead of branching on
//! `AgentKind::*`.

use std::path::{Path, PathBuf};

const VARIANTS: &[&str] = &[
    "AgentKind::Claude",
    "AgentKind::Agy",
    "AgentKind::Codex",
    "AgentKind::Opencode",
    "AgentKind::Acp",
    "AgentKind::Generic",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/core sits two levels below repo root")
        .to_path_buf()
}

/// Replaces Rust comments and string/char literal bodies with spaces, preserving newlines.
fn strip_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;

    while i < n {
        let ch = bytes[i];
        let nxt = bytes.get(i + 1).copied().unwrap_or(0);

        // Line comment: // ... \n
        if ch == b'/' && nxt == b'/' {
            i += 2;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Nested block comment: /* ... */
        if ch == b'/' && nxt == b'*' {
            let mut depth = 1usize;
            i += 2;
            out.push_str("  ");
            while i < n && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                } else {
                    out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
            continue;
        }

        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');

        // Raw string literal: r#"..."#, br#"..."#, cr#"..."#
        let raw_prefix = if !prev_is_ident {
            if ch == b'r' && (nxt == b'"' || nxt == b'#') {
                1
            } else if (ch == b'b' || ch == b'c')
                && nxt == b'r'
                && matches!(bytes.get(i + 2), Some(b'"' | b'#'))
            {
                2
            } else {
                0
            }
        } else {
            0
        };
        if raw_prefix > 0 {
            let mut j = i + raw_prefix;
            let mut hashes = 0usize;
            while j < n && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < n && bytes[j] == b'"' {
                j += 1;
                for _ in i..j {
                    out.push(' ');
                }
                let closing: Vec<u8> = std::iter::once(b'"')
                    .chain(std::iter::repeat_n(b'#', hashes))
                    .collect();
                let mut end = n;
                let mut k = j;
                while k + closing.len() <= n {
                    if &bytes[k..k + closing.len()] == closing.as_slice() {
                        end = k;
                        break;
                    }
                    k += 1;
                }
                for &b in &bytes[j..end] {
                    out.push(if b == b'\n' { '\n' } else { ' ' });
                }
                let tail = if end < n { closing.len() } else { 0 };
                for _ in 0..tail {
                    out.push(' ');
                }
                i = end + tail;
                continue;
            }
        }

        // Normal string literal: "...", b"...", c"..."
        if ch == b'"' || (!prev_is_ident && (ch == b'b' || ch == b'c') && nxt == b'"') {
            let step = if ch == b'"' { 1 } else { 2 };
            for _ in 0..step {
                out.push(' ');
            }
            i += step;
            while i < n {
                let c = bytes[i];
                if c == b'\\' && i + 1 < n {
                    out.push(' ');
                    out.push(if bytes[i + 1] == b'\n' { '\n' } else { ' ' });
                    i += 2;
                    continue;
                }
                if c == b'"' {
                    out.push(' ');
                    i += 1;
                    break;
                }
                out.push(if c == b'\n' { '\n' } else { ' ' });
                i += 1;
            }
            continue;
        }

        // Char / byte literal (skipping lifetimes like 'a)
        if ch == b'\'' || (!prev_is_ident && ch == b'b' && nxt == b'\'') {
            let tick = if ch == b'\'' { i } else { i + 1 };
            if tick + 1 < n && bytes[tick + 1] == b'\\' {
                if let Some(rel) = bytes[tick + 2..].iter().position(|&b| b == b'\'') {
                    let end = tick + 2 + rel;
                    if end - tick <= 12 && !bytes[tick..end].contains(&b'\n') {
                        for _ in i..=end {
                            out.push(' ');
                        }
                        i = end + 1;
                        continue;
                    }
                }
            } else if tick + 2 < n && bytes[tick + 2] == b'\'' && bytes[tick + 1] != b'\n' {
                for _ in i..=(tick + 2) {
                    out.push(' ');
                }
                i = tick + 3;
                continue;
            }
        }

        // Preserve UTF-8 scalar values cleanly when outside comments/literals.
        if let Some(c) = src[i..].chars().next() {
            out.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }

    out
}

/// Given `code[pos] == open`, returns the byte index right after the matching `close`.
fn skip_bracketed(bytes: &[u8], mut pos: usize, open: u8, close: u8) -> usize {
    let mut depth = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == open {
            depth += 1;
        } else if bytes[pos] == close {
            depth -= 1;
            if depth == 0 {
                return pos + 1;
            }
        }
        pos += 1;
    }
    bytes.len()
}

/// Matches a `#[cfg(test)]` attribute (tolerating ASCII whitespace) at byte `pos`.
/// Returns the byte index immediately after `]` if matched.
fn match_cfg_test_attr(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    if bytes.get(i) != Some(&b'#') {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    let end = skip_bracketed(bytes, i, b'[', b']');
    let inner: String = bytes[i + 1..end.saturating_sub(1)]
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .map(char::from)
        .collect();
    (inner == "cfg(test)").then_some(end)
}

/// Blanks out every item/block immediately annotated by `#[cfg(test)]`, keeping newlines.
fn strip_cfg_test_items(code: &str) -> String {
    let bytes = code.as_bytes();
    let n = bytes.len();
    let mut out = bytes.to_vec();
    let mut pos = 0;

    while pos < n {
        if let Some(after_attr) = match_cfg_test_attr(bytes, pos) {
            let mut cur = after_attr;

            // Skip any stacked attributes following #[cfg(test)].
            while cur < n {
                while cur < n && bytes[cur].is_ascii_whitespace() {
                    cur += 1;
                }
                if bytes.get(cur) == Some(&b'#') {
                    let mut j = cur + 1;
                    while j < n && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'[') {
                        cur = skip_bracketed(bytes, j, b'[', b']');
                        continue;
                    }
                }
                break;
            }

            // Skip the annotated item: either up to matching `}` or terminating `;`.
            let mut brace_depth = 0usize;
            let mut paren_depth = 0usize;
            let mut saw_brace = false;
            while cur < n {
                match bytes[cur] {
                    b'(' => paren_depth += 1,
                    b')' if paren_depth > 0 => paren_depth -= 1,
                    b'{' => {
                        brace_depth += 1;
                        saw_brace = true;
                    }
                    b'}' if brace_depth > 0 => {
                        brace_depth -= 1;
                        if saw_brace && brace_depth == 0 {
                            cur += 1;
                            break;
                        }
                    }
                    b';' if brace_depth == 0 && paren_depth == 0 => {
                        cur += 1;
                        break;
                    }
                    _ => {}
                }
                cur += 1;
            }

            for b in &mut out[pos..cur] {
                if *b != b'\n' {
                    *b = b' ';
                }
            }
            pos = cur;
            continue;
        }
        pos += 1;
    }

    String::from_utf8(out).expect("blanking ASCII bytes preserves valid UTF-8")
}

/// Returns non-test, comment- and literal-stripped source lines with 1-based line numbers.
fn non_test_code_lines(src: &str) -> Vec<(usize, String)> {
    let cleaned = strip_cfg_test_items(&strip_comments_and_strings(src));
    cleaned
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| (!line.trim().is_empty()).then_some((idx + 1, line.to_string())))
        .collect()
}

#[test]
fn non_test_code_lines_skips_inline_cfg_test_items_and_keeps_following_code() {
    let src = r##"
#[cfg(test)]
use crate::agent::AgentKind::Claude;

#[cfg(test)]
#[allow(dead_code)]
fn test_helper() {
    // } fake closing brace in comment
    let _s = "}";
    let _r = r#"}}}"#;
    let _c = '}';
    let _ = AgentKind::Claude;
}

#[cfg(test)]
mod inline_tests {
    #[test]
    fn nested() {
        /* /* { } */ } */
        let _ = AgentKind::Agy;
    }
}

pub fn real_fn(kind: AgentKind) -> bool {
    matches!(kind, AgentKind::Codex)
}
"##;

    let lines = non_test_code_lines(src);
    let joined: String = lines
        .iter()
        .map(|(_, l)| l.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!joined.contains("AgentKind::Claude"));
    assert!(!joined.contains("AgentKind::Agy"));
    assert!(
        lines
            .iter()
            .any(|(lineno, l)| *lineno == 25 && l.contains("AgentKind::Codex")),
        "expected AgentKind::Codex on line 25, got: {lines:?}"
    );
}

#[test]
fn guarded_files_do_not_branch_on_agent_kind_variants() {
    let root = repo_root();

    // These modules must not mention any AgentKind variant in non-test code at all.
    for rel in [
        "crates/daemon/src/manager/watchdog.rs",
        "crates/daemon/src/manager/spawn.rs",
        "crates/core/src/storage.rs",
        "crates/core/src/project_config/mod.rs",
        "crates/core/src/project_config/cache.rs",
        "crates/core/src/project_config/scan.rs",
        "crates/core/src/project_config/edit.rs",
        "crates/core/src/activity/mod.rs",
        "crates/core/src/extract/mod.rs",
        "crates/core/src/extract/pty.rs",
        "crates/core/src/extract/transcript.rs",
        "crates/core/src/extract/merge.rs",
        "crates/core/src/summary.rs",
        "crates/core/src/pipeline/preflight.rs",
        "crates/ui/src/views/feed/mod.rs",
        "crates/ui/src/modal/launch.rs",
        "crates/ui/src/views/inspector/resources.rs",
        "crates/ui/src/persist.rs",
    ] {
        let path = root.join(rel);
        let src = std::fs::read_to_string(&path).expect("read guarded source file");
        for (lineno, line) in non_test_code_lines(&src) {
            for variant in VARIANTS {
                assert!(
                    !line.contains(variant),
                    "{rel}:{lineno} references {variant} directly; dispatch through AgentBackend or AgentKind helpers instead:\n  {line}"
                );
            }
        }
    }

    // project.rs keeps the Claude-only `cached_artifacts` wrapper passing `AgentKind::Claude`,
    // but must not match/branch on AgentKind variants for transcript or storage dispatch.
    let project_rel = "crates/core/src/project.rs";
    let project_src = std::fs::read_to_string(root.join(project_rel)).expect("read project.rs");
    for (lineno, line) in non_test_code_lines(&project_src) {
        if line.contains("match ") && line.contains("AgentKind") {
            panic!(
                "{project_rel}:{lineno} matches on AgentKind directly; dispatch through AgentBackend instead:\n  {line}"
            );
        }
        for variant in VARIANTS {
            if line.contains(variant) && (line.contains("=>") || line.contains('|')) {
                panic!(
                    "{project_rel}:{lineno} branches on {variant} directly; dispatch through AgentBackend instead:\n  {line}"
                );
            }
        }
    }
}
