//! ez-input: interaction engines.
//!
//! An engine turns [`Key`]s into document edits and [`Effect`]s. Engines
//! never touch the terminal; they operate on an [`EditCtx`] that borrows
//! the active document, its selection and shared editor state.

pub mod ops;
pub mod standard;
pub mod vim;

pub use ez_core::Key;
pub use ops::{EditCtx, EditSettings, SearchState, ViewInfo};
pub use standard::StandardEngine;
pub use vim::VimEngine;

/// Requests an engine makes of the surrounding application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Run an ex command, e.g. `w`, `q!`, `vsplit`.
    Command(String),
    /// Open the command line pre-filled with the given text.
    OpenCommandLine(String),
    /// Open the search prompt.
    OpenSearch {
        forward: bool,
    },
    Window(WindowCmd),
    Scroll(Scroll),
    NextTab,
    PrevTab,
    Lsp(LspRequest),
    Message(String),
    Error(String),
    /// Repeat the last ex command (`@:`).
    RepeatLastCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCmd {
    Left,
    Right,
    Up,
    Down,
    Next,
    Prev,
    SplitVertical,
    SplitHorizontal,
    Close,
    Only,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    CursorCenter,
    CursorTop,
    CursorBottom,
    LinesDown(usize),
    LinesUp(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspRequest {
    Definition,
    References,
    Hover,
    Rename,
    CodeAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorStyle {
    Block,
    Bar,
    Underline,
}

/// How the front-end should paint the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    /// Only cursors, no selection highlighting.
    CursorOnly,
    /// `[from, to)` is selected.
    Exclusive,
    /// `[from, to]` is selected (Vim visual).
    Inclusive,
    /// Whole lines are selected (Vim visual-line).
    Lines,
}

pub trait InputEngine {
    fn handle_key(&mut self, key: Key, ctx: &mut EditCtx) -> Vec<Effect>;
    /// Short mode label for the status line (`NORMAL`, `INSERT`, `EDIT`...).
    fn mode_name(&self) -> &'static str;
    fn cursor_style(&self) -> CursorStyle;
    fn selection_kind(&self) -> SelectionKind;
    /// Keys typed so far for an incomplete command (shown in the status line).
    fn pending_keys(&self) -> String;
    /// Whether typed printable keys insert text right now (used to decide
    /// whether to show the completion popup).
    fn is_inserting(&self) -> bool;
    /// Called before focus moves to another view, so open undo groups and
    /// insert sessions are closed against the right document.
    fn on_blur(&mut self, ctx: &mut EditCtx);
    /// The mouse has set the selection; `selecting` is true when it is a
    /// non-empty range (drag or double-click).
    fn on_mouse_selection(&mut self, selecting: bool, ctx: &mut EditCtx);
    /// Register currently being recorded into, if any.
    fn recording(&self) -> Option<char> {
        None
    }
}
