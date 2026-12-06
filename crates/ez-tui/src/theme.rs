//! Colours. Two built-in themes: `tokyonight` (truecolor) and `terminal`
//! (inherits your terminal's ANSI palette, so it follows system themes).

use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone)]
pub struct Theme {
    pub bg: Color,
    pub fg: Color,
    pub dim: Color,
    pub accent: Color,
    pub panel_bg: Color,
    pub border: Color,
    pub cursorline: Color,
    pub selection: Color,
    pub search: Color,
    pub search_fg: Color,
    pub gutter: Color,
    pub gutter_active: Color,
    pub tab_active_bg: Color,
    pub tab_inactive_bg: Color,
    pub status_bg: Color,
    pub popup_bg: Color,
    pub popup_sel: Color,
    pub error: Color,
    pub warning: Color,
    pub info: Color,
    pub git_added: Color,
    pub git_modified: Color,
    pub git_deleted: Color,
    pub diff_add_bg: Color,
    pub diff_del_bg: Color,
    pub diff_add_hl: Color,
    pub diff_del_hl: Color,
    /// Line where the debugger is paused.
    pub debug_line: Color,
    pub mode_normal: Color,
    pub mode_insert: Color,
    pub mode_visual: Color,
    pub mode_replace: Color,
    pub mode_edit: Color,
    pub syntax: Vec<(&'static str, Style)>,
}

impl Theme {
    pub fn by_name(name: &str) -> Theme {
        match name {
            "terminal" | "ansi" => Self::terminal(),
            _ => Self::tokyonight(),
        }
    }

    pub fn tokyonight() -> Theme {
        let c = |hex: u32| Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        let fg = c(0xc0caf5);
        let blue = c(0x7aa2f7);
        let cyan = c(0x7dcfff);
        let green = c(0x9ece6a);
        let orange = c(0xff9e64);
        let magenta = c(0xbb9af7);
        let red = c(0xf7768e);
        let yellow = c(0xe0af68);
        let teal = c(0x73daca);
        let comment = c(0x565f89);
        let s = |col: Color| Style::default().fg(col);
        Theme {
            bg: c(0x1a1b26),
            fg,
            dim: comment,
            accent: blue,
            panel_bg: c(0x16161e),
            border: c(0x292e42),
            cursorline: c(0x232433),
            selection: c(0x33467c),
            search: c(0x3d59a1),
            search_fg: fg,
            gutter: c(0x3b4261),
            gutter_active: c(0x737aa2),
            tab_active_bg: c(0x1a1b26),
            tab_inactive_bg: c(0x16161e),
            status_bg: c(0x16161e),
            popup_bg: c(0x1f2335),
            popup_sel: c(0x2e3c64),
            error: red,
            warning: yellow,
            info: cyan,
            git_added: green,
            git_modified: blue,
            git_deleted: red,
            diff_add_bg: c(0x20303b),
            diff_del_bg: c(0x37222c),
            diff_add_hl: c(0x2d5e40),
            diff_del_hl: c(0x6b2837),
            debug_line: c(0x3b3520),
            mode_normal: blue,
            mode_insert: green,
            mode_visual: magenta,
            mode_replace: red,
            mode_edit: teal,
            syntax: vec![
                ("comment", s(comment).add_modifier(Modifier::ITALIC)),
                ("keyword", s(magenta)),
                ("string", s(green)),
                ("string.escape", s(magenta)),
                ("string.special", s(cyan)),
                ("escape", s(magenta)),
                ("number", s(orange)),
                ("boolean", s(orange)),
                ("constant", s(orange)),
                ("constant.builtin", s(orange)),
                ("function", s(blue)),
                ("function.method", s(blue)),
                ("function.builtin", s(cyan)),
                ("function.macro", s(cyan)),
                ("constructor", s(c(0x2ac3de))),
                ("type", s(c(0x2ac3de))),
                ("type.builtin", s(c(0x2ac3de))),
                ("attribute", s(yellow)),
                ("property", s(teal)),
                ("variable.builtin", s(red)),
                ("variable.parameter", s(yellow)),
                ("variable", s(fg)),
                ("operator", s(cyan)),
                ("punctuation", s(c(0x89ddff))),
                ("punctuation.bracket", s(c(0xa9b1d6))),
                ("punctuation.delimiter", s(c(0x89ddff))),
                ("tag", s(red)),
                ("label", s(blue)),
                ("module", s(cyan)),
                ("namespace", s(cyan)),
                ("embedded", s(fg)),
                ("text.title", s(blue).add_modifier(Modifier::BOLD)),
                ("markup.heading", s(blue).add_modifier(Modifier::BOLD)),
                ("text.literal", s(green)),
                ("markup.raw", s(green)),
                ("text.uri", s(cyan).add_modifier(Modifier::UNDERLINED)),
                ("markup.link", s(cyan)),
                ("text.emphasis", Style::default().add_modifier(Modifier::ITALIC)),
                ("text.strong", Style::default().add_modifier(Modifier::BOLD)),
                ("markup.list", s(orange)),
            ],
        }
    }

    pub fn terminal() -> Theme {
        use Color::*;
        let s = |col: Color| Style::default().fg(col);
        Theme {
            bg: Reset,
            fg: Reset,
            dim: DarkGray,
            accent: Blue,
            panel_bg: Reset,
            border: DarkGray,
            cursorline: Indexed(236),
            selection: Indexed(238),
            search: Yellow,
            search_fg: Black,
            gutter: DarkGray,
            gutter_active: Gray,
            tab_active_bg: Reset,
            tab_inactive_bg: Indexed(235),
            status_bg: Indexed(235),
            popup_bg: Indexed(235),
            popup_sel: Indexed(238),
            error: Red,
            warning: Yellow,
            info: Cyan,
            git_added: Green,
            git_modified: Blue,
            git_deleted: Red,
            diff_add_bg: Indexed(22),
            diff_del_bg: Indexed(52),
            diff_add_hl: Indexed(28),
            diff_del_hl: Indexed(88),
            debug_line: Indexed(58),
            mode_normal: Blue,
            mode_insert: Green,
            mode_visual: Magenta,
            mode_replace: Red,
            mode_edit: Cyan,
            syntax: vec![
                ("comment", s(DarkGray).add_modifier(Modifier::ITALIC)),
                ("keyword", s(Magenta)),
                ("string", s(Green)),
                ("escape", s(Cyan)),
                ("number", s(Yellow)),
                ("boolean", s(Yellow)),
                ("constant", s(Yellow)),
                ("function", s(Blue)),
                ("constructor", s(Cyan)),
                ("type", s(Cyan)),
                ("attribute", s(Yellow)),
                ("property", s(Cyan)),
                ("variable.builtin", s(Red)),
                ("operator", s(Cyan)),
                ("punctuation", s(Gray)),
                ("tag", s(Red)),
                ("module", s(Cyan)),
                ("namespace", s(Cyan)),
                ("text.title", s(Blue).add_modifier(Modifier::BOLD)),
                ("markup.heading", s(Blue).add_modifier(Modifier::BOLD)),
                ("text.literal", s(Green)),
                ("markup.raw", s(Green)),
                ("text.uri", s(Cyan).add_modifier(Modifier::UNDERLINED)),
            ],
        }
    }

    /// Resolve styles for every entry of `ez_syntax::HIGHLIGHT_NAMES`, using
    /// the longest theme key that is a prefix of the capture name.
    pub fn syntax_table(&self) -> Vec<Option<Style>> {
        ez_syntax::HIGHLIGHT_NAMES
            .iter()
            .map(|name| {
                self.syntax
                    .iter()
                    .filter(|(k, _)| *name == *k || name.starts_with(&format!("{k}.")))
                    .max_by_key(|(k, _)| k.len())
                    .map(|(_, s)| *s)
            })
            .collect()
    }

    pub fn base(&self) -> Style {
        Style::default().fg(self.fg).bg(self.bg)
    }
}
