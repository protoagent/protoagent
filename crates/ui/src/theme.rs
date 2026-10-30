//! Theme tokens and fonts. B4 tokens are one to one with `:root` in docs/ui/mockup/b4.html
//! (rules: docs/ui/SYSTEM.md §1–3). The older names below them are aliases kept so views
//! compile unchanged until they are restyled.
//! Ни один view не должен содержать цветовых литералов.

use iced::{font, Color, Font};

// ——— B4: surfaces ———
/// behind the app (the gallery strip; mockup `--page`)
pub const PAGE: Color = color(0x0c, 0x0c, 0x0d);
pub const CANVAS: Color = color(0x11, 0x11, 0x13);
pub const RAISED: Color = color(0x18, 0x19, 0x1b);
pub const OVERLAY: Color = color(0x21, 0x22, 0x25);
pub const HOVER: Color = white(0.04);
pub const PRESS: Color = white(0.07);
pub const LINE: Color = color(0x2e, 0x31, 0x35);
pub const LINE_2: Color = color(0x36, 0x3a, 0x3f);
/// decoration only, never text
pub const DECOR: Color = color(0x5a, 0x61, 0x69);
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
pub const GH_PENDING: Color = color(0xd2, 0x99, 0x22);
pub const GH_LINK: Color = color(0x44, 0x93, 0xf8);

// ——— B4: diff, muted so it never reads as a state ———
pub const POS: Color = color(0x6c, 0xc5, 0x96);
pub const NEG: Color = color(0xd9, 0x9a, 0x9a);

// ——— B4: type sizes (weights: SANS 400, SANS_SEMI 600) ———
pub const T_META: f32 = 12.0;
pub const T_BODY: f32 = 13.0;
pub const T_TITLE: f32 = 15.0;
pub const T_PAGE: f32 = 20.0;

// ——— B4: space (`--s1..--s5`; `SP` because `S1..S12` are the Radix colours below) ———
pub const SP1: f32 = 4.0;
pub const SP2: f32 = 8.0;
pub const SP3: f32 = 12.0;
pub const SP4: f32 = 16.0;
pub const SP5: f32 = 24.0;

// ——— B4: radius and height ———
pub const R_S: f32 = 4.0;
pub const R_M: f32 = 6.0;
pub const R_L: f32 = 10.0;
pub const R_PILL: f32 = 999.0;
pub const H_CTL: f32 = 28.0;
pub const H_CTL_S: f32 = 24.0;
pub const H_ROW_C: f32 = 32.0;
pub const H_ROW: f32 = 52.0;

// ——— legacy: Radix slate, mapped onto B4 where a B4 token exists ———
pub const S1: Color = CANVAS;
pub const S2: Color = RAISED;
pub const S3: Color = OVERLAY;
pub const S4: Color = color(0x27, 0x2a, 0x2d);
pub const S5: Color = LINE;
pub const S6: Color = LINE_2;
pub const S7: Color = color(0x43, 0x48, 0x4e);
pub const S8: Color = DECOR;
pub const S9: Color = DONE;
pub const S11: Color = FG_2;
pub const S12: Color = FG;
pub const PANE: Color = TERM_BG;

// ——— legacy: status scales (solid, `_T` text, `_B` background, `_E` edge) ———
pub const BLUE_9: Color = RUN;
pub const BLUE_T: Color = RUN_T;
pub const BLUE_B: Color = RUN_B;
pub const BLUE_E: Color = color(0x10, 0x4d, 0x87);
pub const GREEN_9: Color = OK;
pub const GREEN_T: Color = color(0x3d, 0xd6, 0x8c);
pub const GREEN_B: Color = color(0x13, 0x2d, 0x21);
pub const GREEN_E: Color = color(0x1b, 0x54, 0x3a);
pub const AMBER_9: Color = WAIT;
pub const AMBER_T: Color = WAIT_T;
pub const AMBER_B: Color = WAIT_B;
pub const AMBER_E: Color = color(0x5c, 0x3d, 0x05);
pub const ORANGE_9: Color = READY;
pub const ORANGE_T: Color = READY_T;
pub const ORANGE_B: Color = READY_B;
pub const ORANGE_E: Color = color(0x66, 0x35, 0x0c);
pub const RED_9: Color = ERR;
pub const RED_T: Color = ERR_T;
pub const RED_B: Color = ERR_B;
pub const RED_E: Color = color(0x72, 0x23, 0x2d);
pub const VIOLET_9: Color = color(0x6e, 0x56, 0xcf);
pub const VIOLET_T: Color = color(0xba, 0xa7, 0xff);
pub const VIOLET_B: Color = color(0x29, 0x1f, 0x43);
pub const VIOLET_E: Color = color(0x47, 0x38, 0x76);

// ——— legacy: old semantic names, kept as aliases so views stay untouched ———
pub const BG: Color = CANVAS;
pub const BG_DEEP: Color = RAISED;
pub const BG_RAISE: Color = OVERLAY;
pub const BG_HOVER: Color = HOVER;
pub const BG_ROW_HOVER: Color = HOVER;
pub const BG_CARD_DEFAULT: Color = RUN_B;
pub const BORDER: Color = LINE;
pub const BORDER_SOFT: Color = LINE;

pub const FG_DIM: Color = FG_2;
pub const FG_FAINT: Color = FG_3;
/// text on the primary button (`.btn.primary`: FG background)
pub const FG_ON_PRIMARY: Color = CANVAS;

/// accent (active item bar, focus, card hover)
pub const BLUE: Color = RUN;
pub const GREEN: Color = OK;
pub const RED: Color = ERR_T;
pub const YELLOW: Color = WAIT_T;
pub const ORANGE: Color = READY_T;
pub const CYAN: Color = RUN_T;
/// only used for the merged PR state
pub const MAGENTA: Color = GH_MERGED;

/// рамки чипов/тегов/бейджей; B4 borders are neutral, the blue stays for selection and focus
pub const EDGE_BLUE: Color = BLUE_E;
pub const EDGE_MAGENTA: Color = LINE;
pub const EDGE_YELLOW: Color = LINE;
pub const EDGE_CYAN: Color = BLUE_E;
pub const EDGE_RED: Color = LINE;
pub const EDGE_GREEN: Color = LINE;
/// панели-предупреждения: «daemon down» и «daemon outdated» (mockup `.banner`)
pub const PANEL_RED_BG: Color = ERR_B;
pub const PANEL_RED_EDGE: Color = LINE;
pub const PANEL_YELLOW_BG: Color = WAIT_B;
pub const PANEL_YELLOW_EDGE: Color = LINE;
/// затемнение под палитрой/модалкой
pub const BACKDROP: Color = SCRIM;
/// Claude's terracotta on the agent badge; B4 makes the badge neutral in a later stage
pub const AGENT_CLAUDE: Color = color(0xd9, 0x77, 0x57);
/// text on the Claude agent badge
pub const AGENT_CLAUDE_FG: Color = Color::WHITE;

/// ANSI 0–15 Warp Dark: обычные, затем яркие.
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
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

// ——— fonts, embedded (assets/fonts, OFL): Geist for the UI, JetBrains Mono for
// the terminal, ids, paths, numbers and kbd ———

pub const FONT_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
pub const FONT_BOLD: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf");
pub const FONT_ITALIC: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf");
/// iced picks a weight only if that face is loaded: load every one used (B4: 400 and 600)
pub const FONTS_SANS: [&[u8]; 2] = [
    include_bytes!("../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../assets/fonts/Geist-SemiBold.ttf"),
];

pub const SANS: Font = Font::with_name("Geist");
pub const SANS_SEMI: Font = Font {
    weight: font::Weight::Semibold,
    ..SANS
};
/// legacy weights, mapped onto 600: the Medium and Bold faces are not loaded
pub const SANS_MEDIUM: Font = SANS_SEMI;
pub const BOLD: Font = SANS_SEMI;
pub const MONO: Font = Font::with_name("JetBrains Mono");
/// mono emphasis: the Bold face (`FONT_BOLD`) is the one loaded
pub const MONO_SEMI: Font = Font {
    weight: font::Weight::Bold,
    ..MONO
};
pub const ITALIC: Font = Font {
    style: font::Style::Italic,
    ..MONO
};

/// Плотность интерфейса (прототип: comfortable 18/10/13px, compact 10/6/12px).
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

/// Status dot colour: the five session states (`SessionState::label`; anything else is
/// done), plus "ok" and "restarting" for the daemon and node dots.
pub fn status_color(status: &str) -> Color {
    match status {
        "running" => RUN,
        "waiting" | "restarting" => WAIT,
        "ready" => READY,
        "error" | "failed" | "oom-killed" => ERR,
        "ok" => OK,
        _ => DONE,
    }
}

pub fn is_failed(status: &str) -> bool {
    matches!(status, "failed" | "oom-killed")
}

#[cfg(test)]
mod tests {
    /// Views take colours from this module only. Text sizes are not guarded yet: views still
    /// pass numeric sizes everywhere until they are restyled.
    #[test]
    fn views_have_no_colour_literals() {
        let views = [
            ("header.rs", include_str!("views/header.rs")),
            ("history.rs", include_str!("views/history.rs")),
            ("home.rs", include_str!("views/home.rs")),
            ("inspector.rs", include_str!("views/inspector.rs")),
            ("mod.rs", include_str!("views/mod.rs")),
            ("project.rs", include_str!("views/project.rs")),
            ("rail.rs", include_str!("views/rail.rs")),
            ("terminal.rs", include_str!("views/terminal.rs")),
        ];
        let banned = [
            "Color::from_",
            "Color::new(",
            "Color::WHITE",
            "Color::BLACK",
            "Color {",
        ];
        for (file, src) in views {
            for (n, line) in src.lines().enumerate() {
                for b in banned {
                    assert!(
                        !line.contains(b),
                        "views/{file}:{}: colour literal `{b}`",
                        n + 1
                    );
                }
            }
        }
    }
}
