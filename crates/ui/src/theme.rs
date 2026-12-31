//! Theme tokens and fonts. B4 tokens are one to one with `:root` in docs/ui/mockup/b4.html
//! (rules: docs/ui/SYSTEM.md §1–3).
//! No view should contain raw color literals.

use iced::{font, Color, Font};

// ——— B4: surfaces ———
/// behind the app (the gallery strip; mockup `--page`)
pub const PAGE: Color = color(0x0c, 0x0c, 0x0d);
pub const CANVAS: Color = color(0x13, 0x13, 0x15);
/// The window frame under the header and the rail; the workspace plate sits on it.
pub const DEPTH: Color = color(0x0c, 0x0c, 0x0e);
pub const RAISED: Color = color(0x1b, 0x1b, 0x1e);
pub const OVERLAY: Color = color(0x25, 0x25, 0x29);
pub const HOVER: Color = white(0.045);
/// Where a dragged tab will land (`views/terminal.rs` drop zones): neutral, like a selection.
pub const DROP: Color = white(0.10);
/// the picked option of a segmented control (`components::seg`)
pub const PICKED: Color = white(0.10);
pub const LINE: Color = white(0.06);
pub const LINE_2: Color = white(0.105);
/// decoration only, never text
pub const DECOR: Color = white(0.22);
/// secondary button resting background
pub const BTN_BG: Color = white(0.035);
/// dimming under overlays (mockup `.scrim`)
pub const SCRIM: Color = Color {
    r: 5.0 / 255.0,
    g: 5.0 / 255.0,
    b: 6.0 / 255.0,
    a: 0.6,
};

// ——— B4: text, never dimmer than FG_3 ———
pub const FG: Color = color(0xed, 0xee, 0xf0);
pub const FG_2: Color = color(0xb0, 0xb4, 0xba);
pub const FG_3: Color = color(0x8b, 0x8d, 0x98);

// ——— B4: states, the only hues; `_T` text on dark, `_B` tint behind ———
pub const RUN: Color = color(0x00, 0x90, 0xff);
pub const RUN_T: Color = color(0x70, 0xb8, 0xff);
pub const RUN_B: Color = color(0x0d, 0x28, 0x47);
pub const WAIT: Color = color(0xff, 0xc5, 0x3d);
pub const WAIT_T: Color = color(0xff, 0xca, 0x16);
pub const WAIT_B: Color = color(0x30, 0x20, 0x08);
pub const READY: Color = color(0xf7, 0x6b, 0x15);
pub const READY_T: Color = color(0xff, 0x80, 0x1f);
pub const READY_B: Color = color(0x33, 0x1e, 0x0b);
pub const ERR: Color = color(0xe5, 0x48, 0x4d);
pub const ERR_T: Color = color(0xff, 0x95, 0x92);
pub const ERR_B: Color = color(0x3b, 0x12, 0x19);
pub const DONE: Color = color(0x69, 0x6e, 0x77);
/// system healthy (daemon)
pub const OK: Color = color(0x30, 0xa4, 0x6c);

// ——— B4: terminal surface ———
pub const TERM_BG: Color = color(0x0b, 0x0b, 0x0c);
pub const TERM_FG: Color = color(0xe6, 0xe6, 0xe6);
/// background of an agent question in the terminal
pub const TERM_ASK: Color = color(0x15, 0x12, 0x0a);

// ——— B4: GitHub palette, only inside PR components (SYSTEM.md §1a) ———
pub const GH_OPEN: Color = color(0x3f, 0xb9, 0x50);
pub const GH_MERGED: Color = color(0xab, 0x7d, 0xf8);
pub const GH_CLOSED: Color = color(0xf8, 0x51, 0x49);
pub const GH_DRAFT: Color = color(0x91, 0x98, 0xa1);
/// Session colour tags: red, green, yellow, blue, pink, lavender. Rows take them as a tint.
pub const TAGS: [Color; 6] = [
    color(0xff, 0x80, 0x70),
    color(0xa8, 0xe0, 0x60),
    color(0xff, 0xf0, 0xa0),
    color(0x88, 0xc8, 0xf0),
    color(0xf0, 0x80, 0xf0),
    color(0xc8, 0xc8, 0xf8),
];
/// Row background for a colour tag.
pub fn tag_tint(i: u8) -> Option<Color> {
    TAGS.get(i as usize).map(|c| Color { a: 0.16, ..*c })
}

/// Alpha-composite `fg` at `alpha` over opaque `base`, returning an opaque colour so the
/// underlying surface (such as a focused split pane's `OVERLAY` title bar) never shifts the tint.
const fn blend(base: Color, fg: Color, alpha: f32) -> Color {
    let inv = 1.0 - alpha;
    Color {
        r: base.r * inv + fg.r * alpha,
        g: base.g * inv + fg.g * alpha,
        b: base.b * inv + fg.b * alpha,
        a: 1.0,
    }
}

/// Terminal tab background for a colour tag: inactive matches the rail's 16% tint over `CANVAS`,
/// active is denser (24%) over `TERM_BG` so consecutive same-coloured tabs stay distinguishable.
pub fn tab_tag_bg(i: u8, active: bool) -> Option<Color> {
    let tag = *TAGS.get(i as usize)?;
    Some(if active {
        blend(TERM_BG, tag, 0.24)
    } else {
        blend(CANVAS, tag, 0.16)
    })
}

/// Raw colour for a session colour tag index.
pub fn tag_color(i: u8) -> Option<Color> {
    TAGS.get(i as usize).copied()
}

/// Opacity of a session colour tag tint over the terminal pane header base surface.
pub const TAB_HEAD_TINT: f32 = 0.07;

/// Terminal pane header background tinted with a session colour tag over `base` (opaque).
pub fn tab_head_bg(i: u8, base: Color) -> Option<Color> {
    let tag = *TAGS.get(i as usize)?;
    Some(blend(base, tag, TAB_HEAD_TINT))
}
pub const GH_PENDING: Color = color(0xd2, 0x99, 0x22);
pub const GH_LINK: Color = color(0x44, 0x93, 0xf8);

// ——— B4: diff, muted so it never reads as a state ———
pub const POS: Color = color(0x6c, 0xc5, 0x96);
pub const NEG: Color = color(0xd9, 0x9a, 0x9a);
/// Diff row and gutter background tints, only inside the headless feed diff view.
pub const DIFF_POS_BG: Color = rgba(0x3f, 0xb9, 0x50, 0.11);
pub const DIFF_POS_GUTTER: Color = rgba(0x3f, 0xb9, 0x50, 0.20);
pub const DIFF_POS_WORD: Color = rgba(0x3f, 0xb9, 0x50, 0.28);
pub const DIFF_NEG_BG: Color = rgba(0xf8, 0x51, 0x49, 0.11);
pub const DIFF_NEG_GUTTER: Color = rgba(0xf8, 0x51, 0x49, 0.20);
pub const DIFF_NEG_WORD: Color = rgba(0xf8, 0x51, 0x49, 0.28);
pub const DIFF_HUNK_BG: Color = rgba(0x70, 0xb8, 0xff, 0.08);

// ——— Headless feed syntax & command highlighting, only inside views/feed/* (SYSTEM.md §1) ———
pub const SYN_KW: Color = color(0xc7, 0x92, 0xea);
pub const SYN_FN: Color = color(0x82, 0xaa, 0xff);
pub const SYN_STR: Color = color(0xa5, 0xd6, 0xa7);
pub const SYN_NUM: Color = color(0xf0, 0xb8, 0x75);
pub const SYN_TYPE: Color = color(0x7e, 0xc8, 0xc8);
pub const SYN_COMMENT: Color = color(0x74, 0x78, 0x86);
pub const SYN_OP: Color = color(0x9a, 0x9e, 0xab);
pub const SYN_CMD_BG: Color = rgba(0xc7, 0x92, 0xea, 0.14);
pub const SYN_FILE_BG: Color = rgba(0x82, 0xaa, 0xff, 0.14);

// ——— Agent brand accents, only for agent glyphs in components/primitives.rs (SYSTEM.md §1) ———
pub const AGENT_CLAUDE: Color = color(0xe0, 0x84, 0x63);
pub const AGENT_AGY: Color = color(0x9b, 0x8c, 0xfa);
pub const AGENT_OPENCODE: Color = color(0x5e, 0xc4, 0xb6);

// ——— Artifact badge accents (SYSTEM.md §4): muted light tile for dark favicons & file kinds ———
pub const FAVICON_LIGHT: Color = color(0xb4, 0xb9, 0xc4);
pub const EXT_DOC: Color = color(0x8e, 0x9c, 0xf8);
pub const EXT_RUST: Color = color(0xe0, 0x84, 0x63);
pub const EXT_CODE: Color = color(0x6a, 0xb4, 0xf8);
pub const EXT_DATA: Color = color(0xe0, 0xb8, 0x63);
pub const EXT_SHELL: Color = color(0x5e, 0xc4, 0xb6);
pub const EXT_MEDIA: Color = color(0xd6, 0x84, 0xd6);
/// Markdown typography tokens shared across Feed, PR Viewer, and Files Preview.
pub const MD_LINK: Color = color(0x8e, 0xae, 0xc9);
/// Quiet resting underline tint for Markdown links (drawn by `SelectableRich`).
pub const MD_LINK_UNDERLINE: Color = rgba(0x8e, 0xae, 0xc9, 0.42);
/// Borderless soft fill for Markdown inline code pills (adapts on `CANVAS` and `RAISED`).
pub const MD_CODE_BG: Color = rgba(0xff, 0xff, 0xff, 0.055);
pub const MD_CODE_FG: Color = FG_2;
/// Translucent highlight color drawn behind selected text in the headless feed.
pub const SELECTION_BG: Color = rgba(0x8e, 0xae, 0xc9, 0.22);

// ——— B4: type sizes (weights: SANS 400, SANS_SEMI 600) ———
/// the caption under a session header's name (state, age, why)
pub const T_CAP: f32 = 11.0;
pub const T_META: f32 = 13.0;
pub const T_BODY: f32 = 14.0;
pub const T_TITLE: f32 = 16.0;
/// a session header's name
pub const T_HEAD: f32 = 18.0;
pub const T_PAGE: f32 = 20.0;
/// StateMark size
pub const MARK: f32 = 14.0;
/// Terminal pane header StateMark size (2× `MARK`).
pub const MARK_HEAD: f32 = 28.0;
/// Icon sizes: octicons in rows (XS inline badges, S, M), PR/issue state glyphs (L), icon-only buttons (BTN)
pub const ICON_XS: f32 = 12.0;
pub const ICON_S: f32 = 16.0;
pub const ICON_M: f32 = 18.0;
pub const ICON_L: f32 = 20.0;
/// tile of a link or file row: a site icon (`ICON_S`), a host initial or a file extension
pub const BADGE: f32 = 26.0;
/// glyph of a header icon button (`H_CTL` box)
pub const ICON_BTN: f32 = 16.0;
/// glyph of an icon button below the header (`H_CTL_S` box)
pub const ICON_BTN_S: f32 = 14.0;
/// Disclosure chevron ▼ ▶ of the rail's node and project headers (`.chev`)
pub const ICON_CHEV: f32 = 9.0;

// ——— B4: space (`--s1..--s5`), with the half steps the mockup uses inside controls ———
pub const SP1: f32 = 4.0;
pub const SP2: f32 = 8.0;
pub const SP3: f32 = 12.0;
pub const SP4: f32 = 16.0;
pub const SP5: f32 = 24.0;
pub const SP_XS: f32 = 2.0;
pub const SP_S: f32 = 6.0;

// ——— B4: radius and height ———
pub const R_S: f32 = 4.0;
pub const R_M: f32 = 6.0;
pub const R_L: f32 = 10.0;
pub const R_PILL: f32 = 999.0;
pub const H_CTL: f32 = 28.0;
pub const H_CTL_S: f32 = 24.0;
pub const H_ROW_C: f32 = 34.0;
pub const H_ROW: f32 = 52.0;
pub const H_HEADER: f32 = 48.0;
/// Unified header height on macOS (8px above and below `H_CTL` controls to align with compact toolbar).
pub const H_HEADER_MACOS: f32 = 44.0;
/// Left padding reserved for macOS traffic-light window controls in the unified header.
pub const MACOS_TRAFFIC_LIGHTS_W: f32 = 88.0;

/// Active platform header height. Pass `protoagent_sys::IS_MACOS && !cfg!(test)` from the
/// binary crate so snapshot tests match Linux baselines regardless of host OS.
pub const fn header_height_for(unified_macos: bool) -> f32 {
    if unified_macos {
        H_HEADER_MACOS
    } else {
        H_HEADER
    }
}

/// ANSI 0–15 Warp Dark: normal, then bright.
pub const ANSI: [Color; 16] = [
    color(0x61, 0x61, 0x61),
    color(0xff, 0x82, 0x72),
    color(0xb4, 0xfa, 0x72),
    color(0xfe, 0xfd, 0xc2),
    color(0xa5, 0xd5, 0xfe),
    color(0xff, 0x8f, 0xfd),
    color(0xd0, 0xd1, 0xfe),
    color(0xf1, 0xf1, 0xf1),
    color(0x8e, 0x8e, 0x8e),
    color(0xff, 0xc4, 0xbd),
    color(0xd6, 0xfc, 0xb9),
    color(0xfe, 0xfd, 0xd5),
    color(0xc1, 0xe3, 0xfe),
    color(0xff, 0xb1, 0xfe),
    color(0xe5, 0xe6, 0xfe),
    color(0xfe, 0xff, 0xff),
];

const fn white(a: f32) -> Color {
    Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a,
    }
}

const fn color(r: u8, g: u8, b: u8) -> Color {
    rgba(r, g, b, 1.0)
}

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

// ——— fonts, embedded (assets/fonts, OFL): Geist for the UI, JetBrains Mono for
// the terminal, ids, paths, numbers and kbd ———

pub const FONT_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
pub const FONT_MONO_BOLD: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf");
pub const FONT_ITALIC: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf");
/// iced picks a weight only if that face is loaded: load every one used (B4: 400 and 600).
/// Geist with the UI's symbols added (`scripts/ui-fonts.sh`): no system font fallback, so the
/// UI looks the same on every OS.
pub const FONTS_SANS: [&[u8]; 4] = [
    include_bytes!("../assets/fonts/GeistUi-Regular.ttf"),
    include_bytes!("../assets/fonts/GeistUi-SemiBold.ttf"),
    include_bytes!("../assets/fonts/GeistUi-Italic.ttf"),
    include_bytes!("../assets/fonts/GeistUi-SemiBoldItalic.ttf"),
];

pub const SANS: Font = Font::with_name("Geist");
pub const SANS_SEMI: Font = Font {
    weight: font::Weight::Semibold,
    ..SANS
};
pub const SANS_ITALIC: Font = Font {
    style: font::Style::Italic,
    ..SANS
};
pub const SANS_SEMI_ITALIC: Font = Font {
    weight: font::Weight::Semibold,
    style: font::Style::Italic,
    ..SANS
};
pub const MONO: Font = Font::with_name("JetBrains Mono");
/// mono emphasis: the Bold face (`FONT_MONO_BOLD`) is the one loaded
pub const MONO_SEMI: Font = Font {
    weight: font::Weight::Bold,
    ..MONO
};
pub const MONO_ITALIC: Font = Font {
    style: font::Style::Italic,
    ..MONO
};

/// UI density (prototype: comfortable 18/10/13px, compact 10/6/12px).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

impl Density {
    pub fn pad(self) -> f32 {
        match self {
            Density::Compact => 10.0,
            Density::Comfortable => 18.0,
        }
    }
    pub fn gap(self) -> f32 {
        match self {
            Density::Compact => 6.0,
            Density::Comfortable => 10.0,
        }
    }
    pub fn font(self) -> f32 {
        match self {
            Density::Compact => 12.0,
            Density::Comfortable => 13.0,
        }
    }
    pub fn toggle(self) -> Density {
        match self {
            Density::Compact => Density::Comfortable,
            Density::Comfortable => Density::Compact,
        }
    }
}

pub fn is_failed(status: &str) -> bool {
    matches!(status, "failed" | "oom-killed")
}

/// B4-themed appearance for the embedded [`iced_code_editor::CodeEditor`].
pub fn code_editor_style() -> iced_code_editor::Style {
    iced_code_editor::Style {
        background: CANVAS,
        text_color: FG,
        gutter_background: CANVAS,
        gutter_border: LINE,
        line_number_color: FG_3,
        scrollbar_background: CANVAS,
        scroller_color: DECOR,
        current_line_highlight: HOVER,
        whitespace_color: LINE_2,
        indent_guide_color: LINE,
        search_match_color: Color { a: 0.28, ..WAIT },
        search_match_current_color: Color { a: 0.45, ..READY },
        selection_color: Color { a: 0.28, ..RUN },
        bracket_match_color: PICKED,
        ime_preedit_background_color: OVERLAY,
        syntax_theme_name: Some("base16-ocean.dark"),
        token_colors: iced_code_editor::TokenColors {
            key: Some(EXT_CODE),
            string: Some(POS),
            number: Some(EXT_DATA),
            literal: Some(EXT_DOC),
            comment: Some(FG_3),
            punctuation: Some(FG_2),
        },
        diagnostic_error_color: ERR,
        diagnostic_warning_color: WAIT,
        diagnostic_information_color: RUN,
        diagnostic_hint_color: FG_3,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// Justified uses outside the owners: (file, token, why).
    const EXCEPTIONS: &[(&str, &str, &str)] = &[
        (
            "views/terminal.rs",
            "WAIT_T",
            "resource heat: over the warn line in settings",
        ),
        (
            "views/terminal.rs",
            "ERR_T",
            "resource heat: over twice the warn line",
        ),
        (
            "components/primitives.rs",
            "ERR_T",
            "danger button: irreversible merge or delete",
        ),
        (
            "components/primitives.rs",
            "ERR_B",
            "danger button: irreversible merge or delete",
        ),
        (
            "components/pipeline.rs",
            "RUN",
            "PipelineGraph: the running bar of the current node, as in the terminal pane",
        ),
        (
            "components/pipeline.rs",
            "WAIT",
            "PipelineGraph: the frame of the node that needs me (pipeline.html .node.cur.wait)",
        ),
        (
            "components/pipeline.rs",
            "ERR",
            "PipelineGraph: the frame of the node that needs me (pipeline.html .node.cur.err)",
        ),
        ("termw/widget.rs", "RUN", "terminal link underline"),
        ("termw/frame.rs", "RUN", "terminal text selection"),
        (
            "views/project.rs",
            "ERR_T",
            "row_menu: Delete… destructive action",
        ),
        ("views/feed/tool.rs", "ERR", "failed tool call output text"),
    ];

    const STATE: &[&str] = &[
        "RUN", "RUN_T", "RUN_B", "WAIT", "WAIT_T", "WAIT_B", "READY", "READY_T", "READY_B", "ERR",
        "ERR_T", "ERR_B", "DONE", "OK",
    ];
    const STATE_OWNERS: &[&str] = &["components/state.rs", "components/blocks.rs"];
    const GH_OWNERS: &[&str] = &["components/pr.rs"];
    const SYN_OWNERS: &[&str] = &[
        "components/diff.rs",
        "components/markdown/render.rs",
        "views/feed/mod.rs",
        "views/feed/markdown.rs",
        "views/feed/highlight.rs",
        "views/feed/diff.rs",
        "views/feed/composer.rs",
        "views/prompt.rs",
    ];
    /// `--ok` ● (system healthy): the header, and since M6 the node marks of NodeHeader,
    /// Step and the node screen (FLEET-DESIGN.md § Components), all through `state::node_mark`.
    const OK_MARK_OWNERS: &[&str] = &[
        "components/state.rs",
        "views/header.rs",
        "views/fleet.rs",
        "views/fleet/node.rs",
        "views/fleet/agents.rs",
        "views/fleet/dialogs.rs",
    ];
    const REMOVED: &[&str] = &[
        "FONT_BOLD",
        "SANS_MEDIUM",
        "S1",
        "S2",
        "S3",
        "S4",
        "S5",
        "S6",
        "S7",
        "S8",
        "S9",
        "S11",
        "S12",
        "PANE",
        "BG",
        "BG_DEEP",
        "BG_RAISE",
        "BG_HOVER",
        "BG_ROW_HOVER",
        "BORDER",
        "BORDER_SOFT",
        "FG_DIM",
        "FG_FAINT",
        "FG_ON_PRIMARY",
        "BLUE",
        "GREEN",
        "RED",
        "YELLOW",
        "ORANGE",
        "CYAN",
        "MAGENTA",
        "BACKDROP",
        "PRESS",
    ];
    /// Removed names that also mean something else in the code: only `theme::X` counts.
    const REMOVED_PREFIXES: &[&str] = &[
        "BLUE_", "GREEN_", "AMBER_", "ORANGE_", "RED_", "VIOLET_", "EDGE_", "PANEL_",
    ];

    fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).expect("crates/ui/src is readable") {
            let p = e.expect("directory entry").path();
            if p.is_dir() {
                rs_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    /// Every symbol the UI source draws is in the embedded Geist: a missing one would come from
    /// a system font and look different per OS. Same scan as `scripts/ui-fonts.sh`; rerun it.
    #[test]
    fn ui_glyphs_are_embedded() {
        let mut files = Vec::new();
        rs_files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        for (i, font) in super::FONTS_SANS.iter().enumerate() {
            let face = ttf_parser::Face::parse(font, 0).expect("embedded font parses");
            for f in &files {
                let src = std::fs::read_to_string(f).expect("source is readable");
                for line in src.lines() {
                    let code = line.split("//").next().unwrap_or_default();
                    for c in code
                        .chars()
                        .filter(|c| (0x2000..0x2E80).contains(&(*c as u32)))
                    {
                        assert!(
                            face.glyph_index(c).is_some(),
                            "FONTS_SANS[{i}] lacks {c:?} ({}): run scripts/ui-fonts.sh",
                            f.display()
                        );
                    }
                }
            }
        }
    }

    fn idents(line: &str) -> impl Iterator<Item = &str> {
        line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
    }

    /// Violations of SYSTEM.md §1 and §1a in one file (`rel` is relative to src).
    fn audit(rel: &str, src: &str) -> Vec<String> {
        let mut out = vec![];
        for (n, line) in src.lines().enumerate() {
            let code = line.split("//").next().unwrap_or(line);
            let ok_mark = code.contains("MarkKind::Ok") || code.contains("NodeTone::Ok");
            if ok_mark && !OK_MARK_OWNERS.contains(&rel) {
                out.push(format!("{rel}:{}: OK mark", n + 1));
            }
            let qualified: Vec<&str> = code
                .split("theme::")
                .skip(1)
                .filter_map(|p| idents(p).next())
                .collect();
            for w in idents(code) {
                let bad = if STATE.contains(&w) {
                    !STATE_OWNERS.contains(&rel)
                } else if w.starts_with("GH_") {
                    !GH_OWNERS.contains(&rel)
                } else if w.starts_with("SYN_") || w.starts_with("DIFF_") {
                    !SYN_OWNERS.contains(&rel)
                } else {
                    qualified.contains(&w)
                        && (REMOVED.contains(&w)
                            || REMOVED_PREFIXES.iter().any(|p| w.starts_with(p)))
                };
                if bad && !EXCEPTIONS.iter().any(|(f, t, _)| *f == rel && *t == w) {
                    out.push(format!("{rel}:{}: {w}", n + 1));
                }
            }
        }
        out
    }

    #[test]
    fn audit_catches_each_rule() {
        assert_eq!(audit("views/rail.rs", "use theme::RUN_T;").len(), 1);
        assert_eq!(audit("views/prs.rs", "c(theme::GH_OPEN)").len(), 1);
        assert_eq!(audit("modal.rs", "x(theme::BORDER)").len(), 1);
        assert_eq!(audit("modal.rs", "x(theme::RED_E)").len(), 1);
        assert!(audit("components/pr.rs", "c(theme::GH_OPEN)").is_empty());
        assert!(audit("components/state.rs", "use theme::RUN_T;").is_empty());
        assert!(audit("views/mod.rs", "Ok(1) // RUN").is_empty());
        assert_eq!(audit("views/rail.rs", "mark(MarkKind::Ok)").len(), 1);
        assert!(audit("views/fleet.rs", "node_mark(NodeTone::Ok)").is_empty());
    }

    /// Hue means state (SYSTEM.md §1), GitHub colours stay in PR components (§1a), and tokens
    /// removed in the B4 cleanup do not return. This file defines them, so it is skipped.
    #[test]
    fn tokens_stay_in_their_owners() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![];
        rs_files(&root, &mut files);
        let mut bad = vec![];
        for p in files {
            let rel = p
                .strip_prefix(&root)
                .expect("file is under src")
                .to_string_lossy()
                .replace('\\', "/");
            if rel != "theme.rs" {
                let src = std::fs::read_to_string(&p).expect("source is readable");
                bad.extend(audit(&rel, &src));
            }
        }
        // the definitions themselves must not come back either
        for line in include_str!("theme.rs").lines() {
            if let Some(name) = line
                .strip_prefix("pub const ")
                .and_then(|l| l.split(':').next())
            {
                if REMOVED.contains(&name) || REMOVED_PREFIXES.iter().any(|p| name.starts_with(p)) {
                    bad.push(format!("theme.rs: {name}"));
                }
            }
        }
        assert!(
            bad.is_empty(),
            "token outside its owner:\n{}",
            bad.join("\n")
        );
    }

    /// Views take colours and text sizes from this module only.
    #[test]
    fn views_have_no_colour_or_text_size_literals() {
        // every view file, found by walking the tree: a module split into files stays audited
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![];
        rs_files(&src.join("views"), &mut files);
        rs_files(&src.join("modal"), &mut files);
        files.push(src.join("modal.rs"));
        files.push(src.join("palette.rs"));
        // colours that are not design tokens by nature: a terminal's own palette (the peek
        // renders it) and a translucent tint of a token
        let exempt = ["views/queue.rs", "views/inspector/preview.rs"];
        let views: Vec<(String, String)> = (files.into_iter())
            .map(|p| {
                let rel = (p.strip_prefix(&src).expect("file is under src"))
                    .to_string_lossy()
                    .replace('\\', "/");
                (
                    rel,
                    std::fs::read_to_string(&p).expect("source is readable"),
                )
            })
            .filter(|(rel, _)| !rel.ends_with("_tests.rs") && !exempt.contains(&rel.as_str()))
            .collect();
        assert!(
            views
                .iter()
                .any(|(rel, _)| rel == "views/files_editor/body.rs"),
            "the walk finds files in view subdirectories"
        );
        let banned = [
            "Color::from_",
            "Color::new(",
            "Color::WHITE",
            "Color::BLACK",
            "Color {",
            ".size(1",
        ];
        let mut bad = vec![];
        for (file, text) in &views {
            for (n, line) in text.lines().enumerate() {
                for b in banned {
                    if line.contains(b) {
                        bad.push(format!("{file}:{}: literal `{b}`", n + 1));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn tab_tag_bg_composites_active_and_inactive() {
        assert!(super::tab_tag_bg(super::TAGS.len() as u8, false).is_none());
        assert!(super::tab_tag_bg(255, true).is_none());
        for i in 0..super::TAGS.len() as u8 {
            let tag = super::TAGS[i as usize];
            let inactive = super::tab_tag_bg(i, false).expect("valid tag");
            let active = super::tab_tag_bg(i, true).expect("valid tag");
            assert_eq!(inactive.a, 1.0);
            assert_eq!(active.a, 1.0);
            assert_eq!(inactive, super::blend(super::CANVAS, tag, 0.16));
            assert_eq!(active, super::blend(super::TERM_BG, tag, 0.24));
            assert_ne!(active, inactive);
        }
    }

    #[test]
    fn tag_color_and_tab_head_bg() {
        assert!(super::tag_color(super::TAGS.len() as u8).is_none());
        assert!(super::tab_head_bg(super::TAGS.len() as u8, super::CANVAS).is_none());
        assert!(super::tab_head_bg(255, super::OVERLAY).is_none());
        for i in 0..super::TAGS.len() as u8 {
            let tag = super::TAGS[i as usize];
            assert_eq!(super::tag_color(i), Some(tag));
            let on_canvas = super::tab_head_bg(i, super::CANVAS).expect("valid tag");
            let on_overlay = super::tab_head_bg(i, super::OVERLAY).expect("valid tag");
            assert_eq!(on_canvas.a, 1.0);
            assert_eq!(on_overlay.a, 1.0);
            assert_eq!(
                on_canvas,
                super::blend(super::CANVAS, tag, super::TAB_HEAD_TINT)
            );
            assert_eq!(
                on_overlay,
                super::blend(super::OVERLAY, tag, super::TAB_HEAD_TINT)
            );
            assert_ne!(on_canvas, on_overlay);
        }
    }
}
