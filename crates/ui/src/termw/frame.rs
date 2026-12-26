//! What a frame is built from: the viewport copied out of the terminal (`Snapshot`) and
//! cells merged into styled runs (`Run`) with their colors resolved. Used by `gpu`.

use super::{indexed_color, TermShared, BG, FG};
use alacritty_terminal::index::Point as GPoint;
use alacritty_terminal::selection::SelectionRange;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color as VtColor, NamedColor};
use iced::Color;

pub(super) const SELECTION: Color = Color {
    a: 0.32,
    ..crate::theme::RUN
};

/// Viewport cell as parsed: colors resolve outside the lock.
#[derive(Clone, Copy)]
pub(super) struct SnapCell {
    pub(super) point: GPoint,
    pub(super) c: char,
    pub(super) fg: VtColor,
    pub(super) bg: VtColor,
    pub(super) flags: Flags,
}

/// Copy of the visible grid: taken under the `TermShared` lock, the frame is built from it
/// without the lock. The cell buffer is reused between frames.
#[derive(Default)]
pub(super) struct Snapshot {
    pub(super) cells: Vec<SnapCell>,
    pub(super) selection: Option<SelectionRange>,
    pub(super) display_offset: i32,
}

impl Snapshot {
    pub(super) fn capture(&mut self, s: &TermShared, rows: usize) {
        self.cells.clear();
        let Some(term) = s.term() else {
            self.display_offset = 0;
            self.selection = None;
            return;
        };
        let rc = term.renderable_content();
        // a PTY taller than the pane: its top rows fall above row 0 and are skipped
        self.display_offset = rc.display_offset as i32 - s.crop() as i32;
        self.selection = rc.selection;
        for indexed in rc.display_iter {
            let point = indexed.point;
            let vrow = point.line.0 + self.display_offset;
            if vrow < 0 || vrow as usize >= rows {
                continue;
            }
            let cell = indexed.cell;
            self.cells.push(SnapCell {
                point,
                c: cell.c,
                fg: cell.fg,
                bg: cell.bg,
                flags: cell.flags,
            });
        }
    }
}

/// Adjacent cells of one style.
#[derive(Clone, Copy)]
pub(super) struct Run {
    pub(super) col: usize,
    pub(super) len: usize,
    pub(super) fg: Color,
    pub(super) bg: Color,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
}

impl Run {
    /// One-cell run and the character to draw.
    pub(super) fn of(cell: &SnapCell, selection: Option<SelectionRange>) -> (Self, char) {
        let (mut fg, mut bg) = (
            color_of(&cell.fg, true, cell.flags.contains(Flags::DIM)),
            color_of(&cell.bg, false, false),
        );
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if selection.is_some_and(|r| r.contains(cell.point)) {
            bg = blend(bg, SELECTION);
        }
        let c = if cell.flags.contains(Flags::HIDDEN) {
            ' '
        } else {
            cell.c
        };
        let run = Self {
            col: cell.point.column.0,
            len: 1,
            fg,
            bg,
            bold: cell.flags.contains(Flags::BOLD),
            italic: cell.flags.contains(Flags::ITALIC),
            underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
            strike: cell.flags.contains(Flags::STRIKEOUT),
        };
        (run, c)
    }

    /// `next` (one cell) continues this run.
    pub(super) fn joins(&self, next: &Self) -> bool {
        self.fg == next.fg
            && self.bg == next.bg
            && self.bold == next.bold
            && self.italic == next.italic
            && self.underline == next.underline
            && self.strike == next.strike
            && self.col + self.len == next.col
    }
}

pub(super) fn blend(under: Color, over: Color) -> Color {
    let a = over.a;
    Color {
        r: under.r * (1.0 - a) + over.r * a,
        g: under.g * (1.0 - a) + over.g * a,
        b: under.b * (1.0 - a) + over.b * a,
        a: 1.0,
    }
}

pub(super) fn color_of(c: &VtColor, is_fg: bool, dim: bool) -> Color {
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

fn named_color(n: NamedColor, is_fg: bool) -> Color {
    use crate::theme::ANSI;
    use NamedColor::*;
    let dim = |c: Color| Color::from_rgba(c.r * 0.66, c.g * 0.66, c.b * 0.66, c.a);
    match n {
        Foreground | BrightForeground => FG,
        DimForeground => dim(FG),
        Background => {
            if is_fg {
                FG
            } else {
                BG
            }
        }
        Cursor => FG,
        // 0–7 normal, 8–15 bright — same table as indexed colors
        Black => ANSI[0],
        Red => ANSI[1],
        Green => ANSI[2],
        Yellow => ANSI[3],
        Blue => ANSI[4],
        Magenta => ANSI[5],
        Cyan => ANSI[6],
        White => ANSI[7],
        BrightBlack => ANSI[8],
        BrightRed => ANSI[9],
        BrightGreen => ANSI[10],
        BrightYellow => ANSI[11],
        BrightBlue => ANSI[12],
        BrightMagenta => ANSI[13],
        BrightCyan => ANSI[14],
        BrightWhite => ANSI[15],
        DimBlack => dim(ANSI[0]),
        DimRed => dim(ANSI[1]),
        DimGreen => dim(ANSI[2]),
        DimYellow => dim(ANSI[3]),
        DimBlue => dim(ANSI[4]),
        DimMagenta => dim(ANSI[5]),
        DimCyan => dim(ANSI[6]),
        DimWhite => dim(ANSI[7]),
    }
}
