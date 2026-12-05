//! A UI-independent key representation. Front-ends translate their native
//! events into [`Key`]; engines never see crossterm types.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Enter,
    Esc,
    Backspace,
    Delete,
    Tab,
    BackTab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    pub const NONE: Mods = Mods { ctrl: false, alt: false, shift: false };
    pub const CTRL: Mods = Mods { ctrl: true, alt: false, shift: false };
    pub const ALT: Mods = Mods { ctrl: false, alt: true, shift: false };
    pub const SHIFT: Mods = Mods { ctrl: false, alt: false, shift: true };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub mods: Mods,
}

impl Key {
    pub const fn new(code: KeyCode, mods: Mods) -> Self {
        Key { code, mods }
    }
    pub const fn plain(code: KeyCode) -> Self {
        Key { code, mods: Mods::NONE }
    }
    pub const fn char(c: char) -> Self {
        Key { code: KeyCode::Char(c), mods: Mods::NONE }
    }
    pub const fn ctrl(c: char) -> Self {
        Key { code: KeyCode::Char(c), mods: Mods::CTRL }
    }
    pub const fn alt(c: char) -> Self {
        Key { code: KeyCode::Char(c), mods: Mods::ALT }
    }

    /// The printable character this key inserts, if any (no ctrl/alt).
    pub fn printable(&self) -> Option<char> {
        match self.code {
            KeyCode::Char(c) if !self.mods.ctrl && !self.mods.alt => Some(c),
            _ => None,
        }
    }

    /// Parse a Vim-style key sequence such as `"d2w<Esc>ihello<C-r>"`.
    /// Used heavily by tests and by user-defined mappings/macros.
    pub fn parse_seq(s: &str) -> Vec<Key> {
        let mut out = Vec::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '<' {
                let mut name = String::new();
                let mut closed = false;
                let mut look = chars.clone();
                for n in look.by_ref() {
                    if n == '>' {
                        closed = true;
                        break;
                    }
                    name.push(n);
                }
                if closed
                    && !name.is_empty()
                    && let Some(k) = Self::parse_name(&name)
                {
                    out.push(k);
                    chars = look;
                    continue;
                }
                out.push(Key::char('<'));
            } else {
                out.push(Key::char(c));
            }
        }
        out
    }

    fn parse_name(name: &str) -> Option<Key> {
        let lower = name.to_ascii_lowercase();
        let (mods, base) = if let Some(rest) = lower.strip_prefix("c-") {
            (Mods::CTRL, rest)
        } else if let Some(rest) = lower.strip_prefix("a-").or_else(|| lower.strip_prefix("m-")) {
            (Mods::ALT, rest)
        } else if let Some(rest) = lower.strip_prefix("s-") {
            (Mods::SHIFT, rest)
        } else {
            (Mods::NONE, lower.as_str())
        };
        let code = match base {
            "esc" => KeyCode::Esc,
            "cr" | "enter" | "return" => KeyCode::Enter,
            "bs" | "backspace" => KeyCode::Backspace,
            "del" | "delete" => KeyCode::Delete,
            "tab" => KeyCode::Tab,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            "space" => KeyCode::Char(' '),
            "lt" => KeyCode::Char('<'),
            b if b.starts_with('f') && b.len() > 1 => KeyCode::F(b[1..].parse().ok()?),
            b if b.chars().count() == 1 => {
                // Preserve original case for single chars (e.g. <C-R> vs <C-r>
                // are equivalent in Vim; we normalise to lowercase).
                KeyCode::Char(b.chars().next()?)
            }
            _ => return None,
        };
        Some(Key { code, mods })
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base = match self.code {
            KeyCode::Char(' ') if self.mods != Mods::NONE => "Space".to_string(),
            KeyCode::Char('<') if self.mods == Mods::NONE || self.mods == Mods::SHIFT => "lt".to_string(),
            KeyCode::Char(c) if self.mods == Mods::NONE || self.mods == Mods::SHIFT => {
                return write!(f, "{c}");
            }
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "CR".into(),
            KeyCode::Esc => "Esc".into(),
            KeyCode::Backspace => "BS".into(),
            KeyCode::Delete => "Del".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::BackTab => "S-Tab".into(),
            KeyCode::Left => "Left".into(),
            KeyCode::Right => "Right".into(),
            KeyCode::Up => "Up".into(),
            KeyCode::Down => "Down".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::PageUp => "PageUp".into(),
            KeyCode::PageDown => "PageDown".into(),
            KeyCode::Insert => "Insert".into(),
            KeyCode::F(n) => format!("F{n}"),
        };
        let mut prefix = String::new();
        if self.mods.ctrl {
            prefix.push_str("C-");
        }
        if self.mods.alt {
            prefix.push_str("A-");
        }
        if self.mods.shift && !matches!(self.code, KeyCode::Char(_)) {
            prefix.push_str("S-");
        }
        write!(f, "<{prefix}{base}>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sequences() {
        let k = Key::parse_seq("d2w<Esc>i<C-r><lt>x<bogus");
        assert_eq!(k[0], Key::char('d'));
        assert_eq!(k[3], Key::plain(KeyCode::Esc));
        assert_eq!(k[5], Key::ctrl('r'));
        assert_eq!(k[6], Key::char('<'));
        assert_eq!(k[7], Key::char('x'));
        assert_eq!(k[8], Key::char('<'));
        assert_eq!(k.len(), 14);
    }
}
