//! Токены темы (Warp Dark; раскладка — по прототипу docs/ui/prototype.html) и шрифты.
//! Ни один view не должен содержать цветовых литералов.

use iced::{font, Color, Font};

// Палитра Warp Dark (снята со скриншота Warp): почти чёрный контент,
// панели чуть светлее, бирюзовый акцент курсора. Имена токенов — как в
// прототипе (`BLUE` = акцент), чтобы виды не зависели от конкретной темы.
pub const BG: Color = color(0x05, 0x05, 0x05);
pub const BG_DEEP: Color = color(0x11, 0x11, 0x11);
pub const BG_RAISE: Color = color(0x1c, 0x1c, 0x1c);
pub const BG_HOVER: Color = color(0x2a, 0x2a, 0x2a);
pub const BG_ROW_HOVER: Color = color(0x14, 0x14, 0x14);
pub const BG_CARD_DEFAULT: Color = color(0x16, 0x1d, 0x21);
pub const BORDER: Color = color(0x2a, 0x2a, 0x2a);
pub const BORDER_SOFT: Color = color(0x1e, 0x1e, 0x1e);

pub const FG: Color = color(0xf1, 0xf1, 0xf1);
pub const FG_DIM: Color = color(0x9c, 0x9c, 0x9c);
pub const FG_FAINT: Color = color(0x6b, 0x6b, 0x6b);
/// текст на акцентной (primary) кнопке
pub const FG_ON_PRIMARY: Color = BG;

/// акцент (кнопки, активное, ссылки) — бирюзовый курсор Warp
pub const BLUE: Color = color(0x19, 0xaa, 0xd8);
pub const GREEN: Color = color(0xb4, 0xfa, 0x72);
pub const RED: Color = color(0xff, 0x82, 0x72);
pub const YELLOW: Color = color(0xf2, 0xd0, 0x6b);
pub const ORANGE: Color = color(0xd9, 0x77, 0x57);
pub const CYAN: Color = color(0xa5, 0xd5, 0xfe);
pub const MAGENTA: Color = color(0xff, 0x8f, 0xfd);

/// рамки чипов/тегов/бейджей (тёмные версии акцентов)
pub const EDGE_BLUE: Color = color(0x15, 0x48, 0x5c);
pub const EDGE_MAGENTA: Color = color(0x4d, 0x2a, 0x4c);
pub const EDGE_YELLOW: Color = color(0x4a, 0x42, 0x24);
pub const EDGE_CYAN: Color = color(0x26, 0x3f, 0x56);
pub const EDGE_RED: Color = color(0x5a, 0x2c, 0x2a);
pub const EDGE_GREEN: Color = color(0x34, 0x45, 0x2a);
/// панели-предупреждения: «daemon down» и «daemon outdated»
pub const PANEL_RED_BG: Color = color(0x1f, 0x0f, 0x0e);
pub const PANEL_RED_EDGE: Color = color(0x5a, 0x2c, 0x2a);
pub const PANEL_YELLOW_BG: Color = color(0x1d, 0x1a, 0x0d);
pub const PANEL_YELLOW_EDGE: Color = color(0x4a, 0x42, 0x24);
/// затемнение под палитрой/модалкой
pub const BACKDROP: Color = Color {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.72,
};

/// Терминал: фон и текст Warp Dark.
pub const TERM_BG: Color = BG;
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

// ——— шрифты: JetBrains Mono, вшит в бинарь (assets/fonts, OFL) ———

pub const FONT_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
pub const FONT_BOLD: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf");
pub const FONT_ITALIC: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf");

pub const MONO: Font = Font::with_name("JetBrains Mono");
pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..MONO
};
pub const ITALIC: Font = Font {
    style: font::Style::Italic,
    ..MONO
};

/// Масштаб всего окна: шрифты и отступы прототипа × 1.15.
pub const UI_SCALE: f64 = 1.15;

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

/// Цвет статусной точки (прототип `.dot.*`).
pub fn status_color(status: &str) -> Color {
    match status {
        "running" => GREEN,
        "working" => BLUE,
        "failed" | "oom-killed" => RED,
        "restarting" => YELLOW,
        "runaway" => ORANGE,
        _ => FG_FAINT,
    }
}

pub fn is_failed(status: &str) -> bool {
    matches!(status, "failed" | "oom-killed")
}
