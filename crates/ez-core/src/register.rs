//! Vim-compatible registers with system-clipboard integration.

use std::collections::HashMap;

/// System clipboard access, implemented by the front-end.
pub trait Clipboard: Send {
    fn get(&mut self) -> Option<String>;
    fn set(&mut self, text: &str);
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RegisterValue {
    /// One entry per cursor that yanked; a single entry for normal use.
    pub parts: Vec<String>,
    pub linewise: bool,
    /// A Vim block (`Ctrl-v`) yank: one part per line of the block, pasted
    /// as a rectangle.
    pub blockwise: bool,
}

impl RegisterValue {
    pub fn new(text: impl Into<String>, linewise: bool) -> Self {
        RegisterValue { parts: vec![text.into()], linewise, blockwise: false }
    }
    pub fn text(&self) -> String {
        self.parts.join("\n")
    }
}

pub struct Registers {
    map: HashMap<char, RegisterValue>,
    clipboard: Option<Box<dyn Clipboard>>,
    /// Mirror the unnamed register to the system clipboard
    /// (Vim's `clipboard=unnamedplus`).
    pub sync_unnamed: bool,
}

impl Default for Registers {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Registers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registers").field("map", &self.map).finish()
    }
}

impl Registers {
    pub fn new() -> Self {
        Registers { map: HashMap::new(), clipboard: None, sync_unnamed: false }
    }

    pub fn set_clipboard(&mut self, cb: Box<dyn Clipboard>) {
        self.clipboard = Some(cb);
    }

    pub fn get(&mut self, name: char) -> Option<RegisterValue> {
        match name {
            '_' => None,
            '+' | '*' => self.read_clipboard(),
            '"' => {
                if self.sync_unnamed
                    && let Some(cb) = self.read_clipboard()
                {
                    // Prefer our own value when it matches (keeps the
                    // linewise flag and per-cursor parts intact).
                    if let Some(own) = self.map.get(&'"')
                        && (own.text() == cb.text() || own.text() + "\n" == cb.text())
                    {
                        return Some(own.clone());
                    }
                    return Some(cb);
                }
                self.map.get(&'"').cloned()
            }
            c => self.map.get(&c.to_ascii_lowercase()).cloned(),
        }
    }

    fn read_clipboard(&mut self) -> Option<RegisterValue> {
        let text = self.clipboard.as_mut()?.get()?;
        let linewise = text.ends_with('\n');
        Some(RegisterValue::new(text, linewise))
    }

    fn write_clipboard(&mut self, v: &RegisterValue) {
        if let Some(cb) = self.clipboard.as_mut() {
            let mut t = v.text();
            if v.linewise && !t.ends_with('\n') {
                t.push('\n');
            }
            cb.set(&t);
        }
    }

    fn write_named(&mut self, name: char, v: RegisterValue) {
        if name.is_ascii_uppercase() {
            let key = name.to_ascii_lowercase();
            let entry = self.map.entry(key).or_default();
            if entry.parts.is_empty() {
                *entry = v;
            } else {
                let mut joined = entry.text();
                if v.linewise && !joined.ends_with('\n') {
                    joined.push('\n');
                }
                joined.push_str(&v.text());
                *entry = RegisterValue::new(joined, entry.linewise || v.linewise);
            }
        } else {
            self.map.insert(name, v);
        }
    }

    fn set_unnamed(&mut self, v: RegisterValue) {
        if self.sync_unnamed {
            self.write_clipboard(&v);
        }
        self.map.insert('"', v);
    }

    /// Store a yank (`y`).
    pub fn yank(&mut self, name: Option<char>, v: RegisterValue) {
        match name {
            Some('_') => {}
            Some('+') | Some('*') => {
                self.write_clipboard(&v);
                self.map.insert('"', v);
            }
            Some(n) if n != '"' => {
                self.write_named(n, v.clone());
                let stored = self.map.get(&n.to_ascii_lowercase()).cloned().unwrap_or(v);
                self.set_unnamed(stored);
            }
            _ => {
                self.map.insert('0', v.clone());
                self.set_unnamed(v);
            }
        }
    }

    /// Store deleted text (`d`, `c`, `x`).
    pub fn delete(&mut self, name: Option<char>, v: RegisterValue) {
        match name {
            Some('_') => {}
            Some('+') | Some('*') => {
                self.write_clipboard(&v);
                self.map.insert('"', v);
            }
            Some(n) if n != '"' => {
                self.write_named(n, v.clone());
                self.set_unnamed(v);
            }
            _ => {
                let small = !v.linewise && !v.parts.iter().any(|p| p.contains('\n'));
                if small {
                    self.map.insert('-', v.clone());
                } else {
                    for i in (1..9).rev() {
                        let from = char::from_digit(i, 10).unwrap();
                        let to = char::from_digit(i + 1, 10).unwrap();
                        if let Some(val) = self.map.remove(&from) {
                            self.map.insert(to, val);
                        }
                    }
                    self.map.insert('1', v.clone());
                }
                self.set_unnamed(v);
            }
        }
    }

    /// Raw write, used for macro recording.
    pub fn set(&mut self, name: char, v: RegisterValue) {
        self.write_named(name, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yank_and_delete_rotation() {
        let mut r = Registers::new();
        r.yank(None, RegisterValue::new("y", false));
        r.delete(None, RegisterValue::new("line1\n", true));
        r.delete(None, RegisterValue::new("line2\n", true));
        r.delete(None, RegisterValue::new("w", false));
        assert_eq!(r.get('0').unwrap().text(), "y");
        assert_eq!(r.get('1').unwrap().text(), "line2\n");
        assert_eq!(r.get('2').unwrap().text(), "line1\n");
        assert_eq!(r.get('-').unwrap().text(), "w");
        assert_eq!(r.get('"').unwrap().text(), "w");
        r.yank(Some('a'), RegisterValue::new("A", false));
        r.yank(Some('A'), RegisterValue::new("B", false));
        assert_eq!(r.get('a').unwrap().text(), "AB");
    }
}
