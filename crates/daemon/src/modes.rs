//! Terminal modes a session switched on, for clients that attach from the log tail.
//!
//! TUIs (opencode, Claude Code) enable the alternate screen, mouse reporting, bracketed paste
//! and the kitty keyboard protocol once, at startup. A client that reattaches later replays
//! only the last 512 KB of the log; without those sequences it treats the TUI as a plain
//! shell — the wheel scrolls our history, clicks go nowhere. The daemon tracks the modes and
//! sends them ahead of the tail.

use std::collections::BTreeMap;

/// DEC private modes worth restoring; synchronized output (2026) is transient and left out.
const TRACKED: &[u16] = &[
    1,    // application cursor keys
    25,   // cursor visible
    47,   // alternate screen (old)
    1047, // alternate screen
    1049, // alternate screen + saved cursor
    1000, // mouse: press/release
    1002, // mouse: drag
    1003, // mouse: any motion
    1004, // focus events
    1005, // mouse: UTF-8 coordinates
    1006, // mouse: SGR coordinates
    1007, // alternate scroll
    1015, // mouse: urxvt coordinates
    2004, // bracketed paste
];

/// A CSI sequence that sets a mode, in the order the terminal applies them.
#[derive(Debug, Clone, PartialEq)]
enum Op {
    /// `CSI ? n h` / `CSI ? n l`
    Dec(u16, bool),
    /// kitty keyboard: `CSI > flags u` push, `CSI < n u` pop, `CSI = flags ; mode u` set
    KittyPush(u32),
    KittyPop(u32),
    KittySet(u32),
}

#[derive(Debug, Default)]
pub struct ModeTracker {
    dec: BTreeMap<u16, bool>,
    kitty: Vec<u32>,
    /// an escape sequence cut by the chunk boundary
    carry: Vec<u8>,
}

impl ModeTracker {
    pub fn feed(&mut self, data: &[u8]) {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(data);
        let rest = parse(&buf, |op| self.apply(op));
        // a sequence longer than this is not one we care about
        if rest.len() <= 32 {
            self.carry = rest.to_vec();
        }
    }

    fn apply(&mut self, op: Op) {
        match op {
            Op::Dec(n, on) => {
                self.dec.insert(n, on);
            }
            Op::KittyPush(f) => self.kitty.push(f),
            Op::KittyPop(n) => {
                let keep = self.kitty.len().saturating_sub(n.max(1) as usize);
                self.kitty.truncate(keep);
            }
            Op::KittySet(f) => match self.kitty.last_mut() {
                Some(top) => *top = f,
                None => self.kitty.push(f),
            },
        }
    }

    /// Escape sequences that put a fresh terminal into the mode state at the *start* of
    /// `tail`: modes the tail itself toggles take the opposite of their first toggle there
    /// (the tail flips them back), the rest — the current state.
    pub fn prelude(&self, tail: &[u8]) -> Vec<u8> {
        let mut first: BTreeMap<u16, bool> = BTreeMap::new();
        let mut kitty_in_tail = false;
        parse(tail, |op| match op {
            Op::Dec(n, on) => {
                first.entry(n).or_insert(on);
            }
            _ => kitty_in_tail = true,
        });
        let mut out = Vec::new();
        for &n in TRACKED {
            let state = match first.get(&n) {
                Some(&on) => Some(!on),
                None => self.dec.get(&n).copied(),
            };
            if let Some(on) = state {
                out.extend_from_slice(
                    format!("\x1b[?{n}{}", if on { 'h' } else { 'l' }).as_bytes(),
                );
            }
        }
        // the stack at the tail start is unknown if the tail changes it; the tail re-pushes
        if !kitty_in_tail {
            for f in &self.kitty {
                out.extend_from_slice(format!("\x1b[>{f}u").as_bytes());
            }
        }
        out
    }
}

/// Calls `f` for every mode-setting CSI sequence in `data`; returns the unfinished tail
/// (from the last ESC) when the data ends inside a sequence.
fn parse(data: &[u8], mut f: impl FnMut(Op)) -> &[u8] {
    let mut i = 0;
    while i < data.len() {
        if data[i] != 0x1b {
            i += 1;
            continue;
        }
        let start = i;
        if i + 1 >= data.len() {
            return &data[start..];
        }
        if data[i + 1] != b'[' {
            i += 1;
            continue;
        }
        // CSI [prefix] params final
        let mut j = i + 2;
        let prefix = data
            .get(j)
            .copied()
            .filter(|b| matches!(b, b'?' | b'>' | b'<' | b'='));
        if prefix.is_some() {
            j += 1;
        }
        let params_start = j;
        while j < data.len() && (data[j].is_ascii_digit() || data[j] == b';') {
            j += 1;
        }
        if j >= data.len() {
            return &data[start..];
        }
        let params = std::str::from_utf8(&data[params_start..j]).unwrap_or("");
        let num = |s: &str| s.parse::<u32>().ok();
        match (prefix, data[j]) {
            (Some(b'?'), b'h' | b'l') => {
                for p in params.split(';').filter_map(num) {
                    if let Ok(n) = u16::try_from(p) {
                        if TRACKED.contains(&n) {
                            f(Op::Dec(n, data[j] == b'h'));
                        }
                    }
                }
            }
            (Some(b'>'), b'u') => f(Op::KittyPush(num(params).unwrap_or(0))),
            (Some(b'<'), b'u') => f(Op::KittyPop(num(params).unwrap_or(1))),
            (Some(b'='), b'u') => f(Op::KittySet(
                params.split(';').next().and_then(num).unwrap_or(0),
            )),
            _ => {}
        }
        i = j + 1;
    }
    &data[data.len()..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_modes_set_before_the_tail() {
        let mut t = ModeTracker::default();
        // opencode at startup: alt screen, mouse, bracketed paste — then lots of output
        t.feed(b"\x1b[?1049h\x1b[?1000;1002;1003;1006h\x1b[?2004h");
        t.feed(b"...megabytes of redraws...");
        let p = String::from_utf8(t.prelude(b"plain tail")).unwrap();
        for m in ["?1049h", "?1000h", "?1002h", "?1003h", "?1006h", "?2004h"] {
            assert!(p.contains(m), "{m} missing in {p:?}");
        }
    }

    #[test]
    fn modes_toggled_inside_the_tail_start_from_their_earlier_state() {
        let mut t = ModeTracker::default();
        t.feed(b"\x1b[?1049h");
        // the alt screen was entered inside the tail: at the tail start it was off
        let p = String::from_utf8(t.prelude(b"shell output\x1b[?1049hTUI")).unwrap();
        assert!(p.contains("?1049l"));
    }

    #[test]
    fn sequences_split_across_chunks_and_kitty_stack() {
        let mut t = ModeTracker::default();
        t.feed(b"abc\x1b[?10");
        t.feed(b"00h\x1b[>1u\x1b[>5u\x1b[<u");
        let p = String::from_utf8(t.prelude(b"")).unwrap();
        assert!(p.contains("?1000h"));
        assert!(p.ends_with("\x1b[>1u"), "kitty stack after one pop: {p:?}");
        // turned off later — restored as off
        t.feed(b"\x1b[?1000l");
        assert!(String::from_utf8(t.prelude(b""))
            .unwrap()
            .contains("?1000l"));
    }
}
