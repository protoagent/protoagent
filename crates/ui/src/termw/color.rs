use iced::Color;

pub fn indexed_color(i: u8) -> Color {
    match i {
        0..=15 => crate::theme::ANSI[i as usize],
        // xterm 6×6×6 color cube: levels 0, 95, 135, 175, 215, 255
        16..=231 => {
            let n = i - 16;
            let lvl = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color::from_rgb8(lvl(n / 36), lvl(n / 6 % 6), lvl(n % 6))
        }
        // 24 grayscale shades: 8, 18, … 238
        _ => {
            let v = 8 + (i - 232) * 10;
            Color::from_rgb8(v, v, v)
        }
    }
}
