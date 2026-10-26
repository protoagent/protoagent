//! Keyboard and paste input encoded for the PTY (xterm sequences) — pure functions, tested here.

use iced::keyboard;

/// Клавиша → байты для PTY (xterm-последовательности).
pub fn key_to_input(key: &keyboard::Key, m: keyboard::Modifiers) -> Option<Vec<u8>> {
    use keyboard::key::Named;
    let mut out = match key {
        keyboard::Key::Character(c) => {
            let s = c.to_string();
            if m.control() {
                let ch = s.chars().next()?;
                match ch {
                    'a'..='z' | 'A'..='Z' => vec![(ch.to_ascii_uppercase() as u8) & 0x1f],
                    '[' => vec![0x1b],
                    '\\' => vec![0x1c],
                    ']' => vec![0x1d],
                    ' ' | '@' => vec![0x00],
                    _ => s.into_bytes(),
                }
            } else {
                s.into_bytes()
            }
        }
        keyboard::Key::Named(n) => match n {
            Named::Enter => b"\r".to_vec(),
            Named::Backspace => b"\x7f".to_vec(),
            Named::Tab if m.shift() => b"\x1b[Z".to_vec(),
            Named::Tab => b"\t".to_vec(),
            Named::Escape => b"\x1b".to_vec(),
            Named::Space => b" ".to_vec(),
            Named::ArrowUp => b"\x1b[A".to_vec(),
            Named::ArrowDown => b"\x1b[B".to_vec(),
            Named::ArrowRight => b"\x1b[C".to_vec(),
            Named::ArrowLeft => b"\x1b[D".to_vec(),
            Named::Home => b"\x1b[H".to_vec(),
            Named::End => b"\x1b[F".to_vec(),
            Named::PageUp => b"\x1b[5~".to_vec(),
            Named::PageDown => b"\x1b[6~".to_vec(),
            Named::Insert => b"\x1b[2~".to_vec(),
            Named::Delete => b"\x1b[3~".to_vec(),
            Named::F1 => b"\x1bOP".to_vec(),
            Named::F2 => b"\x1bOQ".to_vec(),
            Named::F3 => b"\x1bOR".to_vec(),
            Named::F4 => b"\x1bOS".to_vec(),
            _ => return None,
        },
        _ => return None,
    };
    // Alt — ESC-префикс (meta)
    if m.alt() {
        out.insert(0, 0x1b);
    }
    Some(out)
}

/// Вставка в PTY: bracketed paste, если TUI его включил (многострочное не исполнится построчно).
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.replace('\n', "\r").into_bytes();
    }
    let mut b = b"\x1b[200~".to_vec();
    b.extend_from_slice(text.as_bytes());
    b.extend_from_slice(b"\x1b[201~");
    b
}

/// Режим APP_CURSOR (DECCKM): стрелки/Home/End — `ESC O x` вместо `ESC [ x`.
pub fn app_cursor_keys(bytes: Vec<u8>, app: bool) -> Vec<u8> {
    match bytes.as_slice() {
        [0x1b, b'[', k @ (b'A' | b'B' | b'C' | b'D' | b'H' | b'F')] if app => vec![0x1b, b'O', *k],
        _ => bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_cursor_and_paste() {
        assert_eq!(app_cursor_keys(b"\x1b[A".to_vec(), true), b"\x1bOA");
        assert_eq!(app_cursor_keys(b"\x1b[A".to_vec(), false), b"\x1b[A");
        assert_eq!(app_cursor_keys(b"\x1b[3~".to_vec(), true), b"\x1b[3~");
        assert_eq!(paste_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
    }

    #[test]
    fn keys_to_pty_bytes() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};
        let ch = |s: &str| Key::Character(s.into());
        assert_eq!(key_to_input(&ch("c"), Modifiers::CTRL), Some(vec![0x03]));
        assert_eq!(
            key_to_input(&ch("x"), Modifiers::ALT),
            Some(b"\x1bx".to_vec())
        );
        assert_eq!(
            key_to_input(&Key::Named(Named::Tab), Modifiers::SHIFT),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            key_to_input(&Key::Named(Named::Delete), Modifiers::empty()),
            Some(b"\x1b[3~".to_vec())
        );
    }
}
