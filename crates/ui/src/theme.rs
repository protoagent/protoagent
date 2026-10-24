//! Токены Tokyo Night (прототип docs/ui/prototype.html, 1:1).
//! Ни один view не должен содержать цветовых литералов.

use iced::Color;

pub const BG: Color = color(0x16, 0x16, 0x1e);
pub const BG_DEEP: Color = color(0x13, 0x13, 0x1a);
pub const BG_RAISE: Color = color(0x1e, 0x21, 0x30);
pub const BG_HOVER: Color = color(0x24, 0x28, 0x3b);
pub const BORDER: Color = color(0x29, 0x2e, 0x42);

pub const FG: Color = color(0xc0, 0xca, 0xf5);
pub const FG_DIM: Color = color(0x7c, 0x7f, 0x9e);
pub const FG_FAINT: Color = color(0x56, 0x5f, 0x89);

pub const BLUE: Color = color(0x7a, 0xa2, 0xf7);
pub const GREEN: Color = color(0x9e, 0xce, 0x6a);
pub const RED: Color = color(0xf7, 0x76, 0x8e);
pub const YELLOW: Color = color(0xe0, 0xaf, 0x68);
pub const ORANGE: Color = color(0xff, 0x9e, 0x64);
pub const CYAN: Color = color(0x7d, 0xcf, 0xf7);
pub const MAGENTA: Color = color(0xbb, 0x9a, 0xf7);

const fn color(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

/// Плотность интерфейса.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

impl Density {
    pub fn pad(self) -> f32 {
        match self {
            Density::Compact => 12.0,
            Density::Comfortable => 18.0,
        }
    }
    pub fn font(self) -> f32 {
        match self {
            Density::Compact => 13.0,
            Density::Comfortable => 14.0,
        }
    }
    pub fn font_title(self) -> f32 {
        match self {
            Density::Compact => 18.0,
            Density::Comfortable => 20.0,
        }
    }
    pub fn toggle(self) -> Density {
        match self {
            Density::Compact => Density::Comfortable,
            Density::Comfortable => Density::Compact,
        }
    }
}

/// Статусная точка + текст статуса.
pub fn status_dot(status: &str) -> (&'static str, Color) {
    match status {
        "running" => ("●", GREEN),
        "failed" | "oom-killed" => ("●", RED),
        "restarting" => ("●", YELLOW),
        "runaway" => ("●", ORANGE),
        _ => ("○", FG_FAINT),
    }
}

pub fn status_label(status: &str) -> String {
    status.to_string()
}
