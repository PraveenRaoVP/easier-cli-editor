//! Encoding of editor [`Key`]s into terminal input bytes (xterm conventions).

use ez_core::{Key, KeyCode, Mods};

/// xterm modifier parameter: 1 + shift + 2*alt + 4*ctrl.
fn mod_param(m: Mods) -> u8 {
    1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl)
}

/// The control byte for `Ctrl+c`, if there is one.
fn ctrl_byte(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        'A'..='Z' => c as u8 - b'A' + 1,
        ' ' | '@' | '2' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' | '~' => 0x1e,
        '_' | '-' | '7' | '/' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    })
}

/// Encode `key` as the bytes an xterm would send. `app_cursor` selects
/// application cursor key mode (DECCKM), which changes unmodified arrows and
/// Home/End from `CSI x` to `SS3 x`. Returns an empty vector for keys that
/// have no encoding (e.g. F13+).
pub fn encode_key(key: Key, app_cursor: bool) -> Vec<u8> {
    let m = key.mods;
    let mut out = Vec::new();
    let esc_prefix = |out: &mut Vec<u8>| {
        if m.alt {
            out.push(0x1b);
        }
    };
    match key.code {
        KeyCode::Char(c) => {
            esc_prefix(&mut out);
            if m.ctrl
                && let Some(b) = ctrl_byte(c)
            {
                out.push(b);
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        KeyCode::Enter => {
            esc_prefix(&mut out);
            out.push(b'\r');
        }
        KeyCode::Tab if m.shift => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Tab => {
            esc_prefix(&mut out);
            out.push(b'\t');
        }
        KeyCode::BackTab => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Backspace => {
            esc_prefix(&mut out);
            out.push(if m.ctrl { 0x08 } else { 0x7f });
        }
        KeyCode::Esc => {
            esc_prefix(&mut out);
            out.push(0x1b);
        }
        KeyCode::Up | KeyCode::Down | KeyCode::Right | KeyCode::Left | KeyCode::Home | KeyCode::End => {
            let final_byte = match key.code {
                KeyCode::Up => 'A',
                KeyCode::Down => 'B',
                KeyCode::Right => 'C',
                KeyCode::Left => 'D',
                KeyCode::Home => 'H',
                _ => 'F',
            };
            let p = mod_param(m);
            let s = if p > 1 {
                format!("\x1b[1;{p}{final_byte}")
            } else if app_cursor {
                format!("\x1bO{final_byte}")
            } else {
                format!("\x1b[{final_byte}")
            };
            out.extend_from_slice(s.as_bytes());
        }
        KeyCode::Insert | KeyCode::Delete | KeyCode::PageUp | KeyCode::PageDown => {
            let n = match key.code {
                KeyCode::Insert => 2,
                KeyCode::Delete => 3,
                KeyCode::PageUp => 5,
                _ => 6,
            };
            out.extend_from_slice(tilde(n, m).as_bytes());
        }
        KeyCode::F(n @ 1..=4) => {
            let final_byte = (b'P' + (n - 1)) as char;
            let p = mod_param(m);
            let s = if p > 1 { format!("\x1b[1;{p}{final_byte}") } else { format!("\x1bO{final_byte}") };
            out.extend_from_slice(s.as_bytes());
        }
        KeyCode::F(n @ 5..=12) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)];
            out.extend_from_slice(tilde(code, m).as_bytes());
        }
        KeyCode::F(_) => {}
    }
    out
}

fn tilde(n: u8, m: Mods) -> String {
    let p = mod_param(m);
    if p > 1 { format!("\x1b[{n};{p}~") } else { format!("\x1b[{n}~") }
}

/// Wrap pasted text for the terminal. Newlines become CR (as xterm does);
/// with bracketed paste the text is wrapped in `ESC[200~ … ESC[201~` and any
/// embedded end marker is removed so the paste cannot escape the brackets.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let inner = normalized.replace("\x1b[201~", "");
        let mut out = Vec::with_capacity(inner.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(inner.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode, mods: Mods) -> Vec<u8> {
        encode_key(Key::new(code, mods), false)
    }

    #[test]
    fn plain_keys() {
        let n = Mods::NONE;
        assert_eq!(k(KeyCode::Char('a'), n), b"a");
        assert_eq!(k(KeyCode::Char('A'), Mods::SHIFT), b"A");
        assert_eq!(k(KeyCode::Char('é'), n), "é".as_bytes());
        assert_eq!(k(KeyCode::Enter, n), b"\r");
        assert_eq!(k(KeyCode::Tab, n), b"\t");
        assert_eq!(k(KeyCode::Tab, Mods::SHIFT), b"\x1b[Z");
        assert_eq!(k(KeyCode::BackTab, n), b"\x1b[Z");
        assert_eq!(k(KeyCode::Backspace, n), b"\x7f");
        assert_eq!(k(KeyCode::Backspace, Mods::CTRL), b"\x08");
        assert_eq!(k(KeyCode::Esc, n), b"\x1b");
        assert_eq!(k(KeyCode::Insert, n), b"\x1b[2~");
        assert_eq!(k(KeyCode::Delete, n), b"\x1b[3~");
        assert_eq!(k(KeyCode::PageUp, n), b"\x1b[5~");
        assert_eq!(k(KeyCode::PageDown, n), b"\x1b[6~");
        assert_eq!(k(KeyCode::Home, n), b"\x1b[H");
        assert_eq!(k(KeyCode::End, n), b"\x1b[F");
    }

    #[test]
    fn arrows_and_cursor_mode() {
        assert_eq!(k(KeyCode::Up, Mods::NONE), b"\x1b[A");
        assert_eq!(k(KeyCode::Down, Mods::NONE), b"\x1b[B");
        assert_eq!(k(KeyCode::Right, Mods::NONE), b"\x1b[C");
        assert_eq!(k(KeyCode::Left, Mods::NONE), b"\x1b[D");
        assert_eq!(encode_key(Key::plain(KeyCode::Up), true), b"\x1bOA");
        assert_eq!(encode_key(Key::plain(KeyCode::Home), true), b"\x1bOH");
        assert_eq!(k(KeyCode::Left, Mods::CTRL), b"\x1b[1;5D");
        assert_eq!(k(KeyCode::Left, Mods::SHIFT), b"\x1b[1;2D");
        assert_eq!(k(KeyCode::Left, Mods::ALT), b"\x1b[1;3D");
        // Modified arrows ignore application cursor mode.
        assert_eq!(encode_key(Key::new(KeyCode::Right, Mods::CTRL), true), b"\x1b[1;5C");
        let ctrl_shift = Mods { ctrl: true, alt: false, shift: true };
        assert_eq!(k(KeyCode::Up, ctrl_shift), b"\x1b[1;6A");
        assert_eq!(k(KeyCode::Delete, Mods::CTRL), b"\x1b[3;5~");
    }

    #[test]
    fn function_keys() {
        let expected: [&[u8]; 12] = [
            b"\x1bOP",
            b"\x1bOQ",
            b"\x1bOR",
            b"\x1bOS",
            b"\x1b[15~",
            b"\x1b[17~",
            b"\x1b[18~",
            b"\x1b[19~",
            b"\x1b[20~",
            b"\x1b[21~",
            b"\x1b[23~",
            b"\x1b[24~",
        ];
        for (i, e) in expected.iter().enumerate() {
            assert_eq!(k(KeyCode::F(i as u8 + 1), Mods::NONE), *e, "F{}", i + 1);
        }
        assert_eq!(k(KeyCode::F(1), Mods::SHIFT), b"\x1b[1;2P");
        assert_eq!(k(KeyCode::F(5), Mods::CTRL), b"\x1b[15;5~");
        assert!(k(KeyCode::F(13), Mods::NONE).is_empty());
    }

    #[test]
    fn ctrl_and_alt() {
        assert_eq!(encode_key(Key::ctrl('a'), false), b"\x01");
        assert_eq!(encode_key(Key::ctrl('c'), false), b"\x03");
        assert_eq!(encode_key(Key::ctrl('z'), false), b"\x1a");
        assert_eq!(encode_key(Key::ctrl('C'), false), b"\x03");
        assert_eq!(encode_key(Key::ctrl(' '), false), b"\x00");
        assert_eq!(encode_key(Key::ctrl('['), false), b"\x1b");
        assert_eq!(encode_key(Key::ctrl('\\'), false), b"\x1c");
        assert_eq!(encode_key(Key::ctrl(']'), false), b"\x1d");
        assert_eq!(encode_key(Key::ctrl('^'), false), b"\x1e");
        assert_eq!(encode_key(Key::ctrl('_'), false), b"\x1f");
        assert_eq!(encode_key(Key::alt('x'), false), b"\x1bx");
        assert_eq!(encode_key(Key::alt('.'), false), b"\x1b.");
        let ctrl_alt = Mods { ctrl: true, alt: true, shift: false };
        assert_eq!(k(KeyCode::Char('b'), ctrl_alt), b"\x1b\x02");
        assert_eq!(k(KeyCode::Backspace, Mods::ALT), b"\x1b\x7f");
        assert_eq!(k(KeyCode::Enter, Mods::ALT), b"\x1b\r");
    }

    #[test]
    fn paste_encoding() {
        assert_eq!(encode_paste("a\nb", false), b"a\rb");
        assert_eq!(encode_paste("a\r\nb", true), b"\x1b[200~a\rb\x1b[201~");
        assert_eq!(encode_paste("x\x1b[201~y", true), b"\x1b[200~xy\x1b[201~");
    }
}
