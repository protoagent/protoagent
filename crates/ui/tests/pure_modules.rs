//! Modules whose doc says "no iced" stay free of iced: they hold view models and state that
//! the views draw from, and unit tests run them without a window.

use std::path::Path;

/// Each file's own doc comment promises it does not use iced.
const PURE: &[&str] = &[
    "src/model.rs",
    "src/pipeline_view.rs",
    "src/files_model.rs",
    "src/diff_model.rs",
    "src/scroll.rs",
    "src/views/adapt.rs",
];

#[test]
fn pure_modules_do_not_use_iced() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in PURE {
        let src = std::fs::read_to_string(root.join(file)).expect("pure module is readable");
        let used: Vec<&str> = (src.lines())
            .filter(|l| !l.trim_start().starts_with("//"))
            .filter(|l| l.contains("iced"))
            .collect();
        assert!(used.is_empty(), "{file} uses iced: {used:?}");
    }
}
