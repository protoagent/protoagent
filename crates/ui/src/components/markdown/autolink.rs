//! Zero-copy GFM bare-URL autolink splitter (`http://` and `https://`) shared across all
//! Markdown parsers.

/// A borrowed slice produced by [`split_autolinks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutolinkSegment<'a> {
    pub text: &'a str,
    pub is_url: bool,
}

/// Iterator over plain-text and bare-URL segments within a `&str`.
#[derive(Debug, Clone)]
pub struct AutolinkIter<'a> {
    rest: &'a str,
    pending_url: Option<&'a str>,
}

/// Splits `text` into borrowed plain-text and bare-URL segments (`http://` / `https://`)
/// without allocating.
///
/// Respects GFM autolink rules:
/// - Does not trigger when immediately preceded by an ASCII alphanumeric character.
/// - Ends at whitespace or `<`, `>`, `"`, `'`, `` ` ``.
/// - Trims trailing punctuation (`.`, `,`, `;`, `:`, `!`, `?`, `}`), and trims trailing `)` / `]`
///   only when unbalanced.
pub fn split_autolinks(text: &str) -> AutolinkIter<'_> {
    AutolinkIter {
        rest: text,
        pending_url: None,
    }
}

impl<'a> Iterator for AutolinkIter<'a> {
    type Item = AutolinkSegment<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(url) = self.pending_url.take() {
            return Some(AutolinkSegment {
                text: url,
                is_url: true,
            });
        }
        if self.rest.is_empty() {
            return None;
        }
        if let Some((start, end)) = find_next_url(self.rest) {
            let url = &self.rest[start..end];
            if start > 0 {
                let prefix = &self.rest[..start];
                self.rest = &self.rest[end..];
                self.pending_url = Some(url);
                return Some(AutolinkSegment {
                    text: prefix,
                    is_url: false,
                });
            }
            self.rest = &self.rest[end..];
            return Some(AutolinkSegment {
                text: url,
                is_url: true,
            });
        }
        let tail = self.rest;
        self.rest = "";
        Some(AutolinkSegment {
            text: tail,
            is_url: false,
        })
    }
}

fn find_next_url(s: &str) -> Option<(usize, usize)> {
    let mut search = 0;
    while search < s.len() {
        let rest = &s[search..];
        let (rel, scheme_len) = match (rest.find("http://"), rest.find("https://")) {
            (Some(a), Some(b)) => {
                if a <= b {
                    (a, "http://".len())
                } else {
                    (b, "https://".len())
                }
            }
            (Some(a), None) => (a, "http://".len()),
            (None, Some(b)) => (b, "https://".len()),
            (None, None) => return None,
        };
        let start = search + rel;

        // Avoid matching mid-token (e.g. `foohttps://example.com`).
        if let Some(prev) = s[..start].chars().next_back() {
            if prev.is_ascii_alphanumeric() {
                search = start + scheme_len;
                continue;
            }
        }

        let after = &s[start..];
        let end_off = after
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`'))
            .unwrap_or(after.len());
        let trimmed = trim_url_trailing(&after[..end_off]);
        if trimmed.len() > scheme_len {
            return Some((start, start + trimmed.len()));
        }
        search = start + scheme_len;
    }
    None
}

fn trim_url_trailing(mut url: &str) -> &str {
    while let Some(last) = url.chars().last() {
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => url.matches(')').count() > url.matches('(').count(),
            ']' => url.matches(']').count() > url.matches('[').count(),
            '}' => url.matches('}').count() > url.matches('{').count(),
            _ => false,
        };
        if trim {
            url = &url[..url.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_urls_with_balanced_parens_and_trailing_punct() {
        let segs: Vec<_> =
            split_autolinks("See (http://example.com/a(b)) and https://linear.app/issue/BUG-1972.")
                .collect();
        assert_eq!(
            segs,
            vec![
                AutolinkSegment {
                    text: "See (",
                    is_url: false
                },
                AutolinkSegment {
                    text: "http://example.com/a(b)",
                    is_url: true
                },
                AutolinkSegment {
                    text: ") and ",
                    is_url: false
                },
                AutolinkSegment {
                    text: "https://linear.app/issue/BUG-1972",
                    is_url: true
                },
                AutolinkSegment {
                    text: ".",
                    is_url: false
                },
            ]
        );
    }

    #[test]
    fn ignores_alphanumeric_prefix_and_bare_scheme() {
        let segs: Vec<_> =
            split_autolinks("foohttps://ignored.com https:// http://ok.dev/x] ").collect();
        assert_eq!(
            segs,
            vec![
                AutolinkSegment {
                    text: "foohttps://ignored.com https:// ",
                    is_url: false
                },
                AutolinkSegment {
                    text: "http://ok.dev/x",
                    is_url: true
                },
                AutolinkSegment {
                    text: "] ",
                    is_url: false
                },
            ]
        );
    }
}
