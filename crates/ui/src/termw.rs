//! Встроенный терминал: alacritty_terminal (VT-парсер + сетка), рендер на GPU (`gpu`).
//!
//! «Ощущение Warp»: выделение мышью и копирование, мышь в TUI (SGR/X10),
//! Ctrl+клик по ссылке, курсор по DECSCUSR с миганием, скроллбар истории.
//! The grid, cursor and decorations are drawn by `gpu::Grid`; the canvas widget stacked on
//! top handles input and draws only the hover link and the scrollbar.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{ClipboardType, Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use iced::event::Status;
use iced::mouse::{self, Button, Cursor};
use iced::widget::canvas::{self, Event};
use iced::{keyboard, Color, Point, Rectangle, Size};
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod boxdraw;
mod color;
mod frame;
pub mod gpu;
pub mod input;
pub mod prof;

pub use color::indexed_color;

mod metrics;
mod shared;
mod widget;

pub use metrics::*;
pub use shared::*;
pub use widget::*;

#[cfg(test)]
#[path = "termw_tests.rs"]
mod tests;
