//! Keyboard and paste input encoded for the PTY — pure functions, tested here.
//!
//! Legacy xterm encoding by default; the kitty keyboard protocol
//! (https://sw.kovidgoyal.net/kitty/keyboard-protocol/) once the app has pushed its flags.

use iced::keyboard;

/// Terminal modes that change how keys are encoded.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct KeyMode {
    /// DECCKM: unmodified arrows/Home/End as `SS3 x` instead of `CSI x`
    pub app_cursor: bool,
    /// kitty keyboard progressive-enhancement flags (`CSI > flags u`)
    pub kitty: u8,
}

/// Kitty flag 1: modified keys and Esc as `CSI … u`.
pub const KITTY_DISAMBIGUATE: u8 = 1;
/// Kitty flag 8: every key, plain text included, as an escape code.
pub const KITTY_ALL_KEYS: u8 = 8;

/// Kitty/xterm modifier parameter: 1 + (shift | alt<<1 | ctrl<<2 | super<<3).
fn mod_param(m: keyboard::Modifiers) -> u8 {
    1 + m.shift() as u8 + 2 * m.alt() as u8 + 4 * m.control() as u8 + 8 * m.logo() as u8
}

/// `CSI num ; mods final`; default parameters are dropped (`CSI A`, `CSI 27 u`).
fn csi(num: u32, mods: u8, fin: u8) -> Vec<u8> {
    let params = match (mods > 1, num == 1 && fin.is_ascii_uppercase()) {
        (true, _) => format!("{num};{mods}"),
        (false, true) => String::new(),
        (false, false) => num.to_string(),
    };
    format!("\x1b[{params}{}", fin as char).into_bytes()
}

/// Key press → bytes for the PTY. `key` is the key without Shift applied (`a` for Shift+A),
/// `typed` is the key with it (the text the press produces).
// shortcut: presses only — no release/repeat events (kitty flag 2), alternate keys (4),
// associated text (16) or modifier-only keys; upgrade if an agent TUI needs them
pub fn key_to_input(
    key: &keyboard::Key,
    typed: &keyboard::Key,
    m: keyboard::Modifiers,
    mode: KeyMode,
) -> Option<Vec<u8>> {
    use keyboard::key::Named;
    use keyboard::Key;
    let kitty = mode.kitty & (KITTY_DISAMBIGUATE | KITTY_ALL_KEYS) != 0;
    let all = mode.kitty & KITTY_ALL_KEYS != 0;
    let mods = mod_param(m);
    // with kitty, a text key becomes an escape code once a non-Shift modifier is held
    let csi_text = kitty && (all || m.control() || m.alt() || m.logo());
    let mut out = match key {
        Key::Character(c) => {
            let ch = c.chars().next()?;
            if csi_text {
                return Some(csi(ch.to_lowercase().next()? as u32, mods, b'u'));
            }
            if m.control() {
                match ch {
                    'a'..='z' | 'A'..='Z' => vec![(ch.to_ascii_uppercase() as u8) & 0x1f],
                    '[' => vec![0x1b],
                    '\\' => vec![0x1c],
                    ']' => vec![0x1d],
                    ' ' | '@' => vec![0x00],
                    _ => c.as_bytes().to_vec(),
                }
            } else if let Key::Character(t) = typed {
                t.as_bytes().to_vec()
            } else {
                c.as_bytes().to_vec()
            }
        }
        Key::Named(Named::Space) if csi_text => return Some(csi(32, mods, b'u')),
        Key::Named(Named::Space) if m.control() => vec![0x00],
        Key::Named(Named::Space) => b" ".to_vec(),
        // Esc is always disambiguated; unmodified Enter/Tab/Backspace stay legacy so a shell
        // is still usable after a TUI crashed without popping its flags (per the spec)
        Key::Named(n @ (Named::Escape | Named::Enter | Named::Tab | Named::Backspace)) => {
            let code = match n {
                Named::Escape => 27,
                Named::Enter => 13,
                Named::Tab => 9,
                _ => 127,
            };
            if kitty && (all || mods > 1 || code == 27) {
                return Some(csi(code, mods, b'u'));
            }
            match code {
                27 => vec![0x1b],
                13 => b"\r".to_vec(),
                9 if m.shift() => b"\x1b[Z".to_vec(),
                9 => b"\t".to_vec(),
                _ if m.control() => vec![0x08],
                _ => vec![0x7f],
            }
        }
        Key::Named(n) => {
            let letter = match n {
                Named::ArrowUp => b'A',
                Named::ArrowDown => b'B',
                Named::ArrowRight => b'C',
                Named::ArrowLeft => b'D',
                Named::Home => b'H',
                Named::End => b'F',
                Named::F1 => b'P',
                Named::F2 => b'Q',
                Named::F3 => b'R',
                Named::F4 => b'S',
                _ => 0,
            };
            if letter == 0 {
                let num = match n {
                    Named::Insert => 2,
                    Named::Delete => 3,
                    Named::PageUp => 5,
                    Named::PageDown => 6,
                    Named::F5 => 15,
                    Named::F6 => 17,
                    Named::F7 => 18,
                    Named::F8 => 19,
                    Named::F9 => 20,
                    Named::F10 => 21,
                    Named::F11 => 23,
                    Named::F12 => 24,
                    _ => return None,
                };
                return Some(csi(num, mods, b'~'));
            }
            // kitty moved F3 to `CSI 13 ~`: `CSI 1;m R` collides with a cursor position report
            if letter == b'R' && kitty && (all || mods > 1) {
                return Some(csi(13, mods, b'~'));
            }
            if mods > 1 || all {
                return Some(csi(1, mods, letter));
            }
            let ss3 = matches!(letter, b'P'..=b'S') || mode.app_cursor;
            return Some(if ss3 {
                vec![0x1b, b'O', letter]
            } else {
                csi(1, 1, letter)
            });
        }
        _ => return None,
    };
    // legacy Alt — ESC prefix (meta)
    if m.alt() {
        out.insert(0, 0x1b);
    }
    Some(out)
}

/// Paste into the PTY: uses bracketed paste when the TUI enables it (prevents multiline text from running line by line).
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.replace('\n', "\r").into_bytes();
    }
    let mut b = b"\x1b[200~".to_vec();
    b.extend_from_slice(text.as_bytes());
    b.extend_from_slice(b"\x1b[201~");
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyboard::key::Named;
    use keyboard::{Key, Modifiers as M};

    #[test]
    fn paste() {
        assert_eq!(paste_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
    }

    #[test]
    fn key_encoding_table() {
        let ch = |s: &str| Key::Character(s.into());
        let n = Key::Named;
        let mode = |app_cursor, kitty| KeyMode { app_cursor, kitty };
        let legacy = mode(false, 0);
        let app = mode(true, 0);
        let k1 = mode(false, KITTY_DISAMBIGUATE);
        let k1_app = mode(true, KITTY_DISAMBIGUATE);
        let k9 = mode(false, KITTY_DISAMBIGUATE | KITTY_ALL_KEYS);
        let none = M::empty();
        let (enter, bs, tab, esc, space) = (
            n(Named::Enter),
            n(Named::Backspace),
            n(Named::Tab),
            n(Named::Escape),
            n(Named::Space),
        );
        let (up, right, home, del) = (
            n(Named::ArrowUp),
            n(Named::ArrowRight),
            n(Named::Home),
            n(Named::Delete),
        );
        let (f1, f3, f5, pgup) = (n(Named::F1), n(Named::F3), n(Named::F5), n(Named::PageUp));
        // (key without Shift, typed key, modifiers, mode, expected bytes)
        #[rustfmt::skip]
        let table: &[(&Key, &Key, M, KeyMode, &[u8])] = &[
            // legacy
            (&ch("a"), &ch("a"), none, legacy, b"a"),
            (&ch("a"), &ch("A"), M::SHIFT, legacy, b"A"),
            (&ch("c"), &ch("c"), M::CTRL, legacy, b"\x03"),
            (&ch("x"), &ch("x"), M::ALT, legacy, b"\x1bx"),
            (&ch("c"), &ch("c"), M::CTRL | M::ALT, legacy, b"\x1b\x03"),
            (&enter, &enter, none, legacy, b"\r"),
            (&enter, &enter, M::ALT, legacy, b"\x1b\r"),
            (&bs, &bs, none, legacy, b"\x7f"),
            (&bs, &bs, M::CTRL, legacy, b"\x08"),
            (&bs, &bs, M::ALT, legacy, b"\x1b\x7f"),
            (&tab, &tab, M::SHIFT, legacy, b"\x1b[Z"),
            (&esc, &esc, none, legacy, b"\x1b"),
            (&space, &space, M::CTRL, legacy, b"\x00"),
            (&up, &up, none, legacy, b"\x1b[A"),
            (&up, &up, none, app, b"\x1bOA"),
            (&right, &right, M::CTRL, app, b"\x1b[1;5C"),
            (&home, &home, none, app, b"\x1bOH"),
            (&del, &del, none, app, b"\x1b[3~"),
            (&del, &del, M::CTRL, legacy, b"\x1b[3;5~"),
            (&f1, &f1, none, legacy, b"\x1bOP"),
            (&f3, &f3, M::SHIFT, legacy, b"\x1b[1;2R"),
            (&f5, &f5, none, legacy, b"\x1b[15~"),
            // kitty: disambiguate escape codes
            (&ch("a"), &ch("a"), none, k1, b"a"),
            (&ch("a"), &ch("A"), M::SHIFT, k1, b"A"),
            (&ch("c"), &ch("c"), M::CTRL, k1, b"\x1b[99;5u"),
            (&ch("x"), &ch("x"), M::ALT, k1, b"\x1b[120;3u"),
            (&ch("a"), &ch("A"), M::ALT | M::SHIFT, k1, b"\x1b[97;4u"),
            (&ch("p"), &ch("P"), M::CTRL | M::SHIFT, k1, b"\x1b[112;6u"),
            (&esc, &esc, none, k1, b"\x1b[27u"),
            (&esc, &esc, M::ALT, k1, b"\x1b[27;3u"),
            (&enter, &enter, none, k1, b"\r"),
            (&enter, &enter, M::SHIFT, k1, b"\x1b[13;2u"),
            (&enter, &enter, M::CTRL, k1, b"\x1b[13;5u"),
            (&enter, &enter, M::ALT, k1, b"\x1b[13;3u"),
            (&bs, &bs, none, k1, b"\x7f"),
            (&bs, &bs, M::CTRL, k1, b"\x1b[127;5u"),
            (&tab, &tab, none, k1, b"\t"),
            (&tab, &tab, M::SHIFT, k1, b"\x1b[9;2u"),
            (&space, &space, none, k1, b" "),
            (&space, &space, M::CTRL, k1, b"\x1b[32;5u"),
            (&up, &up, none, k1_app, b"\x1bOA"),
            (&up, &up, M::SHIFT, k1, b"\x1b[1;2A"),
            (&f3, &f3, none, k1, b"\x1bOR"),
            (&f3, &f3, M::CTRL, k1, b"\x1b[13;5~"),
            (&pgup, &pgup, M::ALT, k1, b"\x1b[5;3~"),
            // kitty: report all keys as escape codes
            (&ch("a"), &ch("a"), none, k9, b"\x1b[97u"),
            (&ch("a"), &ch("A"), M::SHIFT, k9, b"\x1b[97;2u"),
            (&enter, &enter, none, k9, b"\x1b[13u"),
            (&bs, &bs, none, k9, b"\x1b[127u"),
            (&space, &space, none, k9, b"\x1b[32u"),
            (&up, &up, none, k9, b"\x1b[A"),
            (&f1, &f1, none, k9, b"\x1b[P"),
            (&f3, &f3, none, k9, b"\x1b[13~"),
        ];
        for (key, typed, m, mode, want) in table {
            assert_eq!(
                key_to_input(key, typed, *m, *mode).as_deref(),
                Some(*want),
                "{key:?} {m:?} {mode:?}"
            );
        }
        let shift = n(Named::Shift);
        assert_eq!(key_to_input(&shift, &shift, M::SHIFT, k9), None);
    }
}
