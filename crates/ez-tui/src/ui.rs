//! State for overlays: command line, pickers, prompts, dialogs, menus and
//! the completion popup. Rendering lives in `render.rs`.

use std::path::PathBuf;

use ez_core::{DocId, Key, KeyCode};
use ez_input::LspRequest;
use ez_workspace::fuzzy::{Fuzzy, FuzzyMatch};

use crate::editor::PaneId;

/// A single-line text input.
#[derive(Debug, Clone, Default)]
pub struct LineInput {
    pub text: String,
    /// Cursor position in chars.
    pub cursor: usize,
}

impl LineInput {
    pub fn with(text: &str) -> Self {
        LineInput { text: text.to_string(), cursor: text.chars().count() }
    }

    fn byte(&self, ch: usize) -> usize {
        self.text.char_indices().nth(ch).map(|(b, _)| b).unwrap_or(self.text.len())
    }

    pub fn len(&self) -> usize {
        self.text.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn insert_str(&mut self, s: &str) {
        let s: String = s.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        let b = self.byte(self.cursor);
        self.text.insert_str(b, &s);
        self.cursor += s.chars().count();
    }

    pub fn set(&mut self, s: &str) {
        self.text = s.to_string();
        self.cursor = self.len();
    }

    /// Handle an editing key. Returns true if the key was consumed.
    pub fn handle(&mut self, k: Key) -> bool {
        match (k.code, k.mods.ctrl) {
            (KeyCode::Char('w'), true) | (KeyCode::Backspace, true) => {
                let before: Vec<char> = self.text.chars().take(self.cursor).collect();
                let mut i = before.len();
                while i > 0 && before[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && before[i - 1] != ' ' && before[i - 1] != '/' {
                    i -= 1;
                }
                if i == before.len() && i > 0 {
                    i -= 1;
                }
                let (a, b) = (self.byte(i), self.byte(self.cursor));
                self.text.replace_range(a..b, "");
                self.cursor = i;
            }
            (KeyCode::Char('u'), true) => {
                let b = self.byte(self.cursor);
                self.text.replace_range(..b, "");
                self.cursor = 0;
            }
            (KeyCode::Char('a'), true) | (KeyCode::Home, _) => self.cursor = 0,
            (KeyCode::Char('e'), true) | (KeyCode::End, _) => self.cursor = self.len(),
            (KeyCode::Left, _) => self.cursor = self.cursor.saturating_sub(1),
            (KeyCode::Right, _) => self.cursor = (self.cursor + 1).min(self.len()),
            (KeyCode::Backspace, _) => {
                if self.cursor > 0 {
                    let (a, b) = (self.byte(self.cursor - 1), self.byte(self.cursor));
                    self.text.replace_range(a..b, "");
                    self.cursor -= 1;
                }
            }
            (KeyCode::Delete, _) => {
                if self.cursor < self.len() {
                    let (a, b) = (self.byte(self.cursor), self.byte(self.cursor + 1));
                    self.text.replace_range(a..b, "");
                }
            }
            _ => {
                if let Some(c) = k.printable() {
                    let b = self.byte(self.cursor);
                    self.text.insert(b, c);
                    self.cursor += 1;
                } else {
                    return false;
                }
            }
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinderMode {
    Workspace,
    Browse(PathBuf),
}

#[derive(Debug, Clone)]
pub enum PickAction {
    OpenFile(PathBuf),
    BrowseDir(PathBuf),
    RunCommand(String),
    /// Put this text in the command line for the user to complete.
    FillCommand(String),
    OpenWorkspace(PathBuf),
    SwitchBuffer(DocId),
    /// Jump to an LSP position (converted with the server's encoding).
    Location(PathBuf, ez_lsp::LspPosition),
    CodeAction(usize),
    RunTask(String),
    NewTerminal(String),
    Git(crate::git_ui::GitPick),
}

#[derive(Debug, Clone)]
pub struct PickItem {
    pub label: String,
    pub detail: String,
    pub action: PickAction,
}

impl PickItem {
    pub fn new(label: &str, detail: &str, action: PickAction) -> Self {
        PickItem { label: label.to_string(), detail: detail.to_string(), action }
    }
}

pub struct Picker {
    pub title: String,
    pub input: LineInput,
    pub items: Vec<PickItem>,
    pub filtered: Vec<FuzzyMatch>,
    pub selected: usize,
    pub scroll: usize,
    pub finder: Option<FinderMode>,
    fuzzy: Fuzzy,
}

impl Picker {
    pub fn new(title: &str, items: Vec<PickItem>, paths: bool) -> Self {
        let mut p = Picker {
            title: title.to_string(),
            input: LineInput::default(),
            items,
            filtered: Vec::new(),
            selected: 0,
            scroll: 0,
            finder: None,
            fuzzy: if paths { Fuzzy::for_paths() } else { Fuzzy::new() },
        };
        p.refilter();
        p
    }

    pub fn refilter(&mut self) {
        let labels: Vec<String> = self
            .items
            .iter()
            .map(|i| if i.detail.is_empty() { i.label.clone() } else { format!("{} {}", i.label, i.detail) })
            .collect();
        self.filtered = self.fuzzy.filter(&self.input.text, &labels, 500);
        // Positions refer to the combined string; keep only label positions.
        for m in &mut self.filtered {
            let n = self.items[m.index].label.chars().count() as u32;
            m.positions.retain(|p| *p < n);
        }
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn current(&self) -> Option<&PickItem> {
        self.filtered.get(self.selected).map(|m| &self.items[m.index])
    }

    pub fn move_sel(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            return;
        }
        let n = self.filtered.len() as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(n)) as usize;
    }
}

#[derive(Debug, Clone)]
pub enum PromptAction {
    NewFile(PathBuf),
    NewDir(PathBuf),
    Rename(PathBuf),
    SaveAs,
    OpenWorkspace,
    TermFind,
    LspRename,
    Git(crate::git_ui::GitPrompt),
    DbPassword(String),
    DbExport,
    DebugWatch,
    DebugEditWatch(usize),
    DebugSetVariable(i64, String),
    DebugCondition(PathBuf, usize),
}

pub struct Prompt {
    pub title: String,
    pub input: LineInput,
    pub action: PromptAction,
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    Delete(PathBuf),
    QuitDiscard,
    SaveAllQuit,
    CloseTabSave { pane: PaneId, idx: usize },
    CloseTabDiscard { pane: PaneId, idx: usize },
    ReplaceAll,
    Git(crate::git_ui::GitConfirm),
    Docker(crate::docker_ui::DockerConfirm),
    Template(crate::template_ui::TemplateConfirm),
    Db(crate::db_ui::DbConfirm),
    Cancel,
}

pub struct Confirm {
    pub title: String,
    pub message: String,
    pub buttons: Vec<(String, ConfirmAction)>,
    pub selected: usize,
}

#[derive(Debug, Clone)]
pub enum MenuAction {
    Copy,
    Cut,
    Paste,
    SelectAll,
    Undo,
    Redo,
    Lsp(LspRequest),
    Ex(String),
    NewFile(PathBuf),
    NewDir(PathBuf),
    Rename(PathBuf),
    Delete(PathBuf),
    CopyPath(PathBuf),
    Git(crate::git_ui::GitMenuAction),
}

pub struct ContextMenu {
    pub x: u16,
    pub y: u16,
    pub items: Vec<(String, String, MenuAction)>,
    pub selected: usize,
}

/// `:` command line or `/` `?` search prompt.
pub struct CommandLine {
    pub kind: char,
    pub input: LineInput,
    pub history_pos: Option<usize>,
    pub completions: Vec<String>,
    pub comp_sel: Option<usize>,
    /// Saved view state to restore when an incremental search is cancelled.
    pub saved: Option<(ez_core::Selection, usize, usize)>,
}

pub enum Overlay {
    None,
    CommandLine(CommandLine),
    Picker(Picker),
    Prompt(Prompt),
    Confirm(Confirm),
    Menu(ContextMenu),
    Info(InfoPopup),
    Wizard(Box<crate::template_ui::Wizard>),
}

/// A scrollable read-only popup (hover documentation, status reports).
pub struct InfoPopup {
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: usize,
    /// Show near the cursor instead of centred.
    pub at_cursor: bool,
}

impl InfoPopup {
    pub fn new(title: &str, text: &str, at_cursor: bool) -> Self {
        let mut lines: Vec<String> = Vec::new();
        for l in text.lines() {
            let l = l.replace('\t', "    ");
            // Markdown code fences become thin separators.
            if l.trim_start().starts_with("```") {
                if !lines.is_empty() && lines.last().is_some_and(|x| !x.is_empty()) {
                    lines.push(String::new());
                }
                continue;
            }
            lines.push(l);
        }
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        InfoPopup { title: title.to_string(), lines, scroll: 0, at_cursor }
    }
}

impl Overlay {
    pub fn is_none(&self) -> bool {
        matches!(self, Overlay::None)
    }
}

/// Insert-mode completion popup.
pub struct Completion {
    pub items: Vec<CompItem>,
    pub selected: usize,
    pub prefix: String,
    /// Char offset where the completed word starts.
    pub start: usize,
}

#[derive(Debug, Clone)]
pub struct CompItem {
    pub label: String,
    /// Kind ("Method", "Class", …) or "word" for buffer words.
    pub kind: String,
    pub detail: Option<String>,
    pub insert: String,
    /// Index into the LSP completion cache.
    pub lsp: Option<usize>,
}
