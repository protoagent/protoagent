//! Terminal state of a session kept by the daemon, so a client that attaches gets the screen
//! as it is now instead of a replay of the log tail.
//!
//! Replaying the last 512 KB started mid-screen (garbage until the agent repainted) and lost
//! the modes the agent set at startup — a TUI then ignored the wheel and clicks. The snapshot
//! is a stream of escape sequences that puts a blank terminal into the same state: modes,
//! history, screen cells with their colours, cursor and pen. Clients feed it like any output.

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Timeout};
use protoagent_protocol::{ScreenLine, Segment, TermColor};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// History lines kept for the snapshot; the full history stays in the log. A cell is ~24 B,
/// so 1000 lines of 300 columns are ~7 MB per session at most (rows are allocated lazily).
const HISTORY: usize = 1000;

/// Synchronized output (DEC 2026) is applied as it arrives: a snapshot taken mid-update would
/// otherwise miss bytes the parser buffered, and the client would never get them.
#[derive(Default)]
struct NoSync;

impl Timeout for NoSync {
    fn set_timeout(&mut self, _: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Remembers a bell (BEL outside a sequence; a BEL that ends an OSC is not one).
#[derive(Clone, Default)]
struct Bell(Arc<AtomicBool>);

impl EventListener for Bell {
    fn send_event(&self, event: Event) {
        if let Event::Bell = event {
            self.0.store(true, Ordering::Relaxed);
        }
    }
}

pub struct Screen {
    term: Term<Bell>,
    parser: Processor<NoSync>,
    bell: Bell,
}

impl Screen {
    pub fn new(cols: u16, rows: u16) -> Self {
        let size = Size {
            cols: cols.max(1) as usize,
            rows: rows.max(1) as usize,
        };
        let config = Config {
            scrolling_history: HISTORY,
            // off by default in alacritty: pushes would be ignored and never reach a snapshot
            kitty_keyboard: true,
            ..Config::default()
        };
        let bell = Bell::default();
        Self {
            term: Term::new(config, &size, bell.clone()),
            parser: Processor::new(),
            bell,
        }
    }

    /// The output fed since the last call rang the bell.
    pub fn take_bell(&self) -> bool {
        self.bell.0.swap(false, Ordering::Relaxed)
    }

    pub fn feed(&mut self, data: &[u8]) {
        self.parser.advance(&mut self.term, data);
    }

    /// Current terminal grid dimensions `(cols, rows)`.
    pub fn size(&self) -> (u16, u16) {
        (self.term.columns() as u16, self.term.screen_lines() as u16)
    }

    /// Follows the PTY size, so the snapshot has the geometry the agent draws for.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.term.resize(Size {
            cols: cols.max(1) as usize,
            rows: rows.max(1) as usize,
        });
    }

    /// The last `n` rows down to the last non-blank one on the screen (blank rows under a
    /// short output are not a tail), history included when `n` reaches past the screen. Reads
    /// the grid as it is: a peek must not resize the PTY, or the agent's TUI redraws.
    pub fn styled_tail(&self, n: usize) -> Vec<ScreenLine> {
        let grid = self.term.grid();
        let cols = grid.columns();
        let trailing = |line: i32| {
            let row = &grid[Line(line)];
            (0..cols)
                .rev()
                .find(|&c| !is_blank(&row[Column(c)]))
                .map_or(0, |c| c + 1)
        };
        let Some((last, last_end)) = (0..grid.screen_lines() as i32).rev().find_map(|l| {
            let end = trailing(l);
            (end > 0).then_some((l, end))
        }) else {
            return Vec::new();
        };
        let first = (last + 1 - n as i32).max(-(grid.history_size() as i32));
        (first..=last)
            .map(|line| {
                let row = &grid[Line(line)];
                let end = if line == last {
                    last_end
                } else {
                    trailing(line)
                };
                let mut segs: Vec<Segment> = Vec::new();
                for c in 0..end {
                    let cell = &row[Column(c)];
                    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        continue;
                    }
                    let style = Segment {
                        text: String::new(),
                        fg: term_color(cell.fg),
                        bg: term_color(cell.bg),
                        bold: cell.flags.contains(Flags::BOLD),
                        inverse: cell.flags.contains(Flags::INVERSE),
                    };
                    let seg = match segs.last_mut() {
                        Some(l)
                            if (l.fg, l.bg, l.bold, l.inverse)
                                == (style.fg, style.bg, style.bold, style.inverse) =>
                        {
                            l
                        }
                        _ => {
                            segs.push(style);
                            segs.last_mut().expect("just pushed")
                        }
                    };
                    seg.text.push(if cell.flags.contains(Flags::HIDDEN) {
                        ' '
                    } else {
                        cell.c
                    });
                    if let Some(zw) = cell.zerowidth() {
                        seg.text.extend(zw);
                    }
                }
                segs
            })
            .collect()
    }

    /// Escape sequences that recreate the current state in a blank terminal of the same size.
    ///
    /// shortcut: the scroll region (DECSTBM) is private in alacritty and is not restored; the
    /// UI's resize ping-pong after attach makes TUIs repaint and set it again.
    pub fn snapshot(&self) -> Vec<u8> {
        let mode = *self.term.mode();
        let grid = self.term.grid();
        let (rows, cols) = (grid.screen_lines(), grid.columns());
        let first = -(grid.history_size() as i32);
        let est = (rows + grid.history_size()).saturating_mul(cols + 16) + 256;
        let mut out = String::with_capacity(est.min(4 << 20));
        out.push_str("\x1b[0m");
        // modes first: the alternate screen decides where the cells below are drawn
        if mode.contains(TermMode::ALT_SCREEN) {
            out.push_str("\x1b[?1049h\x1b[H\x1b[2J");
        }
        for (flag, dec) in [
            (TermMode::APP_CURSOR, 1),
            (TermMode::MOUSE_REPORT_CLICK, 1000),
            (TermMode::MOUSE_DRAG, 1002),
            (TermMode::MOUSE_MOTION, 1003),
            (TermMode::FOCUS_IN_OUT, 1004),
            (TermMode::UTF8_MOUSE, 1005),
            (TermMode::SGR_MOUSE, 1006),
            (TermMode::ALTERNATE_SCROLL, 1007),
            (TermMode::BRACKETED_PASTE, 2004),
        ] {
            if mode.contains(flag) {
                let _ = write!(out, "\x1b[?{dec}h");
            }
        }
        if !mode.contains(TermMode::LINE_WRAP) {
            out.push_str("\x1b[?7l");
        }
        if mode.contains(TermMode::APP_KEYPAD) {
            out.push_str("\x1b=");
        }
        if mode.contains(TermMode::INSERT) {
            out.push_str("\x1b[4h");
        }
        if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
            out.push_str("\x1b[20h");
        }
        let kitty = kitty_flags(mode);
        if kitty != 0 {
            let _ = write!(out, "\x1b[>{kitty}u");
        }

        // history then screen, one line after another: the client scrolls the history into
        // its own scrollback and keeps the last screen-full in view
        // trailing blank default cells are not drawn
        let width = |line: i32| {
            (0..cols)
                .rev()
                .find(|&c| !is_blank(&grid[Line(line)][Column(c)]))
                .map_or(0, |c| c + 1)
        };
        let cursor = &grid.cursor;
        // blank rows under the content would scroll a shorter client for nothing
        let last = (0..rows as i32)
            .rev()
            .find(|&l| width(l) > 0)
            .unwrap_or(0)
            .max(cursor.point.line.0);
        let mut pen = Pen::default();
        for line in first..=last {
            if line > first {
                out.push_str("\r\n");
            }
            let row = &grid[Line(line)];
            let end = width(line);
            for c in 0..end {
                let cell = &row[Column(c)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                pen.set(&mut out, cell);
                out.push(if cell.flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    cell.c
                });
                if let Some(zw) = cell.zerowidth() {
                    out.extend(zw);
                }
            }
        }

        // cursor, its shape and visibility, and the pen the agent writes with next
        pen.set(&mut out, &cursor.template);
        // relative to the last row drawn: the client's size can differ from the PTY's until
        // its resize lands, and an absolute row would then land mid-pane over shown lines
        let up = last - cursor.point.line.0;
        if up > 0 {
            let _ = write!(out, "\x1b[{up}A");
        }
        let _ = write!(out, "\x1b[{}G", cursor.point.column.0 + 1);
        let style = self.term.cursor_style();
        let shape = match style.shape {
            CursorShape::Underline => 4,
            CursorShape::Beam => 6,
            _ => 2,
        } - style.blinking as u8;
        let _ = write!(out, "\x1b[{shape} q");
        if !mode.contains(TermMode::SHOW_CURSOR) {
            out.push_str("\x1b[?25l");
        }
        out.into_bytes()
    }
}

/// Kitty keyboard progressive-enhancement flags (`CSI > flags u`) from the terminal mode.
fn kitty_flags(mode: TermMode) -> u8 {
    [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ]
    .iter()
    .filter(|(f, _)| mode.contains(*f))
    .map(|(_, b)| b)
    .sum()
}

fn is_blank(cell: &Cell) -> bool {
    cell.c == ' '
        && cell.zerowidth().is_none()
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell
            .flags
            .intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
}

/// SGR state already sent; a cell only emits what changed (a full reset when anything did).
#[derive(PartialEq)]
struct Pen {
    fg: Option<Color>,
    bg: Option<Color>,
    flags: Flags,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: None,
            bg: None,
            flags: Flags::empty(),
        }
    }
}

impl Pen {
    fn set(&mut self, out: &mut String, cell: &Cell) {
        const STYLE: Flags = Flags::BOLD
            .union(Flags::DIM)
            .union(Flags::ITALIC)
            .union(Flags::ALL_UNDERLINES)
            .union(Flags::INVERSE)
            .union(Flags::HIDDEN)
            .union(Flags::STRIKEOUT);
        let want = Pen {
            fg: Some(cell.fg),
            bg: Some(cell.bg),
            flags: cell.flags & STYLE,
        };
        if *self == want {
            return;
        }
        out.push_str("\x1b[0");
        for (f, code) in [
            (Flags::BOLD, "1"),
            (Flags::DIM, "2"),
            (Flags::ITALIC, "3"),
            (Flags::INVERSE, "7"),
            (Flags::HIDDEN, "8"),
            (Flags::STRIKEOUT, "9"),
        ] {
            if want.flags.contains(f) {
                out.push(';');
                out.push_str(code);
            }
        }
        if want.flags.intersects(Flags::ALL_UNDERLINES) {
            out.push_str(";4");
        }
        sgr_color(out, cell.fg, true);
        sgr_color(out, cell.bg, false);
        out.push('m');
        *self = want;
    }
}

/// The wire colour of a cell; the terminal's defaults are `None`.
fn term_color(c: Color) -> Option<TermColor> {
    match c {
        Color::Named(n) if (n as usize) < 16 => Some(TermColor::Index(n as u8)),
        Color::Named(n) if (NamedColor::DimBlack..=NamedColor::DimWhite).contains(&n) => Some(
            TermColor::Index((n as usize - NamedColor::DimBlack as usize) as u8),
        ),
        Color::Named(_) => None,
        Color::Indexed(i) => Some(TermColor::Index(i)),
        Color::Spec(rgb) => Some(TermColor::Rgb([rgb.r, rgb.g, rgb.b])),
    }
}

fn sgr_color(out: &mut String, c: Color, fg: bool) {
    let base = if fg { 30 } else { 40 };
    match c {
        Color::Named(n) if (n as usize) < 8 => {
            let _ = write!(out, ";{}", base + n as usize);
        }
        Color::Named(n) if (n as usize) < 16 => {
            let _ = write!(out, ";{}", base + 60 + n as usize - 8);
        }
        // Foreground, Background, Cursor, dim variants: the terminal's defaults
        Color::Named(_) => {}
        Color::Indexed(i) => {
            let _ = write!(out, ";{};5;{i}", base + 8);
        }
        Color::Spec(rgb) => {
            let _ = write!(out, ";{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds the snapshot into a blank terminal of the same size.
    fn replay(snap: &[u8], cols: u16, rows: u16) -> Screen {
        let mut s = Screen::new(cols, rows);
        s.feed(snap);
        s
    }

    fn text(s: &Screen, line: i32) -> String {
        let g = s.term.grid();
        (0..g.columns())
            .map(|c| g[Line(line)][Column(c)].c)
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn snapshot_recreates_screen_cursor_and_colors() {
        let mut s = Screen::new(20, 4);
        s.feed(b"plain\r\n\x1b[1;31mred bold\x1b[0m\r\n\x1b[38;2;1;2;3mrgb\x1b[0m");
        s.feed(b"\x1b[2;3H"); // cursor to row 2, col 3
        let r = replay(&s.snapshot(), 20, 4);
        assert_eq!(text(&r, 0), "plain");
        assert_eq!(text(&r, 1), "red bold");
        assert_eq!(text(&r, 2), "rgb");
        let cell = &r.term.grid()[Line(1)][Column(0)];
        assert_eq!(cell.fg, Color::Named(NamedColor::Red));
        assert!(cell.flags.contains(Flags::BOLD));
        assert!(
            matches!(r.term.grid()[Line(2)][Column(0)].fg, Color::Spec(c) if (c.r, c.g, c.b) == (1, 2, 3))
        );
        let p = r.term.grid().cursor.point;
        assert_eq!((p.line.0, p.column.0), (1, 2));
    }

    /// Live output after an attach must continue under the replayed lines whatever size the
    /// client's terminal has: the daemon's PTY may still be at another size at snapshot time.
    #[test]
    fn live_output_after_snapshot_keeps_every_line_at_any_client_size() {
        let tick = |i: usize| format!("tick {i}\r\n");
        for client_rows in [10, 24, 40] {
            let mut s = Screen::new(80, 24);
            for i in 1..=192 {
                s.feed(tick(i).as_bytes());
            }
            let mut c = replay(&s.snapshot(), 80, client_rows);
            for i in 193..=215 {
                c.feed(tick(i).as_bytes());
            }
            let g = c.term.grid();
            let lines: Vec<String> = (-(g.history_size() as i32)..g.screen_lines() as i32)
                .map(|l| text(&c, l))
                .filter(|l| !l.is_empty())
                .collect();
            let want: Vec<String> = (1..=215).map(|i| format!("tick {i}")).collect();
            assert_eq!(lines, want, "client rows {client_rows}");
        }
    }

    /// A cursor above the bottom stays on its line in a taller or shorter client.
    #[test]
    fn snapshot_cursor_is_relative_to_the_last_row() {
        let mut s = Screen::new(20, 6);
        s.feed(b"a\r\nb\r\nc\r\nd\x1b[2;2H");
        for rows in [3, 6, 12] {
            let r = replay(&s.snapshot(), 20, rows);
            let p = r.term.grid().cursor.point;
            assert_eq!(text(&r, p.line.0), "b", "client rows {rows}");
            assert_eq!(p.column.0, 1);
        }
    }

    #[test]
    fn styled_tail_merges_cells_of_one_style() {
        let mut s = Screen::new(20, 6);
        s.feed(b"one\r\n\x1b[1;32mgr\x1b[22meen\x1b[0m \x1b[48;5;200mx\x1b[0m\r\n\x1b[7m\xe2\x9d\xaf 1. Yes\x1b[0m");
        let tail = s.styled_tail(2);
        let seg = |text: &str, fg, bg, bold| Segment {
            text: text.into(),
            fg,
            bg,
            bold,
            inverse: false,
        };
        let green = Some(TermColor::Index(2));
        assert_eq!(
            tail[0],
            vec![
                seg("gr", green, None, true),
                seg("een", green, None, false),
                seg(" ", None, None, false),
                seg("x", None, Some(TermColor::Index(200)), false),
            ]
        );
        assert_eq!(tail[1].len(), 1);
        assert!(tail[1][0].inverse);
        assert_eq!(tail[1][0].text, "\u{276f} 1. Yes");
        // blank rows under the output are not part of the tail; history is
        assert_eq!(s.styled_tail(10).len(), 3);
        assert!(Screen::new(5, 2).styled_tail(3).is_empty());
    }

    #[test]
    fn bell_outside_sequences_only() {
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b]8;;https://x.io\x07link\x1b]8;;\x07\x1b]0;title\x07");
        assert!(!s.take_bell(), "BEL ending an OSC is not a bell");
        s.feed(b"done\x07");
        assert!(s.take_bell());
        assert!(!s.take_bell(), "taken once");
    }

    #[test]
    fn snapshot_keeps_history_and_modes() {
        let mut s = Screen::new(10, 3);
        // opencode at startup: alt screen, mouse, bracketed paste, kitty keyboard
        s.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        let r = replay(&s.snapshot(), 10, 3);
        assert_eq!(text(&r, -2), "one", "history scrolled into the client");
        assert_eq!(text(&r, 2), "five");

        s.feed(b"\x1b[?1049h\x1b[?1000;1006h\x1b[?2004h\x1b[>1uTUI");
        let r = replay(&s.snapshot(), 10, 3);
        let m = *r.term.mode();
        assert!(
            m.contains(TermMode::ALT_SCREEN | TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE)
        );
        assert!(m.contains(TermMode::BRACKETED_PASTE | TermMode::DISAMBIGUATE_ESC_CODES));
        // the alt screen kept the cursor where the main one had it (after "five")
        for line in 0..3 {
            assert_eq!(text(&r, line), text(&s, line), "line {line}");
        }
        assert_eq!(text(&r, 2).trim(), "TUI");
    }
}
