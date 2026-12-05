//! Conversion from crossterm events into ez-core keys.

use ez_core::{Key, KeyCode, Mods};
use ratatui::crossterm::event::{KeyCode as CK, KeyEvent, KeyModifiers};

pub fn convert_key(ev: KeyEvent) -> Option<Key> {
    let m = ev.modifiers;
    let mut mods = Mods {
        ctrl: m.contains(KeyModifiers::CONTROL),
        alt: m.contains(KeyModifiers::ALT) || m.contains(KeyModifiers::META),
        shift: m.contains(KeyModifiers::SHIFT),
    };
    let code = match ev.code {
        CK::Char(c) => {
            // Legacy terminals report Ctrl+Space as Ctrl+@ / NUL.
            if mods.ctrl && (c == '@' || c == '\0') {
                KeyCode::Char(' ')
            } else if mods.ctrl && c.is_ascii_uppercase() {
                mods.shift = true;
                KeyCode::Char(c.to_ascii_lowercase())
            } else {
                // The shift is already reflected in the char itself.
                if !mods.ctrl && !mods.alt {
                    mods.shift = false;
                }
                KeyCode::Char(c)
            }
        }
        CK::Enter => KeyCode::Enter,
        CK::Esc => KeyCode::Esc,
        CK::Backspace => KeyCode::Backspace,
        CK::Delete => KeyCode::Delete,
        CK::Tab => KeyCode::Tab,
        CK::BackTab => {
            mods.shift = true;
            KeyCode::BackTab
        }
        CK::Left => KeyCode::Left,
        CK::Right => KeyCode::Right,
        CK::Up => KeyCode::Up,
        CK::Down => KeyCode::Down,
        CK::Home => KeyCode::Home,
        CK::End => KeyCode::End,
        CK::PageUp => KeyCode::PageUp,
        CK::PageDown => KeyCode::PageDown,
        CK::Insert => KeyCode::Insert,
        CK::F(n) => KeyCode::F(n),
        _ => return None,
    };
    Some(Key { code, mods })
}

/// Ctrl+Shift+M: the interaction-mode switch (needs the kitty keyboard
/// protocol to be distinguishable from Ctrl+M / Enter).
pub fn is_mode_switch(k: &Key) -> bool {
    k.mods.ctrl && k.mods.shift && k.code == KeyCode::Char('m')
}
