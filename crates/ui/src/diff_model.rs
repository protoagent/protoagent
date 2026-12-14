//! Pure diff model (no iced): unified line representation, multi-span intra-line word-diff
//! emphasis, Histogram line diffing (`imara-diff`), unified `git diff` / GitHub patch parsing,
//! generated/lockfile detection, and zero-copy split-row pairing.
//!
//! Shared by the headless feed (`views/feed/diff.rs`), the Files editor conflict/git diff overlay
//! (`views/files_editor/body.rs`), Markdown `diff` fences (`components/markdown/render.rs`), and
//! the built-in PR Viewer (`views/pr_viewer/`).

use imara_diff::{Algorithm, Diff, InternedInput};
use std::ops::Range;

/// One line of a unified diff (or a hunk separator header with `sign == '@'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
    /// `' '` context, `'+'` added, `'-'` removed, `'@'` hunk header.
    pub sign: char,
    pub text: String,
    /// Sorted, non-overlapping byte ranges within `text` that changed relative to its paired
    /// `-`/`+` line.
    pub emphasis: Vec<Range<usize>>,
}

/// Display layout for a diff view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffViewMode {
    #[default]
    Unified,
    Split,
}

impl DiffViewMode {
    pub const ALL: [Self; 2] = [Self::Unified, Self::Split];

    pub fn label(self) -> &'static str {
        match self {
            Self::Unified => "Unified",
            Self::Split => "Split",
        }
    }
}

/// One visual row in a side-by-side Split diff, borrowing directly from the source [`DiffLine`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitPair<'a> {
    Hunk(&'a DiffLine),
    Both(&'a DiffLine),
    Side {
        left: Option<&'a DiffLine>,
        right: Option<&'a DiffLine>,
    },
}

/// Counts `(added, removed)` lines in `lines`.
///
/// ```
/// use protoagent_ui_lib::diff_model::{diff_stats, DiffLine};
///
/// let lines = vec![
///     DiffLine { old_no: Some(1), new_no: None, sign: '-', text: "a".into(), emphasis: vec![] },
///     DiffLine { old_no: None, new_no: Some(1), sign: '+', text: "b".into(), emphasis: vec![] },
///     DiffLine { old_no: None, new_no: Some(2), sign: '+', text: "c".into(), emphasis: vec![] },
/// ];
/// assert_eq!(diff_stats(&lines), (2, 1));
/// ```
pub fn diff_stats(lines: &[DiffLine]) -> (usize, usize) {
    let (mut added, mut removed) = (0usize, 0usize);
    for l in lines {
        match l.sign {
            '+' => added += 1,
            '-' => removed += 1,
            _ => {}
        }
    }
    (added, removed)
}

/// Splits a path into `(dir_prefix, file_name)` for high-contrast file headers.
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(idx) => (&path[..=idx], &path[idx + 1..]),
        None => ("", path),
    }
}

/// Returns `true` for lockfiles and common auto-generated artifacts that should start collapsed
/// in PR diffs to reduce review noise.
pub fn is_generated_or_lockfile(path: &str) -> bool {
    let (_, name) = split_path(path);
    matches!(
        name,
        "Cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "uv.lock"
            | "poetry.lock"
            | "Gemfile.lock"
            | "go.sum"
            | "composer.lock"
            | "flake.lock"
    ) || name.ends_with(".pb.go")
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".js.map")
        || name.ends_with(".css.map")
        || name.ends_with(".snap")
}

/// Pairs consecutive `-` and `+` blocks and marks the differing token byte ranges on each paired
/// line using `imara-diff`'s Histogram algorithm.
pub fn mark_word_diffs(lines: &mut [DiffLine]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].sign != '-' {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].sign == '-' {
            i += 1;
        }
        let del_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].sign == '+' {
            i += 1;
        }
        let add_end = i;
        let pairs = (del_end - del_start).min(add_end - add_start).min(64);
        for p in 0..pairs {
            let (old_r, new_r) =
                changed_ranges(&lines[del_start + p].text, &lines[add_start + p].text);
            lines[del_start + p].emphasis = old_r;
            lines[add_start + p].emphasis = new_r;
        }
    }
}

/// Tokenizes a line into `(byte_range, slice)` runs: identifier/word runs, whitespace runs, or
/// single punctuation characters.
fn tokenize_line(s: &str) -> Vec<(Range<usize>, &str)> {
    let mut out = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some(&(start, ch)) = chars.peek() {
        if ch.is_alphanumeric() || ch == '_' {
            chars.next();
            let mut end = start + ch.len_utf8();
            while let Some(&(i, c)) = chars.peek() {
                if c.is_alphanumeric() || c == '_' {
                    end = i + c.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push((start..end, &s[start..end]));
        } else if ch.is_whitespace() {
            chars.next();
            let mut end = start + ch.len_utf8();
            while let Some(&(i, c)) = chars.peek() {
                if c.is_whitespace() {
                    end = i + c.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push((start..end, &s[start..end]));
        } else {
            chars.next();
            let end = start + ch.len_utf8();
            out.push((start..end, &s[start..end]));
        }
    }
    out
}

/// Computes non-overlapping changed byte ranges for two paired lines. Returns empty vectors when
/// the lines share too little context (< 30% shared bytes or < 3 chars) to avoid noisy highlights.
fn changed_ranges(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old == new || old.is_empty() || new.is_empty() || old.len() > 2048 || new.len() > 2048 {
        return (Vec::new(), Vec::new());
    }
    let old_toks = tokenize_line(old);
    let new_toks = tokenize_line(new);
    let old_slices: Vec<&str> = old_toks.iter().map(|(_, t)| *t).collect();
    let new_slices: Vec<&str> = new_toks.iter().map(|(_, t)| *t).collect();

    let mut input = InternedInput::default();
    input.update_before(old_slices.iter().copied());
    input.update_after(new_slices.iter().copied());
    let diff = Diff::compute(Algorithm::Histogram, &input);

    let mut old_ranges: Vec<Range<usize>> = Vec::new();
    let mut new_ranges: Vec<Range<usize>> = Vec::new();
    let mut old_changed_bytes = 0usize;
    let mut new_changed_bytes = 0usize;

    for hunk in diff.hunks() {
        if !hunk.before.is_empty() {
            let start = old_toks[hunk.before.start as usize].0.start;
            let end = old_toks[hunk.before.end as usize - 1].0.end;
            old_changed_bytes += end - start;
            push_merged(&mut old_ranges, start..end);
        }
        if !hunk.after.is_empty() {
            let start = new_toks[hunk.after.start as usize].0.start;
            let end = new_toks[hunk.after.end as usize - 1].0.end;
            new_changed_bytes += end - start;
            push_merged(&mut new_ranges, start..end);
        }
    }

    let old_shared = old.len().saturating_sub(old_changed_bytes);
    let new_shared = new.len().saturating_sub(new_changed_bytes);
    let max_len = old.len().max(new.len());
    if old_shared.min(new_shared) < 3 || (old_shared + new_shared) * 10 < max_len * 6 {
        return (Vec::new(), Vec::new());
    }
    (old_ranges, new_ranges)
}

fn push_merged(out: &mut Vec<Range<usize>>, r: Range<usize>) {
    if let Some(last) = out.last_mut() {
        if last.end >= r.start {
            last.end = last.end.max(r.end);
            return;
        }
    }
    out.push(r);
}

/// Pairs unified diff lines into side-by-side [`SplitPair`] rows without cloning any line text.
pub fn pair_split_rows(lines: &[DiffLine]) -> Vec<SplitPair<'_>> {
    let mut pairs = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        match lines[i].sign {
            '@' => {
                pairs.push(SplitPair::Hunk(&lines[i]));
                i += 1;
            }
            ' ' => {
                pairs.push(SplitPair::Both(&lines[i]));
                i += 1;
            }
            '-' => {
                let d0 = i;
                while i < lines.len() && lines[i].sign == '-' {
                    i += 1;
                }
                let d1 = i;
                let a0 = i;
                while i < lines.len() && lines[i].sign == '+' {
                    i += 1;
                }
                let a1 = i;
                let n = (d1 - d0).max(a1 - a0);
                for k in 0..n {
                    let left = (d0 + k < d1).then(|| &lines[d0 + k]);
                    let right = (a0 + k < a1).then(|| &lines[a0 + k]);
                    pairs.push(SplitPair::Side { left, right });
                }
            }
            '+' => {
                pairs.push(SplitPair::Side {
                    left: None,
                    right: Some(&lines[i]),
                });
                i += 1;
            }
            _ => {
                pairs.push(SplitPair::Both(&lines[i]));
                i += 1;
            }
        }
    }
    pairs
}

/// Computes a unified diff between `old` (e.g. disk copy) and `new` (e.g. editor buffer) using
/// `imara-diff`'s Histogram algorithm, keeping `context` unchanged lines around each changed hunk
/// and marking intra-line word diffs.
pub fn unified_diff_lines(old: &str, new: &str, context: usize) -> Vec<DiffLine> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a == b {
        return Vec::new();
    }

    let mut input = InternedInput::default();
    input.update_before(a.iter().copied());
    input.update_after(b.iter().copied());
    let diff = Diff::compute(Algorithm::Histogram, &input);

    let mut raw: Vec<DiffLine> = Vec::with_capacity(a.len().max(b.len()) + 8);
    let (mut old_i, mut new_i) = (0usize, 0usize);

    for hunk in diff.hunks() {
        let before_start = hunk.before.start as usize;
        let before_end = hunk.before.end as usize;
        let after_start = hunk.after.start as usize;
        let after_end = hunk.after.end as usize;

        while old_i < before_start && new_i < after_start {
            raw.push(DiffLine {
                old_no: Some(old_i + 1),
                new_no: Some(new_i + 1),
                sign: ' ',
                text: a[old_i].to_string(),
                emphasis: Vec::new(),
            });
            old_i += 1;
            new_i += 1;
        }
        for (idx, line) in a.iter().enumerate().take(before_end).skip(before_start) {
            raw.push(DiffLine {
                old_no: Some(idx + 1),
                new_no: None,
                sign: '-',
                text: (*line).to_string(),
                emphasis: Vec::new(),
            });
        }
        for (idx, line) in b.iter().enumerate().take(after_end).skip(after_start) {
            raw.push(DiffLine {
                old_no: None,
                new_no: Some(idx + 1),
                sign: '+',
                text: (*line).to_string(),
                emphasis: Vec::new(),
            });
        }
        old_i = before_end;
        new_i = after_end;
    }

    while old_i < a.len() && new_i < b.len() {
        raw.push(DiffLine {
            old_no: Some(old_i + 1),
            new_no: Some(new_i + 1),
            sign: ' ',
            text: a[old_i].to_string(),
            emphasis: Vec::new(),
        });
        old_i += 1;
        new_i += 1;
    }

    let mut out = collapse_context(raw, context);
    mark_word_diffs(&mut out);
    out
}

fn collapse_context(raw: Vec<DiffLine>, context: usize) -> Vec<DiffLine> {
    let n = raw.len();
    let mut keep = vec![false; n];
    for (idx, row) in raw.iter().enumerate() {
        if row.sign != ' ' {
            let start = idx.saturating_sub(context);
            let end = (idx + context + 1).min(n);
            for slot in &mut keep[start..end] {
                *slot = true;
            }
        }
    }

    let mut out = Vec::new();
    let mut in_hunk = false;
    for (idx, row) in raw.into_iter().enumerate() {
        if keep[idx] {
            if !in_hunk {
                let old_s = row.old_no.unwrap_or(1);
                let new_s = row.new_no.unwrap_or(1);
                out.push(DiffLine {
                    old_no: None,
                    new_no: None,
                    sign: '@',
                    text: format!("@@ -{old_s} +{new_s} @@"),
                    emphasis: Vec::new(),
                });
                in_hunk = true;
            }
            out.push(row);
        } else {
            in_hunk = false;
        }
    }
    out
}

/// Parses raw `git diff --no-color -U3` output (or a GitHub REST per-file `patch`) into
/// [`DiffLine`] entries with multi-span word-diff emphasis.
pub fn parse_unified_diff(unified: &str) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let (mut old_ln, mut new_ln) = (0usize, 0usize);
    let mut in_hunk = false;

    for raw in unified.lines() {
        if let Some(rest) = raw.strip_prefix("@@ -") {
            in_hunk = true;
            if let Some((header, _)) = rest.split_once(" @@") {
                if let Some((o, n)) = header.split_once(" +") {
                    old_ln = o
                        .split(',')
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(1);
                    new_ln = n
                        .split(',')
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(1);
                }
            }
            out.push(DiffLine {
                old_no: None,
                new_no: None,
                sign: '@',
                text: raw.to_string(),
                emphasis: Vec::new(),
            });
            continue;
        }
        if !in_hunk {
            continue;
        }
        if let Some(text) = raw.strip_prefix('+') {
            out.push(DiffLine {
                old_no: None,
                new_no: Some(new_ln),
                sign: '+',
                text: text.to_string(),
                emphasis: Vec::new(),
            });
            new_ln += 1;
        } else if let Some(text) = raw.strip_prefix('-') {
            out.push(DiffLine {
                old_no: Some(old_ln),
                new_no: None,
                sign: '-',
                text: text.to_string(),
                emphasis: Vec::new(),
            });
            old_ln += 1;
        } else if let Some(text) = raw.strip_prefix(' ') {
            out.push(DiffLine {
                old_no: Some(old_ln),
                new_no: Some(new_ln),
                sign: ' ',
                text: text.to_string(),
                emphasis: Vec::new(),
            });
            old_ln += 1;
            new_ln += 1;
        } else if raw.starts_with('\\') {
            out.push(DiffLine {
                old_no: None,
                new_no: None,
                sign: '@',
                text: raw.to_string(),
                emphasis: Vec::new(),
            });
        }
    }
    mark_word_diffs(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_inputs_produce_empty_diff() {
        assert!(unified_diff_lines("a\nb\nc\n", "a\nb\nc\n", 2).is_empty());
    }

    #[test]
    fn mixed_diff_emits_header_word_emphasis_and_split_pairs() {
        let old = "one\ntwo\nlet x = 1;\nfour\n";
        let new = "one\ntwo\nlet x = 42;\nfour\nfive\n";
        let lines = unified_diff_lines(old, new, 1);
        assert!(lines.iter().any(|l| l.sign == '@'));
        let del = lines.iter().find(|l| l.sign == '-').unwrap();
        let add = lines
            .iter()
            .find(|l| l.sign == '+' && l.new_no == Some(3))
            .unwrap();
        assert_eq!(
            del.emphasis
                .iter()
                .map(|r| &del.text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["1"]
        );
        assert_eq!(
            add.emphasis
                .iter()
                .map(|r| &add.text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["42"]
        );

        let pairs = pair_split_rows(&lines);
        assert!(pairs.iter().any(|p| matches!(
            p,
            SplitPair::Side {
                left: Some(_),
                right: Some(_)
            }
        )));
    }

    #[test]
    fn multi_span_word_diff_marks_both_edits_separately() {
        let (old_r, new_r) = changed_ranges(
            "fn handle(foo: u32, bar: String) -> bool",
            "fn handle(baz: u32, qux: String) -> bool",
        );
        assert_eq!(
            old_r
                .iter()
                .map(|r| &"fn handle(foo: u32, bar: String) -> bool"[r.clone()])
                .collect::<Vec<_>>(),
            vec!["foo", "bar"]
        );
        assert_eq!(
            new_r
                .iter()
                .map(|r| &"fn handle(baz: u32, qux: String) -> bool"[r.clone()])
                .collect::<Vec<_>>(),
            vec!["baz", "qux"]
        );
    }

    #[test]
    fn parse_unified_diff_tracks_line_numbers_and_marks_word_diffs() {
        let u = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -2,2 +2,3 @@\n ctx\n-let v = old;\n+let v = new;\n+extra\n";
        let lines = parse_unified_diff(u);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0].sign, '@');
        assert_eq!(lines[1].old_no, Some(2));
        assert_eq!(lines[1].new_no, Some(2));
        assert_eq!(
            lines[2]
                .emphasis
                .iter()
                .map(|r| &lines[2].text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["old"]
        );
        assert_eq!(
            lines[3]
                .emphasis
                .iter()
                .map(|r| &lines[3].text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["new"]
        );
    }

    #[test]
    fn generated_and_lockfile_detection() {
        assert!(is_generated_or_lockfile("Cargo.lock"));
        assert!(is_generated_or_lockfile("web/pnpm-lock.yaml"));
        assert!(is_generated_or_lockfile("proto/api.pb.go"));
        assert!(is_generated_or_lockfile("dist/bundle.min.js"));
        assert!(!is_generated_or_lockfile("crates/ui/src/diff_model.rs"));
    }
}
