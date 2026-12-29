//! What a step could not verify: `<run_dir>/unverified-<step>.txt`, one check per line, written by
//! the step itself (a skipped test, a platform it cannot run on). The engine reads the file as the
//! step closes and keeps the lines in `StepRun::unverified`.

/// Lines kept per step.
pub const MAX_ITEMS: usize = 50;
/// Bytes kept of one line.
pub const MAX_ITEM_BYTES: usize = 300;

/// The report's file name in the run directory.
pub fn file_name(step: &str) -> String {
    format!("unverified-{step}.txt")
}

/// The checks in a report: trimmed, without list marks, blank lines and repeats. A control character
/// becomes a space: the lines go into an environment variable, where a NUL fails the start of the
/// next step, and to terminals. Over the limit the last item says how many more there were, so a
/// long report never reads as a short one.
pub fn parse(text: &str) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    let mut more = 0;
    for line in text.lines() {
        let line = line.replace(char::is_control, " ");
        let line = line.trim();
        let line = line.strip_prefix("- ").unwrap_or(line).trim();
        if line.is_empty() {
            continue;
        }
        let mut end = line.len().min(MAX_ITEM_BYTES);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        let item = &line[..end];
        if items.iter().any(|i| i == item) {
            continue;
        }
        if items.len() + 1 < MAX_ITEMS {
            items.push(item.to_string());
        } else {
            more += 1;
        }
    }
    if more > 0 {
        items.push(format!("and {more} more"));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cleans_and_limits() {
        assert_eq!(parse("\n - a: skipped\n\nb\nb\n"), ["a: skipped", "b"]);
        assert!(parse(" \n").is_empty());
        assert_eq!(parse("a:\0b\tc\u{1b}[31m\n\0\n"), ["a: b c [31m"]);
        let long = parse(&"\u{444}".repeat(MAX_ITEM_BYTES));
        assert!(long[0].len() <= MAX_ITEM_BYTES);
        let many: String = (0..80).map(|n| format!("t{n}\n")).collect();
        let items = parse(&many);
        assert_eq!(items.len(), MAX_ITEMS);
        assert_eq!(items.last().map(String::as_str), Some("and 31 more"));
    }
}
