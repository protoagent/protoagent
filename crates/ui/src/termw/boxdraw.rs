//! Box drawing, block elements and powerline separators drawn procedurally at cell size
//! (docs/components/terminal-render.md, phase 4). Font glyphs are shorter than our cells, so
//! `│` broke between rows and `─` left seams between cells; a mask that fills the cell joins
//! its neighbours pixel for pixel.

/// Characters drawn here instead of by the font.
pub fn covers(c: char) -> bool {
    matches!(c as u32, 0x2500..=0x259F | 0xE0B0..=0xE0B3)
}

/// Light stroke width for a cell `cell_w` device px wide: ~1/8 of it, at least one pixel.
/// From the nominal width, the same for every cell: rounded to device pixels cells are 19 or
/// 20 px wide (19.15 on a Retina at 15 px), and a stroke per cell width came out 2 or 3 px,
/// a bump on every sixth cell of a line.
pub fn stroke(cell_w: f32) -> u32 {
    ((cell_w / 8.0).round() as u32).max(1)
}

/// Alpha mask `w × h` for `c` with light strokes `t` px wide (`stroke`), or None when the
/// font should draw it.
pub fn render(c: char, w: u32, h: u32, t: u32) -> Option<Vec<u8>> {
    let mut m = Mask::new(w, h, t);
    match c as u32 {
        0x256D..=0x2570 => m.arc(c),
        0x2571..=0x2573 => m.diagonals(c),
        0x2500..=0x257F => m.lines(arms(c)?),
        0x2580..=0x259F => m.block(c),
        0xE0B0..=0xE0B3 => m.powerline(c),
        _ => return None,
    }
    Some(m.a)
}

/// Line weights of the four arms (left, right, up, down): 0 none, 1 light, 2 heavy, 3 double.
/// Dashed variants are drawn solid.
fn arms(c: char) -> Option<[u8; 4]> {
    const T: [&str; 128] = [
        "1100", "2200", "0011", "0022", "1100", "2200", "0011",
        "0022", // ─━│┃┄┅┆┇
        "1100", "2200", "0011", "0022", "0101", "0201", "0102",
        "0202", // ┈┉┊┋┌┍┎┏
        "1001", "2001", "1002", "2002", "0110", "0210", "0120",
        "0220", // ┐┑┒┓└┕┖┗
        "1010", "2010", "1020", "2020", "0111", "0211", "0121",
        "0112", // ┘┙┚┛├┝┞┟
        "0122", "0221", "0212", "0222", "1011", "2011", "1021",
        "1012", // ┠┡┢┣┤┥┦┧
        "1022", "2021", "2012", "2022", "1101", "2101", "1201",
        "2201", // ┨┩┪┫┬┭┮┯
        "1102", "2102", "1202", "2202", "1110", "2110", "1210",
        "2210", // ┰┱┲┳┴┵┶┷
        "1120", "2120", "1220", "2220", "1111", "2111", "1211",
        "2211", // ┸┹┺┻┼┽┾┿
        "1121", "1112", "1122", "2121", "1221", "2112", "1212",
        "2221", // ╀╁╂╃╄╅╆╇
        "2212", "2122", "1222", "2222", "1100", "2200", "0011",
        "0022", // ╈╉╊╋╌╍╎╏
        "3300", "0033", "0301", "0103", "0303", "3001", "1003",
        "3003", // ═║╒╓╔╕╖╗
        "0310", "0130", "0330", "3010", "1030", "3030", "0311",
        "0133", // ╘╙╚╛╜╝╞╟
        "0333", "3011", "1033", "3033", "3301", "1103", "3303",
        "3310", // ╠╡╢╣╤╥╦╧
        "1130", "3330", "3311", "1133", "3333", "", "", "", // ╨╩╪╫╬╭╮╯
        "", "", "", "", "1000", "0010", "0100", "0001", // ╰╱╲╳╴╵╶╷
        "2000", "0020", "0200", "0002", "1200", "0012", "2100",
        "0021", // ╸╹╺╻╼╽╾╿
    ];
    let s = T.get((c as u32).checked_sub(0x2500)? as usize)?.as_bytes();
    (s.len() == 4).then(|| [s[0] - b'0', s[1] - b'0', s[2] - b'0', s[3] - b'0'])
}

struct Mask {
    w: u32,
    h: u32,
    /// light stroke width
    t: u32,
    a: Vec<u8>,
}

impl Mask {
    fn new(w: u32, h: u32, t: u32) -> Self {
        Self {
            w,
            h,
            t: t.max(1),
            a: vec![0; (w * h) as usize],
        }
    }

    fn light(&self) -> u32 {
        self.t
    }

    fn fill(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, alpha: u8) {
        for y in y0..y1.min(self.h) {
            for x in x0..x1.min(self.w) {
                let p = &mut self.a[(y * self.w + x) as usize];
                *p = (*p).max(alpha);
            }
        }
    }

    /// Antialiased fill: 4×4 samples per pixel of `inside(x, y)` in pixel coordinates.
    fn shape(&mut self, inside: impl Fn(f32, f32) -> bool) {
        for y in 0..self.h {
            for x in 0..self.w {
                let mut n = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let (fx, fy) = (
                            x as f32 + (sx as f32 + 0.5) / 4.0,
                            y as f32 + (sy as f32 + 0.5) / 4.0,
                        );
                        n += inside(fx, fy) as u32;
                    }
                }
                let p = &mut self.a[(y * self.w + x) as usize];
                *p = (*p).max((n * 255 / 16) as u8);
            }
        }
    }

    /// Band of width `t` centred in `len`: [start, start + t).
    fn center(len: u32, t: u32) -> u32 {
        len.saturating_sub(t) / 2
    }

    fn lines(&mut self, [l, r, u, d]: [u8; 4]) {
        let t1 = self.light();
        let width = |weight: u8| if weight == 2 { t1 * 2 } else { t1 };
        // horizontal arms: band(s) around the vertical centre, reaching past the centre column
        let h_arm = |m: &mut Mask, weight: u8, left: bool| {
            if weight == 0 {
                return;
            }
            let t = width(weight);
            let cx = Self::center(m.w, t1 * if u == 3 || d == 3 { 3 } else { 1 });
            let span_end = m.w - cx; // far edge of the vertical stroke(s)
            let (x0, x1) = if left { (0, span_end) } else { (cx, m.w) };
            for y0 in m.bands(weight, t, m.h) {
                m.fill(x0, y0, x1, y0 + t, 255);
            }
        };
        let v_arm = |m: &mut Mask, weight: u8, up: bool| {
            if weight == 0 {
                return;
            }
            let t = width(weight);
            let cy = Self::center(m.h, t1 * if l == 3 || r == 3 { 3 } else { 1 });
            let span_end = m.h - cy;
            let (y0, y1) = if up { (0, span_end) } else { (cy, m.h) };
            for x0 in m.bands(weight, t, m.w) {
                m.fill(x0, y0, x0 + t, y1, 255);
            }
        };
        h_arm(self, l, true);
        h_arm(self, r, false);
        v_arm(self, u, true);
        v_arm(self, d, false);
    }

    /// Start offsets of the band(s) for a stroke across `len`: one centred band, or two for a
    /// double line with a gap of one light width between them.
    fn bands(&self, weight: u8, t: u32, len: u32) -> Vec<u32> {
        let c = Self::center(len, t);
        if weight == 3 {
            vec![c.saturating_sub(t), c + t]
        } else {
            vec![c]
        }
    }

    /// Rounded corner ╭╮╯╰: a quarter ring through the cell centre, joined by straight
    /// pieces to the edges where the light lines of the neighbours continue.
    fn arc(&mut self, c: char) {
        let t = self.light() as f32;
        let (w, h) = (self.w as f32, self.h as f32);
        // centres of the light horizontal / vertical strokes, exactly as `lines` places them
        let fx = Self::center(self.w, self.light()) as f32 + t / 2.0;
        let fy = Self::center(self.h, self.light()) as f32 + t / 2.0;
        // ╭ goes right and down; the others mirror it
        let (right, down) = match c {
            '╭' => (true, true),
            '╮' => (false, true),
            '╯' => (false, false),
            _ => (true, false),
        };
        let rx = if right { w - fx } else { fx };
        let ry = if down { h - fy } else { fy };
        let r = rx.min(ry);
        let ox = if right { fx + r } else { fx - r };
        let oy = if down { fy + r } else { fy - r };
        self.shape(|x, y| {
            let in_quadrant =
                (if right { x <= ox } else { x >= ox }) && (if down { y <= oy } else { y >= oy });
            let ring =
                in_quadrant && (((x - ox).powi(2) + (y - oy).powi(2)).sqrt() - r).abs() <= t / 2.0;
            // straight continuations beyond the ring to the cell edges
            let horiz = (y - fy).abs() <= t / 2.0 && if right { x >= ox } else { x <= ox };
            let vert = (x - fx).abs() <= t / 2.0 && if down { y >= oy } else { y <= oy };
            ring || horiz || vert
        });
    }

    fn diagonals(&mut self, c: char) {
        let t = self.light() as f32;
        let (w, h) = (self.w as f32, self.h as f32);
        let len = (w * w + h * h).sqrt();
        // distance from (x, y) to the line through the two corners
        let rising = move |x: f32, y: f32| ((h - y) * w - x * h).abs() / len <= t / 2.0;
        let falling = move |x: f32, y: f32| (y * w - x * h).abs() / len <= t / 2.0;
        match c {
            '╱' => self.shape(rising),
            '╲' => self.shape(falling),
            _ => self.shape(|x, y| rising(x, y) || falling(x, y)),
        }
    }

    fn block(&mut self, c: char) {
        let (w, h) = (self.w, self.h);
        let eighth_h = |n: u32| (h * n + 4) / 8;
        let eighth_w = |n: u32| (w * n + 4) / 8;
        let (hw, hh) = (w / 2, h / 2);
        match c as u32 {
            0x2580 => self.fill(0, 0, w, hh, 255), // ▀
            n @ 0x2581..=0x2588 => self.fill(0, h - eighth_h(n - 0x2580), w, h, 255), // ▁…█
            n @ 0x2589..=0x258F => self.fill(0, 0, eighth_w(0x2590 - n), h, 255), // ▉…▏
            0x2590 => self.fill(hw, 0, w, h, 255), // ▐
            n @ 0x2591..=0x2593 => self.fill(0, 0, w, h, ((n - 0x2590) * 64) as u8), // ░▒▓
            0x2594 => self.fill(0, 0, w, eighth_h(1), 255), // ▔
            0x2595 => self.fill(w - eighth_w(1), 0, w, h, 255), // ▕
            n => {
                // quadrants ▖▗▘▙▚▛▜▝▞▟: bits upper-left, upper-right, lower-left, lower-right
                const Q: [u8; 10] = [
                    0b0010, 0b0001, 0b1000, 0b1011, 0b1001, 0b1110, 0b1101, 0b0100, 0b0110, 0b0111,
                ];
                let q = Q[(n - 0x2596) as usize];
                for (bit, (x0, y0, x1, y1)) in [
                    (0b1000, (0, 0, hw, hh)),
                    (0b0100, (hw, 0, w, hh)),
                    (0b0010, (0, hh, hw, h)),
                    (0b0001, (hw, hh, w, h)),
                ] {
                    if q & bit != 0 {
                        self.fill(x0, y0, x1, y1, 255);
                    }
                }
            }
        }
    }

    fn powerline(&mut self, c: char) {
        let (w, h) = (self.w as f32, self.h as f32);
        let t = self.light() as f32;
        // fraction across the cell toward the tip at mid-height
        let reach = move |y: f32| 1.0 - (2.0 * y / h - 1.0).abs();
        match c {
            '\u{E0B0}' => self.shape(|x, y| x <= reach(y) * w),
            '\u{E0B2}' => self.shape(|x, y| w - x <= reach(y) * w),
            '\u{E0B1}' => self.shape(|x, y| (x - reach(y) * w).abs() <= t),
            _ => self.shape(|x, y| (w - x - reach(y) * w).abs() <= t),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 9;
    const H: u32 = 21;
    const T: u32 = 1;

    fn col(m: &[u8], x: u32) -> Vec<u8> {
        (0..H).map(|y| m[(y * W + x) as usize]).collect()
    }

    fn row(m: &[u8], y: u32) -> Vec<u8> {
        (0..W).map(|x| m[(y * W + x) as usize]).collect()
    }

    #[test]
    fn lines_reach_the_cell_edges() {
        let h = render('─', W, H, T).unwrap();
        // the same rows are lit at both edges: neighbours join without a seam
        assert_eq!(col(&h, 0), col(&h, W - 1));
        assert!(col(&h, 0).contains(&255));
        let v = render('│', W, H, T).unwrap();
        assert_eq!(row(&v, 0), row(&v, H - 1));
        assert!(row(&v, 0).contains(&255));
    }

    #[test]
    fn corners_join_straight_lines() {
        let h = render('─', W, H, T).unwrap();
        let v = render('│', W, H, T).unwrap();
        for c in ['┌', '╭'] {
            let m = render(c, W, H, T).unwrap();
            assert_eq!(col(&m, W - 1), col(&h, W - 1), "{c}: right edge = ─");
            assert_eq!(row(&m, H - 1), row(&v, H - 1), "{c}: bottom edge = │");
        }
    }

    #[test]
    fn blocks_and_fallthrough() {
        assert!(render('█', W, H, T).unwrap().iter().all(|&a| a == 255));
        let half = render('▀', W, H, T).unwrap();
        assert_eq!(row(&half, 0), vec![255; W as usize]);
        assert_eq!(row(&half, H - 1), vec![0; W as usize]);
        assert!(render('a', W, H, T).is_none());
        assert!(render('⏺', W, H, T).is_none());
    }

    /// Cells of one row are 19 or 20 device px wide: a line must sit on the same rows in both.
    #[test]
    fn a_line_does_not_bump_in_a_wider_cell() {
        let t = stroke(19.15);
        let lit = |w: u32| {
            let m = render('─', w, 40, t).unwrap();
            (0..40).map(|y| m[(y * w) as usize]).collect::<Vec<u8>>()
        };
        assert_eq!(lit(19), lit(20));
        assert_eq!(lit(19).iter().filter(|&&a| a == 255).count(), 2);
    }
}
