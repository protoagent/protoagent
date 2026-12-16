//! Render profiling: `PROTOAGENT_UI_PROF=1` → summary printed to stderr once per second.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub const R: Ordering = Ordering::Relaxed;
pub static FEED_NS: AtomicU64 = AtomicU64::new(0);
pub static FEED_BYTES: AtomicU64 = AtomicU64::new(0);
pub static DRAW_NS: AtomicU64 = AtomicU64::new(0);
pub static VIEW_NS: AtomicU64 = AtomicU64::new(0);
/// GPU path: frame rebuilds, prepare, glyph rasterization
pub static FRAME_NS: AtomicU64 = AtomicU64::new(0);
pub static FRAMES: AtomicU64 = AtomicU64::new(0);
pub static PREP_NS: AtomicU64 = AtomicU64::new(0);
/// `Grid::draw`: waiting for `TermShared`, then holding it
pub static LOCK_WAIT_NS: AtomicU64 = AtomicU64::new(0);
pub static LOCK_HOLD_NS: AtomicU64 = AtomicU64::new(0);
pub static RASTER_NS: AtomicU64 = AtomicU64::new(0);
pub static RASTERS: AtomicU64 = AtomicU64::new(0);
/// GPU resources, last observed: atlas glyphs, atlas fill (‰), instance buffer bytes
pub static ATLAS_GLYPHS: AtomicU64 = AtomicU64::new(0);
pub static ATLAS_FILL: AtomicU64 = AtomicU64::new(0);
pub static BUF_BYTES: AtomicU64 = AtomicU64::new(0);
pub static VIEWS: AtomicU64 = AtomicU64::new(0);

struct Win {
    start: Instant,
    last_frame: Option<Instant>,
    frames: u64,
    max_gap_us: u64,
    key: Option<Instant>,
    key_lat_us: Vec<u64>,
    /// previous frame and the last frame with new content
    prev_draw: Option<Instant>,
    last_changed: Option<Instant>,
    /// intervals between consecutive frames that both had new content: under a steady stream
    /// this is the full frame time — view, layout, and iced prepare/render, not just draw
    busy_us: Vec<u64>,
}
static WIN: Mutex<Option<Win>> = Mutex::new(None);
/// Pane draws closer than this to the frame's first draw belong to that frame.
const SAME_FRAME: std::time::Duration = std::time::Duration::from_millis(4);

/// elapsed since the first call (start of main)
pub fn since_start() -> std::time::Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

/// times a background UI task (Tick: load_home, refresh_state)
pub fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let r = f();
    if on() {
        eprintln!("[tick] {what} {:.1}ms", t.elapsed().as_secs_f64() * 1e3);
    }
    r
}

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PROTOAGENT_UI_PROF").is_some())
}

pub fn add(c: &AtomicU64, since: Instant) {
    if on() {
        c.fetch_add(since.elapsed().as_nanos() as u64, R);
    }
}

/// rebuilds the window widget tree (`App::view`) — runs on every message
pub fn view(since: Instant) {
    if on() {
        add(&VIEW_NS, since);
        VIEWS.fetch_add(1, R);
    }
}

/// key press sent to the PTY — waiting for the first frame with new content
pub fn key() {
    if on() {
        if let Some(w) = WIN.lock().unwrap().as_mut() {
            w.key.get_or_insert_with(Instant::now);
        }
    }
}

/// frame whose content changed: closes the key → frame latency sample
pub fn changed(now: Instant) {
    if !on() {
        return;
    }
    if let Some(w) = WIN.lock().unwrap().as_mut() {
        if let Some(k) = w.key.take() {
            w.key_lat_us.push(now.duration_since(k).as_micros() as u64);
        }
        // by frame (the first pane's draw), not by pane: several panes change in one frame
        let cur = w.last_frame.unwrap_or(now);
        if let Some(p) = w.prev_draw.filter(|p| Some(*p) == w.last_changed) {
            w.busy_us.push(cur.duration_since(p).as_micros() as u64);
        }
        w.last_changed = Some(cur);
    }
}

pub fn frame(now: Instant) {
    if !on() {
        return;
    }
    let mut g = WIN.lock().unwrap();
    let w = g.get_or_insert_with(|| Win {
        start: now,
        last_frame: None,
        frames: 0,
        max_gap_us: 0,
        key: None,
        key_lat_us: Vec::new(),
        prev_draw: None,
        last_changed: None,
        busy_us: Vec::new(),
    });
    if let Some(l) = w.last_frame {
        // every pane's draw calls this: draws right after the frame's first one are the
        // same window frame, or fps counted panes and max_gap measured between them.
        // shortcut: grouped by time; count from the renderer if one frame ever takes longer
        if now.duration_since(l) < SAME_FRAME {
            return;
        }
        w.max_gap_us = w.max_gap_us.max(now.duration_since(l).as_micros() as u64);
    }
    w.prev_draw = w.last_frame;
    w.last_frame = Some(now);
    w.frames += 1;
    let el = now.duration_since(w.start);
    if el.as_secs_f64() < 1.0 {
        return;
    }
    let ms = |c: &AtomicU64| c.swap(0, R) as f64 / 1e6;
    let (feed, draw, view) = (ms(&FEED_NS), ms(&DRAW_NS), ms(&VIEW_NS));
    let views = VIEWS.swap(0, R);
    let (frame_ms, prep_ms, raster_ms) = (ms(&FRAME_NS), ms(&PREP_NS), ms(&RASTER_NS));
    let (lock_wait, lock_hold) = (ms(&LOCK_WAIT_NS), ms(&LOCK_HOLD_NS));
    let gpu = format!(
        " | lock wait {lock_wait:.1}ms hold {lock_hold:.1}ms \
         | gpu rebuild {}× {frame_ms:.1}ms prepare {prep_ms:.1}ms raster {}× {raster_ms:.1}ms \
         | atlas {} glyphs {:.1}% bufs {}KB",
        FRAMES.swap(0, R),
        RASTERS.swap(0, R),
        ATLAS_GLYPHS.load(R),
        ATLAS_FILL.load(R) as f64 / 10.0,
        BUF_BYTES.load(R) / 1024
    );
    let bytes = FEED_BYTES.swap(0, R);
    let keys = if w.key_lat_us.is_empty() {
        String::new()
    } else {
        let n = w.key_lat_us.len() as u64;
        let avg = w.key_lat_us.iter().sum::<u64>() / n;
        let max = *w.key_lat_us.iter().max().expect("non-empty: checked above");
        format!(
            " | key→frame n={n} avg={:.1}ms max={:.1}ms",
            avg as f64 / 1e3,
            max as f64 / 1e3
        )
    };
    let busy = if w.busy_us.is_empty() {
        String::new()
    } else {
        let mut b = std::mem::take(&mut w.busy_us);
        b.sort_unstable();
        let n = b.len();
        let avg = b.iter().sum::<u64>() / n as u64;
        let p95 = b[(n * 95 / 100).min(n - 1)];
        format!(
            " | frame n={n} avg={:.1}ms p95={:.1}ms max={:.1}ms",
            avg as f64 / 1e3,
            p95 as f64 / 1e3,
            b[n - 1] as f64 / 1e3
        )
    };
    eprintln!(
        "[prof] fps={} max_gap={:.1}ms | view {views}× {view:.1}ms | feed {:.1}ms {}KB | overlay {:.1}ms{gpu}{busy}{keys}",
        w.frames,
        w.max_gap_us as f64 / 1e3,
        feed,
        bytes / 1024,
        draw,
    );
    *w = Win {
        start: now,
        last_frame: Some(now),
        frames: 0,
        max_gap_us: 0,
        key: w.key,
        key_lat_us: Vec::new(),
        prev_draw: w.prev_draw,
        last_changed: w.last_changed,
        busy_us: Vec::new(),
    };
}

#[test]
fn osc52_write_reaches_take_clipboard() {
    let mut s = crate::termw::TermShared::new(20, 3);
    // OSC 52, clipboard "c", base64 of "hello", BEL-terminated
    s.feed(b"\x1b]52;c;aGVsbG8=\x07");
    assert_eq!(s.take_clipboard().as_deref(), Some("hello"));
    assert_eq!(s.take_clipboard(), None, "taken once");
    s.reset();
    s.feed(b"\x1b]52;c;aGk=\x07");
    assert_eq!(
        s.take_clipboard().as_deref(),
        Some("hi"),
        "survives a reset"
    );
}
