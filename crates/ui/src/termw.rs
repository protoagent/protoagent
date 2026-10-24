//! Встроенный терминал: alacritty_terminal + рендер в iced canvas.
#![allow(dead_code)]
#![allow(unused_imports)]
#![allow(unused_variables)]
#![allow(non_snake_case)]

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as TermConfig, Term};
use alacritty_terminal::vte::ansi::{Color as VtColor, NamedColor, Processor};
use iced::widget::canvas;
use iced::{Color, Point, Rectangle, Size};
use std::sync::{Arc, Mutex};

pub const FONT_SIZE: f32 = 14.0;
pub const STREAM_CHANNEL_ID: usize = 77;
pub const CELL_W: f32 = 9.0;
pub const CELL_H: f32 = 19.0;

const fn rgb8(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}
const BG: Color = rgb8(0x10, 0x10, 0x18);
const FG: Color = rgb8(0xc8, 0xca, 0xf5);

#[derive(Default)]
pub struct NoListener;
impl EventListener for NoListener {}
impl alacritty_terminal::vte::ansi::Timeout for NoListener {
    fn set_timeout(&mut self, _duration: std::time::Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
pub struct Dim {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for Dim {
    fn total_lines(&self) -> usize {
        self.rows * 2
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Общее состояние терминала.
pub struct TermShared {
    pub term: Term<NoListener>,
    parser: Processor<NoListener>,
    pub dim: Dim,
}

impl TermShared {
    pub fn new(cols: usize, rows: usize) -> Self {
        let dim = Dim { cols, rows };
        let term = Term::new(TermConfig::default(), &dim, NoListener);
        Self {
            term,
            parser: Processor::new(),
            dim,
        }
    }

    pub fn feed(&mut self, data: &[u8]) {
        self.parser.advance(&mut self.term, data);
    }

    pub fn scroll_display(&mut self, lines: i32) {
        use alacritty_terminal::grid::Scroll;
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.dim = Dim { cols, rows };
        self.term.resize(Dim { cols, rows });
    }

    pub fn cols(&self) -> usize {
        self.dim.cols
    }

    pub fn rows(&self) -> usize {
        self.dim.rows
    }
}

// ——— Виджет ———

#[derive(Debug, Clone)]
pub enum TermWidgetMsg {
    Scroll(i32),
}

#[derive(Clone)]
pub struct TerminalWidget {
    pub shared: Arc<Mutex<TermShared>>,
}

impl TerminalWidget {
    pub fn new(shared: Arc<Mutex<TermShared>>) -> Self {
        Self { shared }
    }
}

#[derive(Default)]
pub struct WidgetState;

impl<M: 'static + From<TermWidgetMsg>> canvas::Program<M> for TerminalWidget {
    type State = WidgetState;

    fn update(
        &self,
        _state: &mut Self::State,
        event: canvas::Event,
        _bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> (canvas::event::Status, Option<M>) {
        if let canvas::Event::Mouse(iced::mouse::Event::WheelScrolled { delta }) = event {
            let lines = match delta {
                iced::mouse::ScrollDelta::Lines { y, .. } => y as i32,
                iced::mouse::ScrollDelta::Pixels { y, .. } => (y / CELL_H) as i32,
            };
            if lines != 0 {
                return (
                    canvas::event::Status::Captured,
                    Some(M::from(TermWidgetMsg::Scroll(lines))),
                );
            }
            return (canvas::event::Status::Ignored, None);
        }
        (canvas::event::Status::Ignored, None)
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        frame.fill_rectangle(Point::ORIGIN, bounds.size(), BG);

        let shared = self.shared.lock().unwrap();
        let rc = shared.term.renderable_content();
        let rows = shared.rows().min((bounds.height / CELL_H) as usize + 1);
        let display_offset = rc.display_offset;

        struct Run {
            col: usize,
            len: usize,
            text: String,
            fg: Color,
            bg: Color,
        }
        let mut bg_rects: Vec<(Point, Size, Color)> = Vec::new();
        let mut texts: Vec<canvas::Text> = Vec::new();

        // Идём строками видимой области через display_iter.
        let mut cur: Option<(i32, Vec<Run>)> = None; // текущая строка (line.0) и её runs
        let mut flush = |line_no: i32,
                         runs: &mut Vec<Run>,
                         texts: &mut Vec<canvas::Text>,
                         bg_rects: &mut Vec<(Point, Size, Color)>| {
            for run in runs.iter() {
                let pos = Point::new(run.col as f32 * CELL_W, line_no as f32 * CELL_H);
                if run.bg != BG {
                    bg_rects.push((pos, Size::new(run.len as f32 * CELL_W, CELL_H), run.bg));
                }
                if !run.text.trim().is_empty() {
                    texts.push(canvas::Text {
                        content: run.text.clone(),
                        position: pos,
                        color: run.fg,
                        size: iced::Pixels(FONT_SIZE),
                        font: iced::Font::MONOSPACE,
                        line_height: iced::widget::text::LineHeight::Absolute(iced::Pixels(CELL_H)),
                        shaping: iced::widget::text::Shaping::Basic,
                        ..Default::default()
                    });
                }
            }
            let _ = line_no;
        };
        let _ = &mut flush;

        for indexed in rc.display_iter {
            let line = indexed.point.line;
            let col = indexed.point.column.0;
            if line.0 < 0 {
                continue;
            }
            let viewport_row = (line.0 + display_offset as i32) as usize;
            if viewport_row >= rows {
                continue;
            }

            // сброс накопленной строки при смене строки
            let line_changed = match &cur {
                Some((l, _)) => *l != line.0,
                None => false,
            };
            if line_changed {
                if let Some((l, mut runs)) = cur.take() {
                    flush(l, &mut runs, &mut texts, &mut bg_rects);
                }
                cur = Some((line.0, Vec::new()));
            }
            if cur.is_none() {
                cur = Some((line.0, Vec::new()));
            }
            let runs = &mut cur.as_mut().unwrap().1;

            let cell = indexed.cell;
            if cell.flags.contains(Flags::HIDDEN) {
                continue;
            }
            let fg = color_of(&cell.fg, true, cell.flags.contains(Flags::DIM));
            let bg = color_of(&cell.bg, false, false);

            match runs.last_mut() {
                Some(run) if run.fg == fg && run.bg == bg && run.col + run.len == col => {
                    run.text.push(cell.c);
                    run.len += 1;
                }
                _ => {
                    runs.push(Run {
                        col,
                        len: 1,
                        text: cell.c.to_string(),
                        fg,
                        bg,
                    });
                }
            }
        }
        // последняя строка
        if let Some((l, mut runs)) = cur.take() {
            flush(l, &mut runs, &mut texts, &mut bg_rects);
        }

        for (pos, size, color) in bg_rects {
            frame.fill_rectangle(pos, size, color);
        }
        for t in texts {
            frame.fill_text(t);
        }

        // курсор
        let cp = rc.cursor.point;
        let cl = cp.line.0 + display_offset as i32;
        if cl >= 0 && (cl as usize) < rows {
            frame.fill_rectangle(
                Point::new(cp.column.0 as f32 * CELL_W, cl as f32 * CELL_H),
                Size::new(CELL_W, CELL_H),
                Color::from_rgba(0.78, 0.79, 0.96, 0.35),
            );
        }

        vec![frame.into_geometry()]
    }
}

fn color_of(c: &VtColor, is_fg: bool, dim: bool) -> Color {
    let base = match c {
        VtColor::Named(n) => named_color(*n, is_fg),
        VtColor::Spec(rgb) => Color::from_rgb8(rgb.r, rgb.g, rgb.b),
        VtColor::Indexed(i) => indexed_color(*i),
    };
    if dim {
        Color::from_rgba(base.r * 0.6, base.g * 0.6, base.b * 0.6, base.a)
    } else {
        base
    }
}

fn indexed_color(i: u8) -> Color {
    let table: [(u8, u8, u8); 16] = [
        (0x41, 0x48, 0x68),
        (0xf7, 0x76, 0x8e),
        (0x9e, 0xce, 0x6a),
        (0xe0, 0xaf, 0x68),
        (0x7a, 0xa2, 0xf7),
        (0xbb, 0x9a, 0xf7),
        (0x0d, 0xbc, 0xc9),
        (0xa9, 0xb1, 0xd6),
        (0x41, 0x48, 0x68),
        (0xff, 0x7a, 0x93),
        (0xb9, 0xf2, 0x7c),
        (0xff, 0x9e, 0x64),
        (0x7d, 0xa6, 0xff),
        (0xbb, 0x9a, 0xf7),
        (0x0d, 0xbc, 0xc9),
        (0xc0, 0xca, 0xf5),
    ];
    if i < 16 {
        let (r, g, b) = table[i as usize];
        Color::from_rgb8(r, g, b)
    } else {
        let v = 8 + (i as u32 - 16) * 10;
        Color::from_rgb8(v as u8, v as u8, v as u8)
    }
}

fn named_color(n: NamedColor, is_fg: bool) -> Color {
    use NamedColor::*;
    match n {
        Foreground | BrightForeground | DimForeground => FG,
        Background | DimBlack if !is_fg => BG,
        Black => Color::from_rgb8(0x41, 0x48, 0x68),
        Red => Color::from_rgb8(0xf7, 0x76, 0x8e),
        Green => Color::from_rgb8(0x9e, 0xce, 0x6a),
        Yellow => Color::from_rgb8(0xe0, 0xaf, 0x68),
        Blue => Color::from_rgb8(0x7a, 0xa2, 0xf7),
        Magenta => Color::from_rgb8(0xbb, 0x9a, 0xf7),
        Cyan => Color::from_rgb8(0x0d, 0xbc, 0xc9),
        White => Color::from_rgb8(0xa9, 0xb1, 0xd6),
        BrightBlack => Color::from_rgb8(0x1e, 0x1e, 0x2a),
        BrightRed => Color::from_rgb8(0xff, 0x7a, 0x93),
        BrightGreen => Color::from_rgb8(0xb9, 0xf2, 0x7c),
        BrightYellow => Color::from_rgb8(0xff, 0x9e, 0x64),
        BrightBlue => Color::from_rgb8(0x7d, 0xa6, 0xff),
        BrightMagenta => Color::from_rgb8(0xbb, 0x9a, 0xf7),
        BrightCyan => Color::from_rgb8(0x0d, 0xbc, 0xc9),
        BrightWhite => Color::from_rgb8(0xc0, 0xca, 0xf5),
        Cursor | DimRed | DimGreen | DimYellow | DimBlue | DimMagenta | DimCyan | DimWhite => {
            if is_fg {
                FG
            } else {
                BG
            }
        }
        BrightBackground if !is_fg => BG,
        BrightBackground => FG,
    }
}
