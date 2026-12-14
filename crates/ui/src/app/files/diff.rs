//! Pure line-level diff utilities for the conflict diff view ("Diff with disk") and for parsing
//! unified git diffs (`git diff HEAD -- <file>`) into B4-styled rows.

/// Kind of line in an inline unified diff view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffTag {
    Header,
    Equal,
    Delete,
    Insert,
}

/// One displayed line inside the diff overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    pub tag: DiffTag,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

/// Active diff overlay shown inside an editor tab (conflict with disk or Git diff vs `HEAD`).
#[derive(Debug, Clone)]
pub struct DiffOverlay {
    pub title: String,
    pub rows: Vec<DiffRow>,
    pub is_conflict: bool,
}

/// Maximum number of lines per side for full O(N*M) LCS diff; larger files fall back to a fast
/// prefix/suffix-trimmed block diff so UI responsiveness never degrades.
const MAX_LCS_LINES: usize = 1_500;

/// Computes a unified diff between `old` (e.g. disk copy) and `new` (e.g. editor buffer),
/// keeping `context` unchanged lines around each changed hunk.
pub fn unified_diff_rows(old: &str, new: &str, context: usize) -> Vec<DiffRow> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a == b {
        return Vec::new();
    }

    // Trim common prefix and suffix to keep the diff matrix small.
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

    let mut raw: Vec<DiffRow> = Vec::with_capacity(a.len().max(b.len()) + 8);
    for (i, line) in a[..prefix].iter().enumerate() {
        raw.push(DiffRow {
            tag: DiffTag::Equal,
            old_line: Some(i + 1),
            new_line: Some(i + 1),
            text: (*line).to_string(),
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
                raw.push(DiffRow {
                    tag: DiffTag::Equal,
                    old_line: Some(prefix + i + 1),
                    new_line: Some(prefix + j + 1),
                    text: a_mid[i].to_string(),
                });
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                raw.push(DiffRow {
                    tag: DiffTag::Delete,
                    old_line: Some(prefix + i + 1),
                    new_line: None,
                    text: a_mid[i].to_string(),
                });
                i += 1;
            } else {
                raw.push(DiffRow {
                    tag: DiffTag::Insert,
                    old_line: None,
                    new_line: Some(prefix + j + 1),
                    text: b_mid[j].to_string(),
                });
                j += 1;
            }
        }
        while i < m {
            raw.push(DiffRow {
                tag: DiffTag::Delete,
                old_line: Some(prefix + i + 1),
                new_line: None,
                text: a_mid[i].to_string(),
            });
            i += 1;
        }
        while j < n {
            raw.push(DiffRow {
                tag: DiffTag::Insert,
                old_line: None,
                new_line: Some(prefix + j + 1),
                text: b_mid[j].to_string(),
            });
            j += 1;
        }
    } else {
        // Fallback for very large diffs: emit removed block followed by inserted block.
        for (i, line) in a_mid.iter().enumerate() {
            raw.push(DiffRow {
                tag: DiffTag::Delete,
                old_line: Some(prefix + i + 1),
                new_line: None,
                text: (*line).to_string(),
            });
        }
        for (j, line) in b_mid.iter().enumerate() {
            raw.push(DiffRow {
                tag: DiffTag::Insert,
                old_line: None,
                new_line: Some(prefix + j + 1),
                text: (*line).to_string(),
            });
        }
    }

    for k in 0..suffix {
        let ai = a.len() - suffix + k;
        let bi = b.len() - suffix + k;
        raw.push(DiffRow {
            tag: DiffTag::Equal,
            old_line: Some(ai + 1),
            new_line: Some(bi + 1),
            text: a[ai].to_string(),
        });
    }

    collapse_context(raw, context)
}

/// Filters `raw` rows down to changed ranges plus `context` unchanged lines on each side,
/// inserting `@@` separator headers between disjoint hunks.
fn collapse_context(raw: Vec<DiffRow>, context: usize) -> Vec<DiffRow> {
    let n = raw.len();
    let mut keep = vec![false; n];
    for (idx, row) in raw.iter().enumerate() {
        if row.tag != DiffTag::Equal {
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
                let old_s = row.old_line.unwrap_or(1);
                let new_s = row.new_line.unwrap_or(1);
                out.push(DiffRow {
                    tag: DiffTag::Header,
                    old_line: None,
                    new_line: None,
                    text: format!("@@ -{old_s} +{new_s} @@"),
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

/// Parses raw `git diff --no-color -U3` output into displayable [`DiffRow`] entries.
pub fn parse_unified_diff(unified: &str) -> Vec<DiffRow> {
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
            out.push(DiffRow {
                tag: DiffTag::Header,
                old_line: None,
                new_line: None,
                text: raw.to_string(),
            });
            continue;
        }
        if !in_hunk {
            continue;
        }
        if let Some(text) = raw.strip_prefix('+') {
            out.push(DiffRow {
                tag: DiffTag::Insert,
                old_line: None,
                new_line: Some(new_ln),
                text: text.to_string(),
            });
            new_ln += 1;
        } else if let Some(text) = raw.strip_prefix('-') {
            out.push(DiffRow {
                tag: DiffTag::Delete,
                old_line: Some(old_ln),
                new_line: None,
                text: text.to_string(),
            });
            old_ln += 1;
        } else if let Some(text) = raw.strip_prefix(' ') {
            out.push(DiffRow {
                tag: DiffTag::Equal,
                old_line: Some(old_ln),
                new_line: Some(new_ln),
                text: text.to_string(),
            });
            old_ln += 1;
            new_ln += 1;
        } else if raw.starts_with('\\') {
            out.push(DiffRow {
                tag: DiffTag::Header,
                old_line: None,
                new_line: None,
                text: raw.to_string(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_inputs_produce_empty_diff() {
        assert!(unified_diff_rows("a\nb\nc\n", "a\nb\nc\n", 2).is_empty());
    }

    #[test]
    fn mixed_diff_emits_header_context_deletes_and_inserts() {
        let old = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";
        let new = "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\neight\n";
        let rows = unified_diff_rows(old, new, 1);
        assert!(rows.iter().any(|r| r.tag == DiffTag::Header));
        assert!(rows
            .iter()
            .any(|r| r.tag == DiffTag::Delete && r.text == "three" && r.old_line == Some(3)));
        assert!(rows
            .iter()
            .any(|r| r.tag == DiffTag::Insert && r.text == "THREE" && r.new_line == Some(3)));
        assert!(rows
            .iter()
            .any(|r| r.tag == DiffTag::Insert && r.text == "eight" && r.new_line == Some(8)));
    }

    #[test]
    fn parse_unified_diff_tracks_line_numbers() {
        let u = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -2,2 +2,3 @@\n ctx\n-old\n+new1\n+new2\n";
        let rows = parse_unified_diff(u);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].tag, DiffTag::Header);
        assert_eq!(rows[1].tag, DiffTag::Equal);
        assert_eq!(rows[1].old_line, Some(2));
        assert_eq!(rows[1].new_line, Some(2));
        assert_eq!(rows[2].tag, DiffTag::Delete);
        assert_eq!(rows[2].old_line, Some(3));
        assert_eq!(rows[3].tag, DiffTag::Insert);
        assert_eq!(rows[3].new_line, Some(3));
        assert_eq!(rows[4].new_line, Some(4));
    }
}
