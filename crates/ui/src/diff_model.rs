//! Pure diff model (no iced): unified line representation, intra-line word-diff emphasis,
//! bounded LCS line diffing, unified `git diff` parsing, and zero-copy split-row pairing.
//!
//! Shared by the headless feed (`views/feed/diff.rs`), the Files editor conflict/git diff overlay
//! (`views/files_editor/body.rs`), and Markdown `diff` fences (`components/markdown/render.rs`).

use std::ops::Range;

/// One line of a unified diff (or a hunk separator header with `sign == '@'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
    /// `' '` context, `'+'` added, `'-'` removed, `'@'` hunk header.
    pub sign: char,
    pub text: String,
    /// Optional byte range within `text` that changed relative to its paired `-`/`+` line.
    pub emphasis: Option<Range<usize>>,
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
///     DiffLine { old_no: Some(1), new_no: None, sign: '-', text: "a".into(), emphasis: None },
///     DiffLine { old_no: None, new_no: Some(1), sign: '+', text: "b".into(), emphasis: None },
///     DiffLine { old_no: None, new_no: Some(2), sign: '+', text: "c".into(), emphasis: None },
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

/// Pairs consecutive `-` and `+` blocks and marks the differing middle byte range on each paired line.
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
        let pairs = (del_end - del_start).min(add_end - add_start);
        for p in 0..pairs {
            let (old_r, new_r) =
                changed_ranges(&lines[del_start + p].text, &lines[add_start + p].text);
            lines[del_start + p].emphasis = old_r;
            lines[add_start + p].emphasis = new_r;
        }
    }
}

/// Finds the changed middle byte range of two similar lines by stripping shared prefix and suffix.
fn changed_ranges(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    if old == new || old.is_empty() || new.is_empty() {
        return (None, None);
    }
    let a: Vec<(usize, char)> = old.char_indices().collect();
    let b: Vec<(usize, char)> = new.char_indices().collect();
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre].1 == b[pre].1 {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre
        && suf < b.len() - pre
        && a[a.len() - 1 - suf].1 == b[b.len() - 1 - suf].1
    {
        suf += 1;
    }
    if pre + suf < 3 {
        return (None, None);
    }
    let to_range =
        |s: &str, chars: &[(usize, char)], pre: usize, suf: usize| -> Option<Range<usize>> {
            let start = if pre < chars.len() {
                chars[pre].0
            } else {
                s.len()
            };
            let end = if suf == 0 {
                s.len()
            } else {
                chars[chars.len() - suf].0
            };
            (start < end).then_some(start..end)
        };
    (to_range(old, &a, pre, suf), to_range(new, &b, pre, suf))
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

/// Maximum number of lines per side for full O(N*M) LCS diff; larger files fall back to a fast
/// prefix/suffix-trimmed block diff so UI responsiveness never degrades.
const MAX_LCS_LINES: usize = 1_500;

/// Computes a unified diff between `old` (e.g. disk copy) and `new` (e.g. editor buffer),
/// keeping `context` unchanged lines around each changed hunk and marking intra-line word diffs.
pub fn unified_diff_lines(old: &str, new: &str, context: usize) -> Vec<DiffLine> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a == b {
        return Vec::new();
    }

    let prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let mut suffix = 0usize;
    while suffix + prefix < a.len()
        && suffix + prefix < b.len()
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];

    let mut raw: Vec<DiffLine> = Vec::with_capacity(a.len().max(b.len()) + 8);
    for (i, line) in a[..prefix].iter().enumerate() {
        raw.push(DiffLine {
            old_no: Some(i + 1),
            new_no: Some(i + 1),
            sign: ' ',
            text: (*line).to_string(),
            emphasis: None,
        });
    }

    if a_mid.len() <= MAX_LCS_LINES && b_mid.len() <= MAX_LCS_LINES {
        let m = a_mid.len();
        let n = b_mid.len();
        let stride = n + 1;
        let mut dp = vec![0u32; (m + 1) * stride];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if a_mid[i] == b_mid[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if a_mid[i] == b_mid[j] {
                raw.push(DiffLine {
                    old_no: Some(prefix + i + 1),
                    new_no: Some(prefix + j + 1),
                    sign: ' ',
                    text: a_mid[i].to_string(),
                    emphasis: None,
                });
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                raw.push(DiffLine {
                    old_no: Some(prefix + i + 1),
                    new_no: None,
                    sign: '-',
                    text: a_mid[i].to_string(),
                    emphasis: None,
                });
                i += 1;
            } else {
                raw.push(DiffLine {
                    old_no: None,
                    new_no: Some(prefix + j + 1),
                    sign: '+',
                    text: b_mid[j].to_string(),
                    emphasis: None,
                });
                j += 1;
            }
        }
        while i < m {
            raw.push(DiffLine {
                old_no: Some(prefix + i + 1),
                new_no: None,
                sign: '-',
                text: a_mid[i].to_string(),
                emphasis: None,
            });
            i += 1;
        }
        while j < n {
            raw.push(DiffLine {
                old_no: None,
                new_no: Some(prefix + j + 1),
                sign: '+',
                text: b_mid[j].to_string(),
                emphasis: None,
            });
            j += 1;
        }
    } else {
        for (i, line) in a_mid.iter().enumerate() {
            raw.push(DiffLine {
                old_no: Some(prefix + i + 1),
                new_no: None,
                sign: '-',
                text: (*line).to_string(),
                emphasis: None,
            });
        }
        for (j, line) in b_mid.iter().enumerate() {
            raw.push(DiffLine {
                old_no: None,
                new_no: Some(prefix + j + 1),
                sign: '+',
                text: (*line).to_string(),
                emphasis: None,
            });
        }
    }

    for k in 0..suffix {
        let ai = a.len() - suffix + k;
        let bi = b.len() - suffix + k;
        raw.push(DiffLine {
            old_no: Some(ai + 1),
            new_no: Some(bi + 1),
            sign: ' ',
            text: a[ai].to_string(),
            emphasis: None,
        });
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
                    emphasis: None,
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

/// Parses raw `git diff --no-color -U3` output into [`DiffLine`] entries with word-diff emphasis.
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
                emphasis: None,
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
                emphasis: None,
            });
            new_ln += 1;
        } else if let Some(text) = raw.strip_prefix('-') {
            out.push(DiffLine {
                old_no: Some(old_ln),
                new_no: None,
                sign: '-',
                text: text.to_string(),
                emphasis: None,
            });
            old_ln += 1;
        } else if let Some(text) = raw.strip_prefix(' ') {
            out.push(DiffLine {
                old_no: Some(old_ln),
                new_no: Some(new_ln),
                sign: ' ',
                text: text.to_string(),
                emphasis: None,
            });
            old_ln += 1;
            new_ln += 1;
        } else if raw.starts_with('\\') {
            out.push(DiffLine {
                old_no: None,
                new_no: None,
                sign: '@',
                text: raw.to_string(),
                emphasis: None,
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
            del.emphasis.as_ref().map(|r| &del.text[r.clone()]),
            Some("1")
        );
        assert_eq!(
            add.emphasis.as_ref().map(|r| &add.text[r.clone()]),
            Some("42")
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
                .as_ref()
                .map(|r| &lines[2].text[r.clone()]),
            Some("old")
        );
        assert_eq!(
            lines[3]
                .emphasis
                .as_ref()
                .map(|r| &lines[3].text[r.clone()]),
            Some("new")
        );
    }
}
