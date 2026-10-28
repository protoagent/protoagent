//! Answer options of an agent's on-screen menu, for buttons that send the key.

/// Options of the last menu in `lines` (screen text, top to bottom), as `(key, label)`.
///
/// An option is `1. Yes` / `B) No`, optionally after a selection mark (`❯`, `›`, `>`) and box
/// borders (`│`). A key `1` or `A` starts a new menu, so a numbered list the agent printed
/// above the menu is dropped.
///
/// ```
/// use protoagent_core::menu::menu_options;
///
/// let lines = ["Do you want to proceed?", "❯ 1. Yes", "  2. No"].map(String::from);
/// assert_eq!(menu_options(&lines), [("1".into(), "Yes".into()), ("2".into(), "No".into())]);
/// ```
pub fn menu_options(lines: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in lines {
        let Some((key, label)) = option(line) else {
            continue;
        };
        if key == "1" || key == "A" {
            out.clear();
        }
        out.push((key.to_string(), label.to_string()));
    }
    out
}

fn option(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_matches(|c: char| c.is_whitespace() || c == '│');
    let line = line
        .strip_prefix(['❯', '›', '>'])
        .unwrap_or(line)
        .trim_start();
    let end = line.find(['.', ')'])?;
    let (key, rest) = line.split_at(end);
    let numeric = !key.is_empty() && key.len() <= 2 && key.bytes().all(|b| b.is_ascii_digit());
    let letter = key.len() == 1 && key.bytes().all(|b| b.is_ascii_uppercase());
    let label = rest[1..].strip_prefix(' ')?.trim();
    ((numeric || letter) && !label.is_empty()).then_some((key, label))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(lines: &[&str]) -> Vec<(String, String)> {
        menu_options(&lines.iter().map(|l| l.to_string()).collect::<Vec<_>>())
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, l)| (k.to_string(), l.to_string()))
            .collect()
    }

    #[test]
    fn claude_permission_menu() {
        let got = opts(&[
            "│ Do you want to make this edit to main.rs?                 │",
            "│ ❯ 1. Yes                                                  │",
            "│   2. Yes, and don't ask again this session (shift+tab)    │",
            "│   3. No, and tell Claude what to do differently (esc)     │",
        ]);
        assert_eq!(
            got,
            pairs(&[
                ("1", "Yes"),
                ("2", "Yes, and don't ask again this session (shift+tab)"),
                ("3", "No, and tell Claude what to do differently (esc)"),
            ])
        );
    }

    #[test]
    fn lettered_options_and_last_menu_wins() {
        let got = opts(&[
            "Plan:",
            "1. Read the code",
            "2. Fix it",
            "Which approach?",
            "> A) Patch the parser",
            "  B. Rewrite it",
        ]);
        assert_eq!(
            got,
            pairs(&[("A", "Patch the parser"), ("B", "Rewrite it")])
        );
    }

    #[test]
    fn prose_is_not_an_option() {
        assert!(opts(&["Version 1.2 is out.", "e.g. this", "3.14", "1.", "Done."]).is_empty());
    }
}
