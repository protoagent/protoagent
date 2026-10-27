//! Theme tokens (Radix slate + status scales, from `:root` in docs/ui/mockup/b2.html) and fonts.
//! Ни один view не должен содержать цветовых литералов.

use iced::{font, Color, Font};

// ——— Radix slate (dark): S1 app background … S12 primary text ———
pub const S1: Color = color(0x11, 0x11, 0x13);
pub const S2: Color = color(0x18, 0x19, 0x1b);
pub const S3: Color = color(0x21, 0x22, 0x25);
pub const S4: Color = color(0x27, 0x2a, 0x2d);
pub const S5: Color = color(0x2e, 0x31, 0x35);
pub const S6: Color = color(0x36, 0x3a, 0x3f);
pub const S7: Color = color(0x43, 0x48, 0x4e);
pub const S8: Color = color(0x5a, 0x61, 0x69);
pub const S9: Color = color(0x69, 0x6e, 0x77);
pub const S11: Color = color(0xb0, 0xb4, 0xba);
pub const S12: Color = color(0xed, 0xee, 0xf0);
/// terminal pane background (mockup `.pane`)
pub const PANE: Color = color(0x0b, 0x0b, 0x0c);

// ——— status scales: solid (dot), `_T` text, `_B` background, `_E` edge ———
pub const BLUE_9: Color = color(0x00, 0x90, 0xff);
pub const BLUE_T: Color = color(0x70, 0xb8, 0xff);
pub const BLUE_B: Color = color(0x0d, 0x28, 0x47);
pub const BLUE_E: Color = color(0x10, 0x4d, 0x87);
pub const GREEN_9: Color = color(0x30, 0xa4, 0x6c);
pub const GREEN_T: Color = color(0x3d, 0xd6, 0x8c);
pub const GREEN_B: Color = color(0x13, 0x2d, 0x21);
pub const GREEN_E: Color = color(0x1b, 0x54, 0x3a);
pub const AMBER_9: Color = color(0xff, 0xc5, 0x3d);
pub const AMBER_T: Color = color(0xff, 0xca, 0x16);
pub const AMBER_B: Color = color(0x30, 0x20, 0x08);
pub const AMBER_E: Color = color(0x5c, 0x3d, 0x05);
pub const ORANGE_9: Color = color(0xf7, 0x6b, 0x15);
pub const ORANGE_T: Color = color(0xff, 0x80, 0x1f);
pub const ORANGE_B: Color = color(0x33, 0x1e, 0x0b);
pub const ORANGE_E: Color = color(0x66, 0x35, 0x0c);
pub const RED_9: Color = color(0xe5, 0x48, 0x4d);
pub const RED_T: Color = color(0xff, 0x95, 0x92);
pub const RED_B: Color = color(0x3b, 0x12, 0x19);
pub const RED_E: Color = color(0x72, 0x23, 0x2d);
pub const VIOLET_9: Color = color(0x6e, 0x56, 0xcf);
pub const VIOLET_T: Color = color(0xba, 0xa7, 0xff);
pub const VIOLET_B: Color = color(0x29, 0x1f, 0x43);
pub const VIOLET_E: Color = color(0x47, 0x38, 0x76);

// ——— old names, kept as aliases so views stay untouched ———
pub const BG: Color = S1;
pub const BG_DEEP: Color = S2;
pub const BG_RAISE: Color = S3;
pub const BG_HOVER: Color = S4;
pub const BG_ROW_HOVER: Color = S2;
pub const BG_CARD_DEFAULT: Color = BLUE_B;
pub const BORDER: Color = S4;
pub const BORDER_SOFT: Color = S3;

pub const FG: Color = S12;
pub const FG_DIM: Color = S11;
pub const FG_FAINT: Color = S8;
/// text on the primary button (`.btn.primary`: S12 background)
pub const FG_ON_PRIMARY: Color = S1;

/// accent (active item bar, focus, card hover)
pub const BLUE: Color = BLUE_9;
pub const GREEN: Color = GREEN_T;
pub const RED: Color = RED_T;
pub const YELLOW: Color = AMBER_T;
pub const ORANGE: Color = ORANGE_T;
pub const CYAN: Color = BLUE_T;
pub const MAGENTA: Color = VIOLET_T;

/// рамки чипов/тегов/бейджей
pub const EDGE_BLUE: Color = BLUE_E;
pub const EDGE_MAGENTA: Color = VIOLET_E;
pub const EDGE_YELLOW: Color = AMBER_E;
pub const EDGE_CYAN: Color = BLUE_E;
pub const EDGE_RED: Color = RED_E;
pub const EDGE_GREEN: Color = GREEN_E;
/// панели-предупреждения: «daemon down» и «daemon outdated»
pub const PANEL_RED_BG: Color = RED_B;
pub const PANEL_RED_EDGE: Color = RED_E;
pub const PANEL_YELLOW_BG: Color = AMBER_B;
pub const PANEL_YELLOW_EDGE: Color = AMBER_E;
/// затемнение под палитрой/модалкой
pub const BACKDROP: Color = Color {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.72,
};

/// Терминал: фон панели макета, текст Warp Dark.
pub const TERM_BG: Color = PANE;
pub const TERM_FG: Color = color(0xff, 0xff, 0xff);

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
/// iced picks a weight only if that face is loaded: load every one used
pub const FONTS_SANS: [&[u8]; 4] = [
    include_bytes!("../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../assets/fonts/Geist-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Geist-Bold.ttf"),
];

pub const SANS: Font = Font::with_name("Geist");
pub const SANS_MEDIUM: Font = Font {
    weight: font::Weight::Medium,
    ..SANS
};
pub const SANS_SEMI: Font = Font {
    weight: font::Weight::Semibold,
    ..SANS
};
pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..SANS
};
pub const MONO: Font = Font::with_name("JetBrains Mono");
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

/// Status dot colour (mockup b2 `.dot.*`): the five session states (`data::session_state`),
/// plus "ok" (green) and "restarting" (amber) for the daemon and node dots.
pub fn status_color(status: &str) -> Color {
    match status {
        "running" => BLUE_9,
        "waiting" | "restarting" => AMBER_9,
        "review" => ORANGE_9,
        "error" | "failed" | "oom-killed" => RED_9,
        "ok" => GREEN_9,
        _ => S8,
    }
}

pub fn is_failed(status: &str) -> bool {
    matches!(status, "failed" | "oom-killed")
}
