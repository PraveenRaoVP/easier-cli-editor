//! Application state and event handling.

use std::collections::{HashMap, HashSet};
use std::io::stdout;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ez_config::{Config, InteractionMode};
use ez_core::fold::{FoldMap, FoldSource};
use ez_core::{DocId, Document, Key, KeyCode, Range, Registers, Selection, Transaction, movement as mv, text};
use ez_input::{
    EditCtx, EditSettings, Effect, FoldCmd, InputEngine, JumpTarget, LspRequest, Scroll, SearchState, StandardEngine,
    ViewInfo, VimEngine, WindowCmd,
};
use ez_syntax::SyntaxEngine;
use ez_workspace::FileTree;
use ratatui::crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::clipboard::SystemClipboard;
use crate::editor::{Dir, Editor, PaneId};
use crate::event::{AppEvent, EventTx};
use crate::input::{convert_key, is_mode_switch};
use crate::lsp_ui::LspState;
use crate::panel::{PanelState, PanelTab};
use crate::search_ui::SearchView;
use crate::term_ui::TermState;
use crate::theme::Theme;
use crate::ui::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Editor,
    /// The sidebar: file explorer or project search.
    Explorer,
    Search,
    /// The bottom panel (problems, output, terminals).
    Panel,
    /// The database sidebar.
    Database,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarView {
    Explorer,
    Search,
    Database,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgKind {
    Info,
    Error,
}

pub struct ExplorerState {
    pub selected: usize,
    pub scroll: usize,
    pub visible: bool,
    pub width: u16,
    /// Rows visible on the last render.
    pub height: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeAction {
    Recent(usize),
    Finder,
    Palette,
    NewFile,
    OpenFolder,
    NewProject,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Tab {
        pane: PaneId,
        idx: usize,
    },
    TabClose {
        pane: PaneId,
        idx: usize,
    },
    TabFind,
    Text {
        pane: PaneId,
        rect: Rect,
    },
    ExplorerRow(usize),
    ExplorerArea,
    SidebarBorder,
    Split {
        id: u64,
        dir: Dir,
        area: Rect,
    },
    StatusMode,
    PickerItem(usize),
    PickerToggleMode,
    MenuItem(usize),
    ConfirmButton(usize),
    CompletionItem(usize),
    Welcome(WelcomeAction),
    Overlay,
    /// Gutter of a text area: clicking toggles the fold on that line.
    Gutter {
        pane: PaneId,
        rect: Rect,
    },
    Scrollbar {
        pane: PaneId,
        rect: Rect,
    },
    ExplorerScrollbar {
        rect: Rect,
    },
    PickerScrollbar {
        rect: Rect,
    },
    SidebarTab(SidebarView),
    SearchField(usize),
    SearchToggle(usize),
    SearchRow(usize),
    SearchReplaceAll,
    PanelBorder,
    PanelTab(PanelTab),
    PanelRow(usize),
    PanelArea,
    PanelClose,
    TermTab(usize),
    TermClose(usize),
    TermNew,
    TermSplit,
    TermArea(usize),
    StatusDiagnostics,
    StatusBranch,
    Git(crate::git_ui::GitHit),
    Docker(crate::docker_ui::DockerHit),
    Wizard(crate::template_ui::WizardHit),
    Db(crate::db_ui::DbHit),
    Debug(crate::dap_ui::DebugHit),
    DbArea,
}

#[derive(Default)]
pub struct HitMap {
    items: Vec<(Rect, Hit)>,
}

impl HitMap {
    pub fn clear(&mut self) {
        self.items.clear();
    }
    pub fn push(&mut self, r: Rect, h: Hit) {
        self.items.push((r, h));
    }
    /// Topmost element under the point (later pushes are on top).
    pub fn at(&self, x: u16, y: u16) -> Option<Hit> {
        self.items
            .iter()
            .rev()
            .find(|(r, _)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
            .map(|(_, h)| *h)
    }
}

#[derive(Debug, Clone, Copy)]
enum Drag {
    Text { pane: PaneId, anchor: usize },
    Scrollbar { pane: PaneId, rect: Rect },
    ExplorerScrollbar { rect: Rect },
    Sidebar,
    Panel,
    Split { id: u64, dir: Dir, area: Rect },
}

pub struct App {
    pub editor: Editor,
    pub config: Config,
    pub theme: Theme,
    pub syntax_styles: Vec<Option<Style>>,
    pub syntax: SyntaxEngine,
    pub vim: VimEngine,
    pub standard: StandardEngine,
    pub mode: InteractionMode,
    pub registers: Registers,
    pub search: SearchState,
    pub root: PathBuf,
    pub tree: FileTree,
    pub explorer: ExplorerState,
    pub focus: Focus,
    pub overlay: Overlay,
    pub completion: Option<Completion>,
    pub message: Option<(String, MsgKind, Instant)>,
    pub cmd_history: Vec<String>,
    pub search_history: Vec<String>,
    pub last_ex: Option<String>,
    pub hits: HitMap,
    drag: Option<Drag>,
    last_click: Option<(Instant, u16, u16, u8)>,
    pub should_quit: bool,
    pub kitty_keyboard: bool,
    pub mouse_enabled: bool,
    word_cache: HashMap<DocId, (u64, Instant, Vec<String>)>,
    file_cache: Option<Vec<String>>,
    pub recent: Vec<PathBuf>,
    pub clipboard_backend: &'static str,
    /// Screen position of the focused cursor on the last render.
    pub cursor_screen: Option<(u16, u16)>,
    /// Time of the last key/mouse input (for deferred highlighting).
    pub last_input: Instant,
    /// Some visible document still shows stale highlighting.
    pub highlight_pending: bool,
    pub events: EventTx,
    pub sidebar: SidebarView,
    pub panel: PanelState,
    pub terms: TermState,
    pub search_view: SearchView,
    pub lsp: LspState,
    pub task_history: ez_tasks::TaskHistory,
    pub jumps: crate::jumps::Jumps,
    pub docker: crate::docker_ui::DockerState,
    pub http: crate::http_ui::HttpState,
    pub db: crate::db_ui::DbState,
    pub debug: crate::dap_ui::DebugState,
    /// New-project wizard state between its confirmation dialogs.
    pub pending_plan: Option<ez_templates::Plan>,
    pub pending_report: Option<ez_templates::Report>,
    /// Running task terminals: terminal id -> (task history index, name).
    pub task_runs: HashMap<u64, (usize, String)>,
    pub git: crate::git_ui::GitState,
    /// Terminal height on the last render.
    pub screen_height: u16,
}

impl App {
    pub fn new(root: PathBuf, files: Vec<PathBuf>, kitty_keyboard: bool, events: EventTx) -> App {
        let git = crate::git_ui::GitState::new(&root);
        let (config, warnings) = ez_config::load(Some(&root));
        let theme = Theme::by_name(&config.ui.theme);
        let syntax_styles = theme.syntax_table();
        let mut registers = Registers::new();
        let cb = SystemClipboard::detect();
        let clipboard_backend = cb.backend_name();
        registers.set_clipboard(Box::new(cb));
        registers.sync_unnamed = config.editor.clipboard_unnamed;
        ez_workspace::recent::push(&root);
        let lsp = LspState::new(&root, &events);
        let mut app = App {
            editor: Editor::new(),
            mode: config.ui.interaction_mode,
            explorer: ExplorerState {
                selected: 0,
                scroll: 0,
                visible: config.ui.show_explorer,
                width: config.ui.explorer_width.max(12),
                height: 20,
            },
            tree: FileTree::new(&root),
            config,
            theme,
            syntax_styles,
            syntax: {
                let mut syntax = SyntaxEngine::new();
                syntax.set_notifier(events.syntax_notifier());
                syntax
            },
            vim: VimEngine::new(),
            standard: StandardEngine::new(),
            registers,
            search: SearchState::default(),
            root,
            focus: Focus::Editor,
            overlay: Overlay::None,
            completion: None,
            message: None,
            cmd_history: Vec::new(),
            search_history: Vec::new(),
            last_ex: None,
            hits: HitMap::default(),
            drag: None,
            last_click: None,
            should_quit: false,
            kitty_keyboard,
            mouse_enabled: false,
            word_cache: HashMap::new(),
            file_cache: None,
            recent: ez_workspace::recent::load(),
            clipboard_backend,
            cursor_screen: None,
            last_input: Instant::now(),
            highlight_pending: false,
            lsp,
            events,
            sidebar: SidebarView::Explorer,
            panel: PanelState::default(),
            terms: TermState::default(),
            search_view: SearchView::default(),
            task_history: ez_tasks::TaskHistory::default(),
            jumps: Default::default(),
            docker: Default::default(),
            http: Default::default(),
            db: Default::default(),
            debug: Default::default(),
            pending_plan: None,
            pending_report: None,
            task_runs: HashMap::new(),
            git,
            screen_height: 24,
        };
        app.load_default_profile();
        if files.is_empty() {
            if app.config.ui.restore_session && app.restore_session() {
                app.msg("Restored the last session (:session forget to start fresh)");
            }
        } else {
            for f in files {
                app.open_path(&f);
            }
        }
        if let Some(w) = warnings.first() {
            app.err(w.clone());
        }
        app
    }

    // ------------------------------------------------------------------
    // Small helpers
    // ------------------------------------------------------------------

    pub fn msg(&mut self, s: impl Into<String>) {
        self.message = Some((s.into(), MsgKind::Info, Instant::now()));
    }

    pub fn err(&mut self, s: impl Into<String>) {
        self.message = Some((s.into(), MsgKind::Error, Instant::now()));
    }

    pub fn edit_settings(&self) -> EditSettings {
        EditSettings {
            tab_width: self.config.editor.tab_width.max(1),
            expand_tab: self.config.editor.expand_tab,
            auto_indent: self.config.editor.auto_indent,
            line_comment: self
                .editor
                .doc()
                .and_then(|d| d.language.as_deref())
                .and_then(ez_syntax::language_info)
                .and_then(|l| l.line_comment),
        }
    }

    pub fn engine(&self) -> &dyn InputEngine {
        if self.mode == InteractionMode::Mouse { &self.standard } else { &self.vim }
    }

    /// Text area of a pane (below its tab bar), from the last render.
    pub fn text_rect(&self, pane: PaneId) -> Option<Rect> {
        let r = *self.editor.pane_rects.get(&pane)?;
        Some(Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r })
    }

    /// Gutter: one sign column (git), line numbers, one fold column, one space.
    pub fn gutter_width(&self, doc: &Document) -> u16 {
        if self.config.editor.line_numbers == ez_config::LineNumbers::Off {
            return 3;
        }
        let digits = text::line_count(doc.rope()).to_string().len().max(3) as u16;
        digits + 3
    }

    /// Width of the right-hand vertical scrollbar for a pane (1 when wide enough).
    pub fn scrollbar_width(&self, rect: Rect, doc: &Document) -> u16 {
        u16::from(rect.width > self.gutter_width(doc) + 4)
    }

    /// Soft-wrap width for a pane's text area, or `None` when wrap is off.
    pub fn wrap_width(&self, pane: PaneId, doc: &Document) -> Option<usize> {
        if !self.config.editor.wrap {
            return None;
        }
        let r = self.text_rect(pane)?;
        let sb = self.scrollbar_width(r, doc);
        Some((r.width.saturating_sub(self.gutter_width(doc) + sb) as usize).max(1))
    }

    /// The buffer row shown at screen row `y` of a pane's text area.
    fn row_at(&self, pane: PaneId, rect: Rect, y: u16) -> Option<crate::wrap::Row> {
        let v = self.editor.panes.get(&pane)?.view()?;
        let doc = self.editor.docs.get(&v.doc)?;
        let rope = doc.rope();
        let fm = v.folds.map(rope);
        let tw = self.config.editor.tab_width.max(1);
        let layout = crate::wrap::Layout { rope, folds: &fm, tab_width: tw, wrap: self.wrap_width(pane, doc) };
        let row = y.saturating_sub(rect.y) as usize;
        let rows = layout.rows_from(v.scroll_line, row + 1);
        rows.get(row).or(rows.last()).copied()
    }

    /// Fold map of the focused view (synchronised with its document).
    pub fn fold_map(&mut self) -> FoldMap {
        let ed = &mut self.editor;
        let Some(pane) = ed.panes.get_mut(&ed.focused) else { return FoldMap::default() };
        let Some(view) = pane.tabs.get_mut(pane.active) else { return FoldMap::default() };
        let Some(doc) = ed.docs.get(&view.doc) else { return FoldMap::default() };
        view.folds.sync(doc);
        view.folds.map(doc.rope())
    }

    /// Apply a transaction to a document from outside the engines (LSP
    /// edits, replace-all), mapping the selection of every view on it.
    pub fn apply_transaction(&mut self, id: DocId, tx: Transaction) {
        if tx.is_empty() {
            return;
        }
        let focused_shows = self.editor.view().is_some_and(|v| v.doc == id);
        let before = if focused_shows {
            self.editor.view().map(|v| v.sel.clone()).unwrap_or_else(|| Selection::point(0))
        } else {
            Selection::point(0)
        };
        let Some(doc) = self.editor.docs.get_mut(&id) else { return };
        let after = doc.apply(tx.clone(), &before);
        let len = doc.len_chars();
        let focused = self.editor.focused;
        for (pid, pane) in self.editor.panes.iter_mut() {
            let active = pane.active;
            for (i, v) in pane.tabs.iter_mut().enumerate() {
                if v.doc != id {
                    continue;
                }
                v.sel = if focused_shows && *pid == focused && i == active { after.clone() } else { v.sel.map(&tx) };
                v.sel.clamp(len);
            }
        }
        self.word_cache.remove(&id);
    }

    /// Scroll so the cursor is in the middle of the view (after jumps).
    pub fn reveal_cursor_centered(&mut self) {
        self.fold_open_at_cursor();
        self.apply_scroll(Scroll::CursorCenter);
        self.ensure_visible();
    }

    fn view_info(&self) -> ViewInfo {
        let height = self.text_rect(self.editor.focused).map(|r| r.height as usize).unwrap_or(40).max(1);
        let top = self.editor.view().map(|v| v.scroll_line).unwrap_or(0);
        ViewInfo { top, height }
    }

    /// Run `f` with the active engine and an edit context for the focused view.
    pub fn with_engine<R>(&mut self, f: impl FnOnce(&mut dyn InputEngine, &mut EditCtx) -> R) -> Option<R> {
        let settings = self.edit_settings();
        let view_info = self.view_info();
        let engine: &mut dyn InputEngine =
            if self.mode == InteractionMode::Mouse { &mut self.standard } else { &mut self.vim };
        let ed = &mut self.editor;
        let pane = ed.panes.get_mut(&ed.focused)?;
        let view = pane.tabs.get_mut(pane.active)?;
        let doc = ed.docs.get_mut(&view.doc)?;
        let mut ctx = EditCtx {
            doc,
            sel: &mut view.sel,
            registers: &mut self.registers,
            search: &mut self.search,
            sticky_col: &mut view.sticky_col,
            view: view_info,
            settings,
        };
        Some(f(engine, &mut ctx))
    }

    /// Close insert sessions/undo groups before focus leaves the view.
    pub fn blur(&mut self) {
        self.with_engine(|e, c| e.on_blur(c));
        self.completion = None;
    }

    pub fn focus_pane(&mut self, id: PaneId) {
        if id != self.editor.focused || self.focus != Focus::Editor {
            self.blur();
            self.editor.focused = id;
        }
        self.focus = Focus::Editor;
    }

    pub fn set_active_tab(&mut self, idx: usize) {
        if self.editor.pane().active != idx {
            self.blur();
            let p = self.editor.pane_mut();
            if idx < p.tabs.len() {
                p.active = idx;
            }
        }
    }

    pub fn cycle_tab(&mut self, delta: isize) {
        let n = self.editor.pane().tabs.len();
        if n == 0 {
            return;
        }
        let cur = self.editor.pane().active as isize;
        self.set_active_tab(((cur + delta).rem_euclid(n as isize)) as usize);
    }

    pub fn set_mode(&mut self, m: InteractionMode) {
        self.blur();
        self.mode = m;
        self.apply_mouse_capture();
        let how = match m {
            InteractionMode::Vim => "keyboard only, terminal handles the mouse",
            InteractionMode::Mouse => "click, drag and type like a GUI editor",
            InteractionMode::Hybrid => "Vim keys plus mouse",
        };
        self.msg(format!("Interaction mode: {} ({how})", m.label()));
    }

    pub fn apply_mouse_capture(&mut self) {
        let want = self.mode != InteractionMode::Vim;
        if want != self.mouse_enabled {
            let _ = if want { execute!(stdout(), EnableMouseCapture) } else { execute!(stdout(), DisableMouseCapture) };
            self.mouse_enabled = want;
        }
    }

    // ------------------------------------------------------------------
    // Documents and workspace
    // ------------------------------------------------------------------

    pub fn load_doc(&mut self, path: &Path) -> anyhow::Result<DocId> {
        if let Some(id) = self.editor.find_doc_by_path(path) {
            return Ok(id);
        }
        let mut doc = Document::open(path)?;
        let first = text::line_text(doc.rope(), 0);
        doc.language = ez_syntax::detect(path, Some(&first)).map(str::to_string);
        Ok(self.editor.add_doc(doc))
    }

    /// Open a file (or a directory as the workspace) in the focused pane.
    pub fn open_path(&mut self, path: &Path) {
        let path = if path.is_absolute() { path.to_path_buf() } else { self.root.join(path) };
        let path = path.canonicalize().unwrap_or(path);
        if path.is_dir() {
            self.open_workspace(&path);
            return;
        }
        match self.load_doc(&path) {
            Ok(id) => {
                self.blur();
                self.editor.show_doc(id);
                self.focus = Focus::Editor;
                if let Some(i) = self.tree.reveal(&path) {
                    self.explorer.selected = i;
                }
                if !path.exists() {
                    self.msg(format!("\"{}\" [New]", ez_workspace::display_path(&path, &self.root)));
                }
            }
            Err(e) => self.err(format!("{}: {e}", path.display())),
        }
    }

    pub fn open_scratch(&mut self, name: &str, content: &str, lang: Option<&str>) {
        let mut doc = Document::from_str(content);
        doc.set_path(PathBuf::from(name));
        doc.readonly = true;
        doc.language = lang.map(str::to_string);
        let id = self.editor.add_doc(doc);
        self.blur();
        self.editor.show_doc(id);
        self.focus = Focus::Editor;
    }

    pub fn open_workspace(&mut self, path: &Path) {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        self.save_session();
        self.root = path.clone();
        self.tree = FileTree::new(&path);
        self.explorer.selected = 0;
        self.explorer.scroll = 0;
        self.file_cache = None;
        let (config, warnings) = ez_config::load(Some(&path));
        self.config = config;
        self.registers.sync_unnamed = self.config.editor.clipboard_unnamed;
        self.theme = Theme::by_name(&self.config.ui.theme);
        self.syntax_styles = self.theme.syntax_table();
        ez_workspace::recent::push(&path);
        self.recent = ez_workspace::recent::load();
        let _ = std::env::set_current_dir(&path);
        self.lsp.reset(&path, &self.events.clone());
        self.search_view = SearchView::default();
        self.git_open_workspace();
        self.load_default_profile();
        self.docker = Default::default();
        self.http = Default::default();
        self.db = Default::default();
        match warnings.first() {
            Some(w) => self.err(w.clone()),
            None => self.msg(format!("Workspace: {}", path.display())),
        }
    }

    pub fn save_current(&mut self, path: Option<PathBuf>) -> bool {
        let root = self.root.clone();
        let Some(doc) = self.editor.doc_mut() else { return false };
        if doc.readonly && path.is_none() {
            self.err("E45: 'readonly' buffer (use :w <path> to save a copy)");
            return false;
        }
        let res = match path {
            Some(p) => {
                let p = if p.is_absolute() { p } else { root.join(p) };
                doc.readonly = false;
                let first = text::line_text(doc.rope(), 0);
                if let Some(lang) = ez_syntax::detect(&p, Some(&first)) {
                    doc.language = Some(lang.to_string());
                }
                doc.save_to(&p)
            }
            None => {
                if doc.path().is_none() {
                    self.overlay = Overlay::Prompt(Prompt {
                        title: "Save as".into(),
                        input: LineInput::default(),
                        action: PromptAction::SaveAs,
                    });
                    return false;
                }
                doc.save()
            }
        };
        match res {
            Ok(bytes) => {
                let d = self.editor.doc().unwrap();
                let name = d.path().map(|p| ez_workspace::display_path(p, &root)).unwrap_or_default();
                let lines = text::line_count(d.rope());
                self.msg(format!("\"{name}\" {lines}L, {bytes}B written"));
                self.tree.refresh();
                self.file_cache = None;
                true
            }
            Err(e) => {
                self.err(format!("Save failed: {e}"));
                false
            }
        }
    }

    pub fn save_all(&mut self) -> usize {
        let mut n = 0;
        let mut errors = Vec::new();
        for d in self.editor.docs.values_mut() {
            if d.is_modified() && d.path().is_some() && !d.readonly {
                match d.save() {
                    Ok(_) => n += 1,
                    Err(e) => errors.push(format!("{}: {e}", d.display_name())),
                }
            }
        }
        if let Some(e) = errors.first() {
            self.err(e.clone());
        }
        self.tree.refresh();
        n
    }

    /// Ask before quitting when there are unsaved changes.
    pub fn request_quit(&mut self, force: bool) {
        let modified: Vec<String> = self.editor.modified_docs().iter().map(|d| d.display_name()).collect();
        if force || modified.is_empty() {
            self.should_quit = true;
            return;
        }
        if self.mode == InteractionMode::Mouse {
            self.overlay = Overlay::Confirm(Confirm {
                title: "Unsaved changes".into(),
                message: format!("Save changes to {}?", modified.join(", ")),
                buttons: vec![
                    ("Save all & quit".into(), ConfirmAction::SaveAllQuit),
                    ("Discard & quit".into(), ConfirmAction::QuitDiscard),
                    ("Cancel".into(), ConfirmAction::Cancel),
                ],
                selected: 0,
            });
        } else {
            self.err(format!("E37: No write since last change: {} (add ! to override)", modified.join(", ")));
        }
    }

    /// Close a tab, asking first if its document would be lost unsaved.
    pub fn request_close_tab(&mut self, pane: PaneId, idx: usize, force: bool) {
        let Some(view) = self.editor.panes.get(&pane).and_then(|p| p.tabs.get(idx)) else { return };
        let doc_id = view.doc;
        let shown_elsewhere =
            self.editor.panes.values().flat_map(|p| p.tabs.iter()).filter(|v| v.doc == doc_id).count() > 1;
        let modified = self.editor.docs.get(&doc_id).is_some_and(|d| d.is_modified());
        if modified && !shown_elsewhere && !force {
            let name = self.editor.docs[&doc_id].display_name();
            if self.mode == InteractionMode::Mouse {
                self.overlay = Overlay::Confirm(Confirm {
                    title: "Unsaved changes".into(),
                    message: format!("Save changes to {name} before closing?"),
                    buttons: vec![
                        ("Save".into(), ConfirmAction::CloseTabSave { pane, idx }),
                        ("Don't save".into(), ConfirmAction::CloseTabDiscard { pane, idx }),
                        ("Cancel".into(), ConfirmAction::Cancel),
                    ],
                    selected: 0,
                });
            } else {
                self.err("E37: No write since last change (add ! to override)");
            }
            return;
        }
        if pane == self.editor.focused {
            self.blur();
        }
        if let Some(id) = self.editor.close_tab(pane, idx) {
            self.syntax.forget(id.0);
            self.word_cache.remove(&id);
        }
    }

    /// `:q` semantics: close the tab; quit when nothing is left.
    pub fn quit_tab(&mut self, force: bool) {
        let total: usize = self.editor.panes.values().map(|p| p.tabs.len()).sum();
        let pane = self.editor.focused;
        let has_tab = !self.editor.pane().tabs.is_empty();
        if total <= 1 {
            if has_tab {
                let idx = self.editor.pane().active;
                let doc_mod = self.editor.doc().is_some_and(|d| d.is_modified());
                if doc_mod && !force {
                    self.request_quit(false);
                    return;
                }
                let _ = idx;
            }
            self.request_quit(force);
            return;
        }
        if !has_tab {
            self.editor.close_pane(pane);
            return;
        }
        let idx = self.editor.pane().active;
        self.request_close_tab(pane, idx, force);
    }

    pub fn file_list(&mut self) -> Vec<String> {
        if self.file_cache.is_none() {
            self.file_cache = Some(ez_workspace::list_files(&self.root, 100_000));
        }
        self.file_cache.clone().unwrap_or_default()
    }

    pub fn invalidate_files(&mut self) {
        self.file_cache = None;
        self.tree.refresh();
    }

    pub fn default_browse_dir(&self) -> PathBuf {
        self.editor
            .doc()
            .and_then(|d| d.path())
            .and_then(|p| p.parent())
            .filter(|p| p.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.root.clone())
    }

    pub fn open_finder(&mut self, query: &str) {
        let q = query.trim();
        if q.starts_with('/') || q.starts_with("~/") || q == "~" || q.starts_with("./") || q.starts_with("../") {
            let p = ez_workspace::resolve(&self.root, q);
            if p.is_dir() {
                self.open_file_browser(&p, "");
                return;
            }
            if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.open_file_browser(parent, &name);
                return;
            }
        }
        let files = self.file_list();
        let items = files
            .into_iter()
            .map(|f| PickItem { action: PickAction::OpenFile(self.root.join(&f)), label: f, detail: String::new() })
            .collect();
        let mut p = Picker::new("File finder", items, true);
        p.finder = Some(FinderMode::Workspace);
        p.input.set(query);
        p.refilter();
        self.overlay = Overlay::Picker(p);
    }

    pub fn open_file_browser(&mut self, dir: &Path, query: &str) {
        let dir = if dir.is_dir() {
            dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
        } else {
            self.default_browse_dir()
        };
        let mut dirs_out = Vec::new();
        let mut files_out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or_else(|_| path.is_dir());
                if is_dir {
                    dirs_out.push((name, path));
                } else {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    files_out.push((name, path, size));
                }
            }
        }
        dirs_out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.0.cmp(&b.0)));
        files_out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.0.cmp(&b.0)));

        let mut items = Vec::with_capacity(1 + dirs_out.len() + files_out.len());
        if let Some(parent) = dir.parent() {
            items.push(PickItem {
                label: "..".into(),
                detail: "parent folder".into(),
                action: PickAction::BrowseDir(parent.to_path_buf()),
            });
        }
        for (name, path) in dirs_out {
            items.push(PickItem {
                label: format!("{name}/"),
                detail: "folder".into(),
                action: PickAction::BrowseDir(path),
            });
        }
        for (name, path, size) in files_out {
            items.push(PickItem { label: name, detail: format_file_size(size), action: PickAction::OpenFile(path) });
        }
        let shown = ez_workspace::display_path(&dir, &self.root);
        let title = if shown.is_empty() { "File finder — .".into() } else { format!("File finder — {shown}") };
        let mut p = Picker::new(&title, items, true);
        p.finder = Some(FinderMode::Browse(dir));
        p.input.set(query);
        p.refilter();
        self.overlay = Overlay::Picker(p);
    }

    fn toggle_finder_mode(&mut self, mode: &FinderMode) {
        match mode {
            FinderMode::Workspace => {
                let dir = self.default_browse_dir();
                self.open_file_browser(&dir, "");
            }
            FinderMode::Browse(_) => self.open_finder(""),
        }
    }

    pub fn open_palette(&mut self) {
        let items = crate::commands::COMMANDS
            .iter()
            .map(|c| {
                let label = if c.args.is_empty() { format!(":{}", c.name) } else { format!(":{} {}", c.name, c.args) };
                let action = if c.args.is_empty() || c.args.starts_with('[') {
                    PickAction::RunCommand(c.name.to_string())
                } else {
                    PickAction::FillCommand(format!("{} ", c.name))
                };
                PickItem { label, detail: c.desc.to_string(), action }
            })
            .collect();
        self.overlay = Overlay::Picker(Picker::new("Command palette", items, false));
    }

    pub fn open_recent(&mut self) {
        let items = self
            .recent
            .iter()
            .map(|p| PickItem {
                label: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                detail: ez_workspace::display_path(p, Path::new("/nonexistent")),
                action: PickAction::OpenWorkspace(p.clone()),
            })
            .collect();
        self.overlay = Overlay::Picker(Picker::new("Recent workspaces", items, true));
    }

    pub fn open_buffers(&mut self) {
        let items = self
            .editor
            .docs
            .values()
            .map(|d| PickItem {
                label: format!("{}{}", d.display_name(), if d.is_modified() { " ●" } else { "" }),
                detail: d.path().map(|p| ez_workspace::display_path(p, &self.root)).unwrap_or_default(),
                action: PickAction::SwitchBuffer(d.id),
            })
            .collect();
        self.overlay = Overlay::Picker(Picker::new("Open buffers", items, true));
    }

    // ------------------------------------------------------------------
    // Event dispatch
    // ------------------------------------------------------------------

    pub fn handle_app_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Input(e) => self.handle_event(e),
            AppEvent::Lsp(e) => self.on_lsp_event(e),
            AppEvent::Term => {
                self.events.term_handled();
                self.on_term_output();
            }
            // New highlights are picked up by the redraw that follows.
            AppEvent::Syntax => self.events.syntax_handled(),
            AppEvent::Apply(f) => f(self),
        }
    }

    /// Work done once per batch of events, before drawing.
    pub fn after_events(&mut self) {
        self.lsp_sync();
        self.git_after_events();
        self.docker_after_events();
        if !self.engine().is_inserting() {
            self.lsp.signature = None;
        }
    }

    /// Whether the main loop should wake up soon for deferred work.
    pub fn wants_wakeup(&self) -> bool {
        self.highlight_pending || self.lsp.wants_wakeup() || self.git_wants_wakeup() || self.docker_wants_wakeup()
    }

    pub fn shutdown(&mut self) {
        self.save_session();
        self.lsp.shutdown();
        self.terms.kill_all();
    }

    pub fn handle_event(&mut self, ev: Event) {
        if matches!(ev, Event::Key(_) | Event::Mouse(_) | Event::Paste(_)) {
            self.last_input = Instant::now();
        }
        match ev {
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if let Some(key) = convert_key(k) {
                    self.handle_key(key);
                }
            }
            Event::Mouse(m) if self.mouse_enabled => self.handle_mouse(m),
            Event::Paste(s) => self.handle_paste(&s),
            _ => {}
        }
        self.tick();
    }

    /// Periodic housekeeping: expire status messages.
    pub fn tick(&mut self) {
        if let Some((_, kind, at)) = &self.message {
            let ttl = if *kind == MsgKind::Error { 8 } else { 4 };
            if at.elapsed() > Duration::from_secs(ttl) {
                self.message = None;
            }
        }
    }

    fn handle_paste(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        match &mut self.overlay {
            Overlay::CommandLine(c) => {
                c.input.insert_str(&s);
                return;
            }
            Overlay::Picker(p) => {
                p.input.insert_str(&s);
                p.refilter();
                return;
            }
            Overlay::Prompt(p) => {
                p.input.insert_str(&s);
                return;
            }
            Overlay::Wizard(_) => {
                self.wizard_paste(&s);
                return;
            }
            _ => {}
        }
        match self.focus {
            Focus::Panel if self.panel.tab == PanelTab::Terminal => {
                self.terminal_paste(&s);
                return;
            }
            Focus::Panel if self.panel.tab == PanelTab::Console => {
                self.console_paste(&s);
                return;
            }
            Focus::Search => {
                let f = self.search_view.field;
                if f < crate::search_ui::RESULTS {
                    self.search_view.fields[f].insert_str(&s);
                    if f != crate::search_ui::REPLACE {
                        self.run_project_search();
                    }
                }
                return;
            }
            Focus::Editor => {}
            _ => return,
        }
        if self.git_screen_active() {
            self.git_paste(&s);
            return;
        }
        self.with_engine(|_, ctx| {
            ctx.doc.begin_undo_group();
            ez_input::ops::insert_text(ctx, &s);
            ctx.doc.end_undo_group();
        });
        self.ensure_visible();
    }

    pub fn handle_key(&mut self, key: Key) {
        // Global keys.
        if is_mode_switch(&key) || key == Key::plain(KeyCode::F(2)) {
            let next = self.mode.next();
            self.set_mode(next);
            return;
        }
        if self.overlay.is_none() && key.mods.alt && !key.mods.ctrl {
            match key.code {
                KeyCode::Char('f') => return self.open_search(None),
                KeyCode::Char('j') => return self.toggle_panel(),
                KeyCode::Char('t') => return self.toggle_terminal_focus(),
                KeyCode::Char('g') => return self.toggle_git(),
                KeyCode::Char('m') => return self.show_panel(PanelTab::Problems, true),
                _ => {}
            }
        }
        // A focused terminal receives everything except the Alt shortcuts above.
        if self.overlay.is_none()
            && self.focus == Focus::Panel
            && self.panel.tab == PanelTab::Terminal
            && !(key.mods.alt && matches!(key.code, KeyCode::Char('e') | KeyCode::Char('.') | KeyCode::Char(',')))
        {
            self.terminal_key(key);
            return;
        }
        if self.overlay.is_none() && self.debug_global_key(key) {
            return;
        }
        if self.overlay.is_none() && self.docker.open && self.focus == Focus::Editor {
            if key.mods.alt && key.code == KeyCode::Char('e') {
                self.close_docker();
                self.toggle_explorer_focus();
            } else {
                self.docker_key(key);
            }
            return;
        }
        if self.overlay.is_none() && self.git_screen_active() && self.focus == Focus::Editor {
            if key.mods.alt && key.code == KeyCode::Char('e') {
                self.close_git();
                self.toggle_explorer_focus();
            } else {
                self.git_key(key);
            }
            return;
        }
        if self.overlay.is_none() {
            if key == Key::plain(KeyCode::F(1)) || (key.mods.ctrl && key.mods.shift && key.code == KeyCode::Char('p')) {
                self.blur();
                self.open_palette();
                return;
            }
            if key == Key::ctrl('p') && self.completion.is_none() {
                self.blur();
                self.open_finder("");
                return;
            }
            if key == Key::ctrl('o') && self.mode == InteractionMode::Mouse && self.completion.is_none() {
                self.blur();
                self.open_finder("");
                return;
            }
            if key == Key::alt('e') {
                self.toggle_explorer_focus();
                return;
            }
            if key == Key::alt('w') {
                self.request_close_active();
                return;
            }
            if key.mods.alt && (key.code == KeyCode::Char('.') || key.code == KeyCode::Char(',')) {
                self.cycle_tab(if key.code == KeyCode::Char('.') { 1 } else { -1 });
                return;
            }
        }
        if !self.overlay.is_none() {
            self.overlay_key(key);
            return;
        }
        match self.focus {
            Focus::Explorer => self.explorer_key(key),
            Focus::Database => self.db_sidebar_key(key),
            Focus::Search => self.search_key(key),
            Focus::Panel => self.panel_key(key),
            Focus::Editor => self.editor_key(key),
        }
    }

    fn request_close_active(&mut self) {
        if self.editor.pane().tabs.is_empty() {
            let id = self.editor.focused;
            self.editor.close_pane(id);
        } else {
            let pane = self.editor.focused;
            let idx = self.editor.pane().active;
            self.request_close_tab(pane, idx, false);
        }
    }

    pub fn toggle_explorer_focus(&mut self) {
        if self.sidebar != SidebarView::Explorer {
            self.sidebar = SidebarView::Explorer;
            self.explorer.visible = true;
            self.blur();
            self.focus = Focus::Explorer;
        } else if !self.explorer.visible {
            self.explorer.visible = true;
            self.blur();
            self.focus = Focus::Explorer;
        } else if self.focus == Focus::Explorer {
            self.explorer.visible = false;
            self.focus = Focus::Editor;
        } else {
            self.blur();
            self.focus = Focus::Explorer;
        }
    }

    fn editor_key(&mut self, key: Key) {
        if key.code == KeyCode::Enter
            && (key.mods.ctrl || key.mods.alt)
            && self.editor.doc().is_some_and(crate::http_ui::is_http_doc)
        {
            return self.http_send();
        }
        if key.code == KeyCode::Enter
            && (key.mods.ctrl || key.mods.alt)
            && self.editor.doc().is_some_and(crate::db_ui::is_sql_doc)
        {
            return self.sql_command("");
        }
        if self.editor.view().is_none() {
            // Empty pane: a few keys still make sense.
            match key.code {
                KeyCode::Char(':') => self.open_cmdline(':', ""),
                KeyCode::Char('i') | KeyCode::Char('e') if key.mods == ez_core::Mods::NONE => {
                    let id = self.editor.add_doc(Document::new());
                    self.editor.show_doc(id);
                }
                _ => {
                    if key == Key::ctrl('n') {
                        let id = self.editor.add_doc(Document::new());
                        self.editor.show_doc(id);
                    } else if key == Key::ctrl('q') {
                        self.request_quit(false);
                    } else if (key == Key::ctrl('w') || key.code == KeyCode::Char('h')) && self.explorer.visible {
                        self.focus = Focus::Explorer;
                    }
                }
            }
            return;
        }

        // Completion popup interception.
        if let Some(comp) = &mut self.completion {
            let n = comp.items.len();
            match (key.code, key.mods.ctrl) {
                (KeyCode::Char('n'), true) | (KeyCode::Down, _) => {
                    comp.selected = (comp.selected + 1) % n;
                    return;
                }
                (KeyCode::Char('p'), true) | (KeyCode::Up, _) => {
                    comp.selected = (comp.selected + n - 1) % n;
                    return;
                }
                (KeyCode::Tab, _) | (KeyCode::Enter, _) => {
                    self.accept_completion();
                    return;
                }
                (KeyCode::Esc, _) => {
                    self.completion = None;
                }
                _ => {}
            }
        }
        if key == Key::ctrl(' ') {
            self.update_completion(true, true);
            return;
        }

        let before_line = self.cursor_line();
        let fx = self.with_engine(|e, ctx| e.handle_key(key, ctx)).unwrap_or_default();
        self.after_cursor_move(before_line, key);
        self.ensure_visible();
        self.process_effects(fx);
        let printable = key.printable().is_some() || key.code == KeyCode::Backspace;
        self.update_completion(printable, false);
        if self.engine().is_inserting() {
            match key.printable() {
                Some('(') | Some(',') => self.lsp_request_quiet(LspRequest::SignatureHelp),
                Some(')') => self.lsp.signature = None,
                _ => {}
            }
        }
    }

    /// Ask for signature help without complaining when no server is there.
    fn lsp_request_quiet(&mut self, req: LspRequest) {
        let supported = self
            .editor
            .doc()
            .and_then(|d| d.language.clone())
            .is_some_and(|l| self.lsp.manager.as_ref().is_some_and(|m| m.supports(&l)) && self.lsp.any_running());
        if supported {
            let msg = self.message.take();
            self.lsp_request(req);
            self.message = msg;
        }
    }

    pub fn cursor_line(&self) -> Option<usize> {
        let v = self.editor.view()?;
        let d = self.editor.docs.get(&v.doc)?;
        Some(d.rope().char_to_line(v.sel.primary().head.min(d.len_chars())))
    }

    /// Keep the cursor out of closed folds: vertical steps skip over them
    /// (a closed fold counts as one line), other jumps open them.
    fn after_cursor_move(&mut self, before: Option<usize>, key: Key) {
        let Some(line) = self.cursor_line() else { return };
        let fm = self.fold_map();
        if fm.is_empty() || !fm.is_hidden(line) {
            return;
        }
        let vertical = matches!(key.code, KeyCode::Char('j') | KeyCode::Char('k') | KeyCode::Up | KeyCode::Down)
            || key == Key::ctrl('n')
            || key == Key::ctrl('p');
        if !vertical {
            self.fold_open_at_cursor();
            return;
        }
        let header = fm.display_line(line);
        let count = self.editor.doc().map(|d| text::line_count(d.rope())).unwrap_or(1);
        let target = match before {
            Some(b) if b == header && line > b => fm.next_visible(header, count).unwrap_or(header),
            _ => header,
        };
        let tw = self.config.editor.tab_width.max(1);
        let Some(doc) = self.editor.doc() else { return };
        let rope = doc.rope().clone();
        let Some(v) = self.editor.view_mut() else { return };
        let col = v.sticky_col.unwrap_or_else(|| text::visual_col(&rope, v.sel.primary().head, tw));
        let p = text::pos_at_visual_col(&rope, target, col, tw);
        v.sel = Selection::point(p);
    }

    pub fn fold_open_at_cursor(&mut self) {
        let Some(line) = self.cursor_line() else { return };
        self.fold_map();
        let ed = &mut self.editor;
        let Some(pane) = ed.panes.get_mut(&ed.focused) else { return };
        let Some(view) = pane.tabs.get_mut(pane.active) else { return };
        if let Some(doc) = ed.docs.get(&view.doc) {
            view.folds.open(doc.rope(), line);
        }
    }

    /// Fold ranges for a document from its language server or syntax tree,
    /// when they are current; `None` means fold by indentation.
    fn fold_ranges_for(&self, doc: DocId) -> Option<Vec<(usize, usize)>> {
        let doc = self.editor.docs.get(&doc)?;
        if let Some(r) = self.lsp.fold_ranges(doc).filter(|r| !r.is_empty()) {
            return Some(r.to_vec());
        }
        self.syntax.fold_ranges(doc.id.0, doc.version()).filter(|r| !r.is_empty())
    }

    pub fn fold_cmd(&mut self, cmd: FoldCmd) {
        let Some(line) = self.cursor_line() else { return };
        let tw = self.config.editor.tab_width.max(1);
        self.fold_map();
        let ranges = self.editor.view().and_then(|v| self.fold_ranges_for(v.doc));
        let src = ranges.as_deref().map_or(FoldSource::Indent(tw), FoldSource::Ranges);
        let ed = &mut self.editor;
        let Some(pane) = ed.panes.get_mut(&ed.focused) else { return };
        let Some(view) = pane.tabs.get_mut(pane.active) else { return };
        let Some(doc) = ed.docs.get(&view.doc) else { return };
        let rope = doc.rope();
        let ok = match cmd {
            FoldCmd::Close => view.folds.close(rope, line, &src),
            FoldCmd::Open => view.folds.open(rope, line),
            FoldCmd::Toggle => view.folds.toggle(rope, line, &src),
            FoldCmd::OpenAll => {
                view.folds.open_all();
                true
            }
            FoldCmd::CloseAll => {
                view.folds.close_all(rope, &src);
                true
            }
        };
        // The cursor moves to the header of the fold that hides it.
        let fm = view.folds.map(rope);
        if fm.is_hidden(line) {
            let header = fm.display_line(line);
            view.sel = Selection::point(text::first_non_blank(rope, header));
        }
        if !ok && matches!(cmd, FoldCmd::Close | FoldCmd::Toggle) {
            self.err("E490: No fold found");
        }
        self.ensure_visible();
    }

    /// Toggle the fold on a line clicked in the gutter. False if none.
    fn toggle_fold_at(&mut self, pane: PaneId, line: usize) -> bool {
        let tw = self.config.editor.tab_width.max(1);
        let doc_id = self.editor.panes.get(&pane).and_then(|p| p.tabs.get(p.active)).map(|v| v.doc);
        let ranges = doc_id.and_then(|d| self.fold_ranges_for(d));
        let src = ranges.as_deref().map_or(FoldSource::Indent(tw), FoldSource::Ranges);
        let ed = &mut self.editor;
        let Some(view) = ed.panes.get_mut(&pane).and_then(|p| p.view_mut()) else { return false };
        let Some(doc) = ed.docs.get(&view.doc) else { return false };
        view.folds.sync(doc);
        let rope = doc.rope();
        let fm = view.folds.map(rope);
        if fm.closed_at(line).is_some() {
            return view.folds.open(rope, line);
        }
        // Only lines that start a block fold from the gutter.
        match src.fold_starting_at(rope, line) {
            Some(_) => view.folds.close(rope, line, &src),
            None => false,
        }
    }

    fn accept_completion(&mut self) {
        let Some(comp) = self.completion.take() else { return };
        let Some(item) = comp.items.get(comp.selected).cloned() else { return };
        let lsp_item = item.lsp.and_then(|i| self.lsp.completion.as_ref().and_then(|c| c.items.get(i).cloned()));
        let head = self.editor.view().map(|v| v.sel.primary().head).unwrap_or(comp.start);
        // The server may ask to replace more than the typed word.
        let start = match (&lsp_item, self.editor.doc()) {
            (Some(it), Some(doc)) if it.edit_range.is_some() => {
                let enc = doc
                    .path()
                    .and_then(|p| self.lsp.manager.as_ref().map(|m| m.encoding_for(p)))
                    .unwrap_or(ez_lsp::PositionEncoding::Utf16);
                ez_lsp::lsp_to_char(doc.rope(), it.edit_range.unwrap().start, enc).min(head)
            }
            _ => comp.start,
        };
        if start == comp.start && !item.insert.contains('\n') {
            // Type it through the engine so dot-repeat records it.
            let n = head.saturating_sub(start);
            let mut keys = vec![Key::plain(KeyCode::Backspace); n];
            keys.extend(item.insert.chars().map(Key::char));
            for k in keys {
                let fx = self.with_engine(|e, ctx| e.handle_key(k, ctx)).unwrap_or_default();
                self.process_effects(fx);
            }
        } else {
            let text = item.insert.clone();
            self.with_engine(|_, ctx| {
                let end = start + text.chars().count();
                ctx.apply_with_cursors(vec![(ez_core::Change::replace(start, head, text), end)]);
            });
        }
        if let Some(it) = lsp_item
            && !it.additional_edits.is_empty()
            && let Some(id) = self.editor.view().map(|v| v.doc)
        {
            self.apply_text_edits(id, &it.additional_edits);
        }
        self.ensure_visible();
    }

    fn words_of(&mut self, id: DocId) -> Vec<String> {
        let Some(doc) = self.editor.docs.get(&id) else { return Vec::new() };
        let v = doc.version();
        // Re-scanning on every keystroke is wasteful: a word list that is a
        // couple of seconds old is good enough for completion.
        if let Some((ver, at, words)) = self.word_cache.get(&id)
            && (*ver == v || at.elapsed() < Duration::from_secs(2))
        {
            return words.clone();
        }
        let mut set = HashSet::new();
        let mut cur = String::new();
        for c in doc.rope().chars().take(2_000_000) {
            if text::is_word_char(c) {
                cur.push(c);
            } else {
                if cur.chars().count() >= 3 && !cur.chars().next().unwrap().is_ascii_digit() {
                    set.insert(std::mem::take(&mut cur));
                }
                cur.clear();
            }
            if set.len() > 50_000 {
                break;
            }
        }
        if cur.chars().count() >= 3 {
            set.insert(cur);
        }
        let words: Vec<String> = set.into_iter().collect();
        self.word_cache.insert(id, (v, Instant::now(), words.clone()));
        words
    }

    /// Recompute the completion popup after a key in insert mode.
    pub fn update_completion(&mut self, typed: bool, force: bool) {
        if (!self.config.editor.autocomplete && !force) || !self.engine().is_inserting() || self.focus != Focus::Editor
        {
            self.completion = None;
            return;
        }
        if !typed && !force {
            self.completion = None;
            return;
        }
        let Some(view) = self.editor.view() else { return };
        let Some(doc) = self.editor.docs.get(&view.doc) else { return };
        let head = view.sel.primary().head.min(doc.len_chars());
        let rope = doc.rope();
        let mut s = head;
        while s > 0 && text::is_word_char(rope.char(s - 1)) {
            s -= 1;
        }
        // Do not complete in the middle of a word.
        if text::char_at(rope, head).is_some_and(text::is_word_char) {
            self.completion = None;
            return;
        }
        let prefix: String = rope.slice(s..head).to_string();
        // Member access (`.`, `->`, `::`) asks the language server even with no prefix.
        let before = if s > 0 { Some(rope.char(s - 1)) } else { None };
        let trigger = matches!(before, Some('.') | Some('>') | Some(':'));
        let doc_id = doc.id;
        let min = if force { 1 } else { self.config.editor.autocomplete_min_chars.max(1) };
        if prefix.is_empty() && !trigger && !force {
            self.completion = None;
            return;
        }
        let have_lsp = self.lsp_complete(s, &prefix);
        // `have_lsp` means results for this word start are already cached.
        if prefix.chars().count() < min && !force && !(trigger && have_lsp) {
            self.completion = None;
            return;
        }
        let lower = prefix.to_lowercase();
        let mut items: Vec<CompItem> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(cache) = self.lsp.completion.as_ref().filter(|c| c.doc == doc_id && c.start == s) {
            let mut scored: Vec<(u8, &str, usize)> = cache
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, it)| {
                    let key = it.filter_text.as_deref().unwrap_or(&it.label);
                    let kl = key.to_lowercase();
                    let rank = if lower.is_empty() || key.starts_with(&prefix) {
                        0
                    } else if kl.starts_with(&lower) {
                        1
                    } else if is_subsequence(&lower, &kl) {
                        2
                    } else {
                        return None;
                    };
                    Some((rank, it.sort_text.as_deref().unwrap_or(&it.label), i))
                })
                .collect();
            scored.sort();
            for (_, _, i) in scored.into_iter().take(50) {
                let it = &cache.items[i];
                seen.insert(it.insert_text.clone());
                items.push(CompItem {
                    label: it.label.trim().to_string(),
                    kind: it.kind.clone().unwrap_or_default(),
                    detail: it.detail.clone(),
                    insert: it.insert_text.clone(),
                    lsp: Some(i),
                });
            }
        }
        if !prefix.is_empty() {
            let ids: Vec<DocId> = self.editor.docs.keys().copied().collect();
            let mut all = HashSet::new();
            for id in ids {
                for w in self.words_of(id) {
                    all.insert(w);
                }
            }
            let mut words: Vec<String> = all
                .into_iter()
                .filter(|w| *w != prefix && w.to_lowercase().starts_with(&lower) && !seen.contains(w))
                .collect();
            words.sort_by(|a, b| {
                let ca = !a.starts_with(&prefix);
                let cb = !b.starts_with(&prefix);
                ca.cmp(&cb).then(a.len().cmp(&b.len())).then(a.cmp(b))
            });
            let room = 12usize.saturating_sub(items.len().min(12)).max(if items.is_empty() { 12 } else { 4 });
            items.extend(words.into_iter().take(room).map(|w| CompItem {
                label: w.clone(),
                kind: "word".into(),
                detail: None,
                insert: w,
                lsp: None,
            }));
        }
        // Nothing to add when the only candidate is what is already typed.
        if items.len() == 1 && items[0].insert == prefix {
            items.clear();
        }
        let selected = self.completion.as_ref().filter(|c| c.start == s).map(|c| c.selected).unwrap_or(0);
        self.completion = if items.is_empty() {
            None
        } else {
            Some(Completion { selected: selected.min(items.len() - 1), items, prefix, start: s })
        };
    }

    pub fn process_effects(&mut self, fx: Vec<Effect>) {
        for e in fx {
            match e {
                Effect::Command(c) => self.run_command(&c),
                Effect::OpenCommandLine(pre) => self.open_cmdline(':', &pre),
                Effect::OpenSearch { forward } => self.open_cmdline(if forward { '/' } else { '?' }, ""),
                Effect::Window(w) => self.window_cmd(w),
                Effect::Scroll(s) => self.apply_scroll(s),
                Effect::NextTab => self.cycle_tab(1),
                Effect::PrevTab => self.cycle_tab(-1),
                Effect::Lsp(r) => self.lsp_request(r),
                Effect::Fold(f) => self.fold_cmd(f),
                Effect::Jump { target: JumpTarget::Diagnostic, forward } => self.jump_diagnostic(forward),
                Effect::Jump { target: JumpTarget::GitHunk, forward } => self.jump_hunk(forward),
                Effect::Message(m) => self.msg(m),
                Effect::Error(m) => self.err(m),
                Effect::RepeatLastCommand => {
                    if let Some(c) = self.last_ex.clone() {
                        self.run_command(&c);
                    }
                }
                Effect::PushJump(pos) => self.push_jump(pos),
                Effect::JumpOlder(n) => self.jump_list(true, n),
                Effect::JumpNewer(n) => self.jump_list(false, n),
                Effect::SetGlobalMark { mark, pos } => self.set_global_mark(mark, pos),
                Effect::GotoGlobalMark { mark, exact } => self.goto_global_mark(mark, exact),
            }
        }
    }

    pub fn open_cmdline(&mut self, kind: char, prefill: &str) {
        self.completion = None;
        let saved = self.editor.view().map(|v| (v.sel.clone(), v.scroll_line, v.scroll_col));
        let mut cl = CommandLine {
            kind,
            input: LineInput::with(prefill),
            history_pos: None,
            completions: Vec::new(),
            comp_sel: None,
            saved: if kind == ':' { None } else { saved },
        };
        if kind == ':' {
            cl.completions = crate::commands::complete(prefill);
        }
        self.overlay = Overlay::CommandLine(cl);
    }

    pub fn window_cmd(&mut self, w: WindowCmd) {
        match w {
            WindowCmd::Left | WindowCmd::Right | WindowCmd::Up | WindowCmd::Down => {
                let (dx, dy) = match w {
                    WindowCmd::Left => (-1, 0),
                    WindowCmd::Right => (1, 0),
                    WindowCmd::Up => (0, -1),
                    _ => (0, 1),
                };
                match self.editor.neighbor(dx, dy) {
                    Some(p) => self.focus_pane(p),
                    None if dx < 0 && self.explorer.visible => {
                        self.blur();
                        self.focus = Focus::Explorer;
                    }
                    None => {}
                }
            }
            WindowCmd::Next | WindowCmd::Prev => {
                let ids = self.editor.pane_ids();
                if let Some(i) = ids.iter().position(|p| *p == self.editor.focused) {
                    let n = ids.len() as isize;
                    let d = if w == WindowCmd::Next { 1 } else { -1 };
                    let next = ids[((i as isize + d).rem_euclid(n)) as usize];
                    self.focus_pane(next);
                }
            }
            WindowCmd::SplitVertical | WindowCmd::SplitHorizontal => {
                self.blur();
                self.editor.split(if w == WindowCmd::SplitVertical { Dir::Vertical } else { Dir::Horizontal });
            }
            WindowCmd::Close => {
                if self.editor.panes.len() > 1 {
                    self.blur();
                    let id = self.editor.focused;
                    self.editor.close_pane(id);
                } else {
                    self.err("E444: Cannot close last window");
                }
            }
            WindowCmd::Only => {
                self.blur();
                self.editor.only();
            }
        }
    }

    fn apply_scroll(&mut self, s: Scroll) {
        let Some(rect) = self.text_rect(self.editor.focused) else { return };
        let h = rect.height as usize;
        let Some(doc_id) = self.editor.view().map(|v| v.doc) else { return };
        let rope = self.editor.docs[&doc_id].rope().clone();
        let last = text::line_count(&rope).saturating_sub(1);
        let so = self.config.editor.scrolloff.min(h.saturating_sub(1) / 2);
        let wrap = self.wrap_width(self.editor.focused, &self.editor.docs[&doc_id]);
        let tw = self.config.editor.tab_width.max(1);
        let fm = self.fold_map();
        let layout = crate::wrap::Layout { rope: &rope, folds: &fm, tab_width: tw, wrap };
        let count = last + 1;
        let Some(view) = self.editor.view_mut() else { return };
        let head = view.sel.primary().head.min(rope.len_chars());
        let line = fm.display_line(rope.char_to_line(head));
        let seg = if line == rope.char_to_line(head) { layout.row_of(line, head) } else { 0 };
        match s {
            Scroll::CursorCenter => view.scroll_line = layout.top_for(line, seg, h / 2),
            Scroll::CursorTop => view.scroll_line = layout.top_for(line, seg, so),
            Scroll::CursorBottom => view.scroll_line = layout.top_for(line, seg, h.saturating_sub(so + 1)),
            Scroll::LinesDown(n) => view.scroll_line = fm.advance(view.scroll_line, n, count),
            Scroll::LinesUp(n) => view.scroll_line = fm.retreat(view.scroll_line, n),
        }
        if matches!(s, Scroll::LinesDown(_) | Scroll::LinesUp(_)) {
            // Keep the cursor inside the viewport, like Vim's Ctrl-e/Ctrl-y.
            let top = layout.line_at_row(view.scroll_line, so);
            let mut bottom = layout.line_at_row(view.scroll_line, h.saturating_sub(so + 1)).max(top);
            // With wrap, the bottom line must fit entirely.
            if wrap.is_some()
                && bottom > top
                && layout.rows_between(view.scroll_line, bottom, layout.row_count(bottom), h) + so > h
            {
                bottom = fm.prev_visible(bottom).unwrap_or(top).max(top);
            }
            let target = line.clamp(top.min(last), bottom.min(last));
            if target != line {
                let p = text::first_non_blank(&rope, target);
                view.sel = Selection::point(p);
            }
        }
    }

    /// Scroll the focused view so the primary cursor is visible.
    pub fn ensure_visible(&mut self) {
        let Some(rect) = self.text_rect(self.editor.focused) else { return };
        let Some(doc) = self.editor.doc() else { return };
        let gutter = self.gutter_width(doc) as usize;
        let tw = self.config.editor.tab_width.max(1);
        let rope = doc.rope().clone();
        let h = (rect.height as usize).max(1);
        let sb = self.scrollbar_width(rect, doc) as usize;
        let w = (rect.width as usize).saturating_sub(gutter + sb).max(1);
        let so = self.config.editor.scrolloff.min(h.saturating_sub(1) / 2);
        let wrap = self.wrap_width(self.editor.focused, doc);
        let fm = self.fold_map();
        let layout = crate::wrap::Layout { rope: &rope, folds: &fm, tab_width: tw, wrap };
        let Some(view) = self.editor.view_mut() else { return };
        let head = view.sel.primary().head.min(rope.len_chars());
        let line = fm.display_line(rope.char_to_line(head));
        let seg = if line == rope.char_to_line(head) { layout.row_of(line, head) } else { 0 };
        view.scroll_line = fm.display_line(view.scroll_line.min(text::line_count(&rope).saturating_sub(1)));
        if line < view.scroll_line || layout.rows_between(view.scroll_line, line, seg, h) < so {
            view.scroll_line = layout.top_for(line, seg, so);
        } else if layout.rows_between(view.scroll_line, line, seg, h) + so >= h {
            view.scroll_line = layout.top_for(line, seg, h.saturating_sub(so + 1));
        }
        if wrap.is_some() {
            view.scroll_col = 0;
            return;
        }
        let col = text::visual_col(&rope, head, tw);
        if col < view.scroll_col {
            view.scroll_col = col;
        } else if col >= view.scroll_col + w {
            view.scroll_col = col + 1 - w;
        }
    }

    // ------------------------------------------------------------------
    // Overlays
    // ------------------------------------------------------------------

    fn overlay_key(&mut self, key: Key) {
        let overlay = std::mem::replace(&mut self.overlay, Overlay::None);
        match overlay {
            Overlay::None => {}
            Overlay::CommandLine(c) => self.cmdline_key(c, key),
            Overlay::Wizard(w) => self.wizard_key(w, key),
            Overlay::Picker(mut p) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    if let Some(item) = p.current().cloned() {
                        match item.action {
                            PickAction::BrowseDir(dir) => self.open_file_browser(&dir, ""),
                            other => self.pick(other, key.mods.ctrl),
                        }
                    }
                }
                KeyCode::Char('b') if key.mods.ctrl && p.finder.is_some() => {
                    if let Some(mode) = &p.finder {
                        self.toggle_finder_mode(mode);
                    }
                }
                KeyCode::Backspace
                    if p.input.is_empty()
                        && matches!(&p.finder, Some(FinderMode::Browse(d)) if d.parent().is_some()) =>
                {
                    if let Some(FinderMode::Browse(d)) = &p.finder
                        && let Some(parent) = d.parent()
                    {
                        self.open_file_browser(parent, "");
                    }
                }
                KeyCode::Down | KeyCode::Tab => {
                    p.move_sel(1);
                    self.overlay = Overlay::Picker(p);
                }
                KeyCode::Up | KeyCode::BackTab => {
                    p.move_sel(-1);
                    self.overlay = Overlay::Picker(p);
                }
                KeyCode::PageDown => {
                    p.move_sel(10);
                    self.overlay = Overlay::Picker(p);
                }
                KeyCode::PageUp => {
                    p.move_sel(-10);
                    self.overlay = Overlay::Picker(p);
                }
                KeyCode::Char('n') | KeyCode::Char('j') if key.mods.ctrl => {
                    p.move_sel(1);
                    self.overlay = Overlay::Picker(p);
                }
                KeyCode::Char('p') | KeyCode::Char('k') if key.mods.ctrl => {
                    p.move_sel(-1);
                    self.overlay = Overlay::Picker(p);
                }
                KeyCode::Char('v') if key.mods.ctrl => {
                    // Open in a vertical split.
                    if let Some(PickAction::OpenFile(path)) = p.current().map(|i| i.action.clone()) {
                        self.blur();
                        self.editor.split(Dir::Vertical);
                        self.open_path(&path);
                    }
                }
                _ => {
                    if p.input.handle(key) {
                        if matches!(p.finder, Some(FinderMode::Workspace))
                            && (p.input.text.starts_with('/')
                                || p.input.text.starts_with("~/")
                                || p.input.text.starts_with("./")
                                || p.input.text.starts_with("../"))
                        {
                            self.open_finder(&p.input.text);
                            return;
                        }
                        if let Some(FinderMode::Browse(dir)) = &p.finder
                            && let Some(sub) = p.input.text.strip_suffix('/')
                        {
                            let candidate = if p.input.text == "/" {
                                PathBuf::from("/")
                            } else if p.input.text == "~/" {
                                dirs::home_dir().unwrap_or_else(|| dir.clone())
                            } else {
                                ez_workspace::resolve(dir, sub)
                            };
                            if candidate.is_dir() {
                                self.open_file_browser(&candidate, "");
                                return;
                            }
                        }
                        p.refilter();
                    }
                    self.overlay = Overlay::Picker(p);
                }
            },
            Overlay::Prompt(mut p) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => self.submit_prompt(p),
                _ => {
                    p.input.handle(key);
                    self.overlay = Overlay::Prompt(p);
                }
            },
            Overlay::Confirm(mut c) => {
                let n = c.buttons.len();
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        let action = c.buttons[c.selected].1.clone();
                        self.confirm(action);
                    }
                    KeyCode::Left | KeyCode::BackTab | KeyCode::Char('h') => {
                        c.selected = (c.selected + n - 1) % n;
                        self.overlay = Overlay::Confirm(c);
                    }
                    KeyCode::Right | KeyCode::Tab | KeyCode::Char('l') => {
                        c.selected = (c.selected + 1) % n;
                        self.overlay = Overlay::Confirm(c);
                    }
                    KeyCode::Char(ch) => {
                        // First letter of a button activates it (y/n/s/d/c).
                        let pick =
                            c.buttons.iter().position(|(l, _)| l.to_lowercase().starts_with(ch.to_ascii_lowercase()));
                        match (pick, ch) {
                            (Some(i), _) => {
                                let action = c.buttons[i].1.clone();
                                self.confirm(action);
                            }
                            (None, 'y') => {
                                let action = c.buttons[0].1.clone();
                                self.confirm(action);
                            }
                            (None, 'n') => {}
                            _ => self.overlay = Overlay::Confirm(c),
                        }
                    }
                    _ => self.overlay = Overlay::Confirm(c),
                }
            }
            Overlay::Info(mut info) => {
                let page = 10;
                let max = info.lines.len().saturating_sub(1);
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {}
                    KeyCode::Char('j') | KeyCode::Down => {
                        info.scroll = (info.scroll + 1).min(max);
                        self.overlay = Overlay::Info(info);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        info.scroll = info.scroll.saturating_sub(1);
                        self.overlay = Overlay::Info(info);
                    }
                    KeyCode::PageDown | KeyCode::Char(' ') => {
                        info.scroll = (info.scroll + page).min(max);
                        self.overlay = Overlay::Info(info);
                    }
                    KeyCode::PageUp => {
                        info.scroll = info.scroll.saturating_sub(page);
                        self.overlay = Overlay::Info(info);
                    }
                    // Any other key closes the popup and does its normal job.
                    _ => self.handle_key(key),
                }
            }
            Overlay::Menu(mut m) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    m.selected = (m.selected + 1) % m.items.len();
                    self.overlay = Overlay::Menu(m);
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    m.selected = (m.selected + m.items.len() - 1) % m.items.len();
                    self.overlay = Overlay::Menu(m);
                }
                KeyCode::Enter => {
                    let a = m.items[m.selected].2.clone();
                    self.menu_action(a);
                }
                _ => self.overlay = Overlay::Menu(m),
            },
        }
    }

    fn cmdline_key(&mut self, mut c: CommandLine, key: Key) {
        let is_search = c.kind != ':';
        match key.code {
            KeyCode::Esc => {
                if let Some((sel, sl, sc)) = c.saved.take()
                    && let Some(v) = self.editor.view_mut()
                {
                    v.sel = sel;
                    v.scroll_line = sl;
                    v.scroll_col = sc;
                }
                return;
            }
            KeyCode::Backspace if c.input.is_empty() => {
                if let Some((sel, sl, sc)) = c.saved.take()
                    && let Some(v) = self.editor.view_mut()
                {
                    v.sel = sel;
                    v.scroll_line = sl;
                    v.scroll_col = sc;
                }
                return;
            }
            KeyCode::Enter => {
                let text = c.input.text.clone();
                if is_search {
                    self.finish_search(&text, c.kind == '/', c.saved.take());
                } else {
                    let line = match c.comp_sel {
                        Some(i) if !text.contains(' ') => c.completions.get(i).cloned().unwrap_or(text),
                        _ => text,
                    };
                    if !line.trim().is_empty() {
                        self.cmd_history.retain(|h| *h != line);
                        self.cmd_history.push(line.clone());
                        self.run_command(&line);
                    }
                }
                return;
            }
            KeyCode::Tab | KeyCode::BackTab if !is_search => {
                if !c.completions.is_empty() {
                    let n = c.completions.len();
                    let next = match c.comp_sel {
                        None => 0,
                        Some(i) if key.code == KeyCode::BackTab => (i + n - 1) % n,
                        Some(i) => (i + 1) % n,
                    };
                    c.comp_sel = Some(next);
                    if n == 1 {
                        c.input.set(&format!("{} ", c.completions[0]));
                        c.completions.clear();
                        c.comp_sel = None;
                    }
                }
            }
            KeyCode::Up | KeyCode::Down => {
                let hist = if is_search { &self.search_history } else { &self.cmd_history };
                if !hist.is_empty() {
                    let pos = match (c.history_pos, key.code) {
                        (None, KeyCode::Up) => Some(hist.len() - 1),
                        (Some(0), KeyCode::Up) => Some(0),
                        (Some(i), KeyCode::Up) => Some(i - 1),
                        (Some(i), KeyCode::Down) if i + 1 < hist.len() => Some(i + 1),
                        _ => None,
                    };
                    c.history_pos = pos;
                    let t = pos.map(|i| hist[i].clone()).unwrap_or_default();
                    c.input.set(&t);
                }
            }
            _ => {
                if c.input.handle(key) {
                    c.history_pos = None;
                    if !is_search {
                        c.completions = crate::commands::complete(&c.input.text);
                        c.comp_sel = None;
                    }
                }
            }
        }
        if is_search {
            self.incremental_search(&c);
        }
        self.overlay = Overlay::CommandLine(c);
    }

    fn incremental_search(&mut self, c: &CommandLine) {
        let Some((sel, sl, sc)) = c.saved.clone() else { return };
        let pattern = c.input.text.clone();
        if let Some(v) = self.editor.view_mut() {
            v.sel = sel.clone();
            v.scroll_line = sl;
            v.scroll_col = sc;
        }
        if pattern.is_empty() {
            self.search.highlight = false;
            return;
        }
        let forward = c.kind == '/';
        let prev = self.search.clone();
        self.search.set(&pattern, forward);
        let from = sel.primary().head;
        let found = self.with_engine(|_, ctx| ez_input::ops::search_jump(ctx, from, forward)).and_then(|r| r.ok());
        if let Some((s, e, _)) = found {
            let inclusive = self.mode != InteractionMode::Mouse;
            if let Some(v) = self.editor.view_mut() {
                v.sel = if inclusive { Selection::point(s) } else { Selection::single(Range::new(s, e)) };
            }
            self.ensure_visible();
        }
        let _ = prev;
        self.search.highlight = true;
    }

    fn finish_search(&mut self, pattern: &str, forward: bool, saved: Option<(Selection, usize, usize)>) {
        let pattern = if pattern.is_empty() {
            match &self.search.pattern {
                Some(p) => p.clone(),
                None => return,
            }
        } else {
            pattern.to_string()
        };
        self.search_history.retain(|h| *h != pattern);
        self.search_history.push(pattern.clone());
        self.search.set(&pattern, forward);
        let from =
            saved.as_ref().map(|s| s.0.primary().head).or_else(|| self.editor.view().map(|v| v.sel.primary().head));
        let Some(from) = from else { return };
        let res = self.with_engine(|_, ctx| ez_input::ops::search_jump(ctx, from, forward));
        match res {
            Some(Ok((s, e, wrapped))) => {
                let mouse = self.mode == InteractionMode::Mouse;
                if let Some(v) = self.editor.view_mut() {
                    v.sel = if mouse { Selection::single(Range::new(s, e)) } else { Selection::point(s) };
                }
                if wrapped {
                    self.msg("search wrapped around");
                }
                self.ensure_visible();
            }
            Some(Err(e)) => {
                if let Some((sel, sl, sc)) = saved
                    && let Some(v) = self.editor.view_mut()
                {
                    v.sel = sel;
                    v.scroll_line = sl;
                    v.scroll_col = sc;
                }
                self.err(e);
            }
            None => {}
        }
    }

    fn pick(&mut self, action: PickAction, alt: bool) {
        match action {
            PickAction::OpenFile(p) => {
                if alt {
                    self.blur();
                    self.editor.split(Dir::Vertical);
                }
                self.open_path(&p);
            }
            PickAction::BrowseDir(dir) => self.open_file_browser(&dir, ""),
            PickAction::RunCommand(c) => self.run_command(&c),
            PickAction::FillCommand(c) => self.open_cmdline(':', &c),
            PickAction::OpenWorkspace(p) => self.open_workspace(&p),
            PickAction::SwitchBuffer(id) => {
                self.blur();
                self.editor.show_doc(id);
                self.focus = Focus::Editor;
            }
            PickAction::Location(path, pos) => {
                if alt {
                    self.blur();
                    self.editor.split(Dir::Vertical);
                }
                self.goto_lsp_location(&path, pos);
            }
            PickAction::CodeAction(i) => self.run_code_action(i),
            PickAction::RunTask(name) => self.run_task(&name),
            PickAction::NewTerminal(shell) => {
                self.new_terminal(Some(shell), None, None);
                self.show_panel(PanelTab::Terminal, true);
            }
            PickAction::Git(g) => self.git_pick(g),
        }
    }

    /// Open `path` with the cursor at a 0-based line and char column.
    pub fn goto_line_col(&mut self, path: &Path, line: usize, col: usize) {
        self.push_jump_here();
        self.open_path(path);
        let Some(doc) = self.editor.doc() else { return };
        if doc.path() != Some(path) {
            return;
        }
        let rope = doc.rope();
        let line = line.min(text::line_count(rope).saturating_sub(1));
        let p = (rope.line_to_char(line) + col).min(text::line_end(rope, line));
        if let Some(v) = self.editor.view_mut() {
            v.sel = Selection::point(p);
        }
        self.reveal_cursor_centered();
    }

    fn submit_prompt(&mut self, p: Prompt) {
        let input = p.input.text.trim().to_string();
        match p.action {
            PromptAction::DebugCondition(path, line) => return self.debug_set_condition(path, line, &input),
            PromptAction::DebugEditWatch(i) => {
                if i < self.debug.watches.len() {
                    if input.is_empty() {
                        self.debug.watches.remove(i);
                    } else {
                        self.debug.watches[i] = input;
                        self.debug_add_watch("");
                    }
                }
                return;
            }
            _ => {}
        }
        if input.is_empty() {
            return;
        }
        match p.action {
            PromptAction::DbPassword(name) => self.db_password(name, p.input.text),
            PromptAction::DbExport => self.db_export(&input),
            PromptAction::DebugWatch => self.debug_add_watch(&input),
            PromptAction::DebugSetVariable(reference, name) => self.debug_set_variable(reference, &name, &input),
            PromptAction::DebugCondition(..) | PromptAction::DebugEditWatch(_) => {}
            PromptAction::NewFile(dir) => {
                let path = ez_workspace::resolve(&dir, &input);
                let res = if input.ends_with('/') {
                    ez_workspace::create_dir(&path)
                } else {
                    ez_workspace::create_file(&path)
                };
                match res {
                    Ok(()) => {
                        self.invalidate_files();
                        if path.is_file() {
                            self.open_path(&path);
                        } else if let Some(i) = self.tree.reveal(&path) {
                            self.explorer.selected = i;
                        }
                    }
                    Err(e) => self.err(e.to_string()),
                }
            }
            PromptAction::NewDir(dir) => {
                let path = ez_workspace::resolve(&dir, &input);
                match ez_workspace::create_dir(&path) {
                    Ok(()) => {
                        self.invalidate_files();
                        if let Some(i) = self.tree.reveal(&path) {
                            self.explorer.selected = i;
                        }
                    }
                    Err(e) => self.err(e.to_string()),
                }
            }
            PromptAction::Rename(from) => {
                let base = from.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
                let to = ez_workspace::resolve(&base, &input);
                match ez_workspace::rename(&from, &to) {
                    Ok(()) => {
                        // Re-point open documents at the new path.
                        for d in self.editor.docs.values_mut() {
                            if let Some(p) = d.path().map(Path::to_path_buf)
                                && let Ok(rest) = p.strip_prefix(&from)
                            {
                                let np = if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) };
                                d.set_path(np);
                            }
                        }
                        self.invalidate_files();
                        if let Some(i) = self.tree.reveal(&to) {
                            self.explorer.selected = i;
                        }
                        self.msg(format!("Renamed to {}", ez_workspace::display_path(&to, &self.root)));
                    }
                    Err(e) => self.err(e.to_string()),
                }
            }
            PromptAction::SaveAs => {
                self.save_current(Some(PathBuf::from(input)));
            }
            PromptAction::OpenWorkspace => {
                let p = ez_workspace::resolve(&self.root, &input);
                if p.is_dir() {
                    self.open_workspace(&p);
                } else {
                    self.err(format!("Not a directory: {}", p.display()));
                }
            }
            PromptAction::TermFind => self.term_find(&input),
            PromptAction::LspRename => self.lsp_rename(&input),
            PromptAction::Git(g) => self.git_prompt_submit(g, p.input.text.clone()),
        }
    }

    fn confirm(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::Cancel => {}
            ConfirmAction::QuitDiscard => self.should_quit = true,
            ConfirmAction::SaveAllQuit => {
                self.save_all();
                if self.editor.modified_docs().is_empty() {
                    self.should_quit = true;
                }
            }
            ConfirmAction::Delete(path) => {
                // Close tabs of deleted files.
                let doomed: Vec<DocId> = self
                    .editor
                    .docs
                    .values()
                    .filter(|d| d.path().is_some_and(|p| p.starts_with(&path)))
                    .map(|d| d.id)
                    .collect();
                match ez_workspace::delete(&path) {
                    Ok(trashed) => {
                        for id in doomed {
                            for pid in self.editor.pane_ids() {
                                while let Some(i) =
                                    self.editor.panes.get(&pid).and_then(|p| p.tabs.iter().position(|v| v.doc == id))
                                {
                                    self.editor.close_tab(pid, i);
                                }
                            }
                        }
                        self.invalidate_files();
                        self.explorer.selected = self.explorer.selected.min(self.tree.rows().len().saturating_sub(1));
                        let name = ez_workspace::display_path(&path, &self.root);
                        self.msg(if trashed { format!("Moved {name} to trash") } else { format!("Deleted {name}") });
                    }
                    Err(e) => self.err(e.to_string()),
                }
            }
            ConfirmAction::CloseTabSave { pane, idx } => {
                let prev = self.editor.focused;
                self.editor.focused = pane;
                let active = self.editor.pane().active;
                self.editor.pane_mut().active = idx;
                let ok = self.save_current(None);
                self.editor.pane_mut().active = active.min(self.editor.pane().tabs.len().saturating_sub(1));
                if ok {
                    self.request_close_tab(pane, idx, true);
                }
                if self.editor.panes.contains_key(&prev) {
                    self.editor.focused = prev;
                }
            }
            ConfirmAction::CloseTabDiscard { pane, idx } => self.request_close_tab(pane, idx, true),
            ConfirmAction::ReplaceAll => self.replace_all_results(),
            ConfirmAction::Git(g) => self.git_confirm(g),
            ConfirmAction::Docker(d) => self.docker_confirm(d),
            ConfirmAction::Template(c) => self.template_confirm(c),
            ConfirmAction::Db(c) => self.db_confirm(c),
        }
    }

    pub fn reload_current(&mut self) {
        let Some(path) = self.editor.doc().and_then(|d| d.path().map(Path::to_path_buf)) else { return };
        match std::fs::read_to_string(&path) {
            Ok(s) => {
                let s = s.replace("\r\n", "\n");
                let ed = &mut self.editor;
                let pane = ed.panes.get_mut(&ed.focused).unwrap();
                let view = pane.tabs.get_mut(pane.active).unwrap();
                let doc = ed.docs.get_mut(&view.doc).unwrap();
                let sel = doc.replace_all(&s, &view.sel);
                view.sel = sel;
                let _ = doc.save_to(&path);
                self.msg(format!("Reloaded {}", path.display()));
            }
            Err(e) => self.err(e.to_string()),
        }
    }

    fn menu_action(&mut self, a: MenuAction) {
        let key = |k: Key, app: &mut App| {
            // Run a key through the standard engine regardless of mode.
            let settings = app.edit_settings();
            let view_info = app.view_info();
            let ed = &mut app.editor;
            let Some(pane) = ed.panes.get_mut(&ed.focused) else { return };
            let Some(view) = pane.tabs.get_mut(pane.active) else { return };
            let Some(doc) = ed.docs.get_mut(&view.doc) else { return };
            let mut ctx = EditCtx {
                doc,
                sel: &mut view.sel,
                registers: &mut app.registers,
                search: &mut app.search,
                sticky_col: &mut view.sticky_col,
                view: view_info,
                settings,
            };
            let mut std_engine = StandardEngine::new();
            std_engine.handle_key(k, &mut ctx);
        };
        match a {
            MenuAction::Copy | MenuAction::Cut => {
                // Vim visual selections are inclusive; widen by one for copying.
                if self.mode != InteractionMode::Mouse
                    && matches!(self.vim.mode(), ez_input::vim::Mode::Visual)
                    && let Some(v) = self.editor.view_mut()
                {
                    v.sel.transform(|r| Range::new(r.from(), r.to() + 1));
                }
                let k = if matches!(a, MenuAction::Copy) { Key::ctrl('c') } else { Key::ctrl('x') };
                key(k, self);
                self.blur();
            }
            MenuAction::Paste => key(Key::ctrl('v'), self),
            MenuAction::SelectAll => {
                key(Key::ctrl('a'), self);
                if self.mode == InteractionMode::Hybrid {
                    if let Some(v) = self.editor.view_mut() {
                        v.sel.transform(|r| Range::new(r.anchor, r.head.saturating_sub(1)));
                    }
                    self.with_engine(|e, c| e.on_mouse_selection(true, c));
                }
            }
            MenuAction::Undo => key(Key::ctrl('z'), self),
            MenuAction::Redo => key(Key::ctrl('y'), self),
            MenuAction::Lsp(r) => self.process_effects(vec![Effect::Lsp(r)]),
            MenuAction::Ex(c) => self.run_command(&c),
            MenuAction::NewFile(dir) => self.prompt_new(dir, false),
            MenuAction::NewDir(dir) => self.prompt_new(dir, true),
            MenuAction::Rename(p) => self.prompt_rename(p),
            MenuAction::Delete(p) => self.confirm_delete(p),
            MenuAction::CopyPath(p) => {
                let s = p.to_string_lossy().into_owned();
                self.registers.yank(Some('+'), ez_core::register::RegisterValue::new(s.clone(), false));
                self.msg(format!("Copied {s}"));
            }
            MenuAction::Git(g) => self.git_menu_action(g),
        }
        self.ensure_visible();
    }

    pub fn prompt_new(&mut self, dir: PathBuf, folder: bool) {
        let rel = ez_workspace::display_path(&dir, &self.root);
        let title = if folder {
            format!("New folder in {}/", if rel.is_empty() { "." } else { &rel })
        } else {
            format!("New file in {}/  (end with / for a folder)", if rel.is_empty() { "." } else { &rel })
        };
        self.overlay = Overlay::Prompt(Prompt {
            title,
            input: LineInput::default(),
            action: if folder { PromptAction::NewDir(dir) } else { PromptAction::NewFile(dir) },
        });
    }

    pub fn prompt_rename(&mut self, path: PathBuf) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.overlay = Overlay::Prompt(Prompt {
            title: format!("Rename {}", ez_workspace::display_path(&path, &self.root)),
            input: LineInput::with(&name),
            action: PromptAction::Rename(path),
        });
    }

    pub fn confirm_delete(&mut self, path: PathBuf) {
        let kind = if path.is_dir() { "folder and all its contents" } else { "file" };
        self.overlay = Overlay::Confirm(Confirm {
            title: "Delete".into(),
            message: format!("Delete {kind} {}?", ez_workspace::display_path(&path, &self.root)),
            buttons: vec![("Yes, delete".into(), ConfirmAction::Delete(path)), ("No".into(), ConfirmAction::Cancel)],
            selected: 1,
        });
    }

    // ------------------------------------------------------------------
    // Explorer
    // ------------------------------------------------------------------

    fn explorer_key(&mut self, key: Key) {
        let n = self.tree.rows().len();
        let sel = self.explorer.selected.min(n.saturating_sub(1));
        let current = self.tree.rows().get(sel).cloned();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.explorer.selected = (sel + 1).min(n.saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => self.explorer.selected = sel.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => self.explorer.selected = 0,
            KeyCode::Char('G') | KeyCode::End => self.explorer.selected = n.saturating_sub(1),
            KeyCode::PageDown => self.explorer.selected = (sel + self.explorer.height).min(n.saturating_sub(1)),
            KeyCode::PageUp => self.explorer.selected = sel.saturating_sub(self.explorer.height),
            KeyCode::Char('d') if key.mods.ctrl => {
                self.explorer.selected = (sel + self.explorer.height / 2).min(n.saturating_sub(1))
            }
            KeyCode::Char('u') if key.mods.ctrl => {
                self.explorer.selected = sel.saturating_sub(self.explorer.height / 2)
            }
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Char('o') | KeyCode::Right => {
                if let Some(node) = current {
                    if node.is_dir {
                        if key.code == KeyCode::Enter || !node.expanded {
                            self.tree.toggle(sel);
                        } else {
                            self.explorer.selected = (sel + 1).min(n.saturating_sub(1));
                        }
                    } else {
                        self.open_path(&node.path);
                    }
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if let Some(node) = current {
                    if node.is_dir && node.expanded {
                        self.tree.toggle(sel);
                    } else if let Some(p) = self.tree.parent_of(sel) {
                        self.explorer.selected = p;
                    }
                }
            }
            KeyCode::Char('w') if key.mods.ctrl => self.focus = Focus::Editor,
            KeyCode::Char('a') => {
                let dir = self.tree.target_dir(current.as_ref().map(|_| sel));
                self.prompt_new(dir, false);
            }
            KeyCode::Char('A') => {
                let dir = self.tree.target_dir(current.as_ref().map(|_| sel));
                self.prompt_new(dir, true);
            }
            KeyCode::Char('r') | KeyCode::F(2) => {
                if let Some(node) = current {
                    self.prompt_rename(node.path);
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(node) = current {
                    self.confirm_delete(node.path);
                }
            }
            KeyCode::Char('y') => {
                if let Some(node) = current {
                    self.menu_action(MenuAction::CopyPath(node.path));
                }
            }
            KeyCode::Char('R') => {
                self.invalidate_files();
                self.msg("Explorer refreshed");
            }
            KeyCode::Char(':') => self.open_cmdline(':', ""),
            KeyCode::Char('/') => self.open_finder(""),
            KeyCode::Esc | KeyCode::Tab => self.focus = Focus::Editor,
            KeyCode::Char('q') => {
                self.explorer.visible = false;
                self.focus = Focus::Editor;
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------------

    fn pos_at(&self, pane: PaneId, rect: Rect, x: u16, y: u16) -> Option<usize> {
        let p = self.editor.panes.get(&pane)?;
        let v = p.view()?;
        let doc = self.editor.docs.get(&v.doc)?;
        let rope = doc.rope();
        let gutter = self.gutter_width(doc);
        let rw = self.row_at(pane, rect, y)?;
        let tx = rect.x + gutter;
        let tw = self.config.editor.tab_width.max(1);
        if self.config.editor.wrap {
            let pos = text::pos_at_visual_col(rope, rw.line, rw.col + x.saturating_sub(tx) as usize, tw);
            // Past the end of a wrapped row: its last char, not the next row.
            return Some(if rw.last {
                pos.clamp(rw.start, rw.end)
            } else {
                pos.clamp(rw.start, rw.end.saturating_sub(1))
            });
        }
        let col = v.scroll_col + x.saturating_sub(tx) as usize;
        Some(text::pos_at_visual_col(rope, rw.line, col, tw))
    }

    fn handle_mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        let hit = self.hits.at(x, y);
        let ctrl = m.modifiers.contains(KeyModifiers::CONTROL) || m.modifiers.contains(KeyModifiers::ALT);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => self.mouse_down(hit, x, y, ctrl),
            MouseEventKind::Down(MouseButton::Middle) => {
                if let Some(Hit::Tab { pane, idx }) = hit {
                    self.request_close_tab(pane, idx, false);
                }
            }
            MouseEventKind::Down(MouseButton::Right) => self.context_menu(hit, x, y),
            MouseEventKind::Drag(MouseButton::Left) => self.mouse_drag(x, y),
            MouseEventKind::Up(_) => self.drag = None,
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = m.kind == MouseEventKind::ScrollDown;
                self.mouse_scroll(hit, down);
            }
            _ => {}
        }
    }

    fn click_count(&mut self, x: u16, y: u16) -> u8 {
        let now = Instant::now();
        let count = match self.last_click {
            Some((t, lx, ly, c)) if now.duration_since(t) < Duration::from_millis(450) && lx == x && ly == y => {
                (c % 3) + 1
            }
            _ => 1,
        };
        self.last_click = Some((now, x, y, count));
        count
    }

    fn mouse_down(&mut self, hit: Option<Hit>, x: u16, y: u16, ctrl: bool) {
        // Overlays first.
        if !self.overlay.is_none() {
            match hit {
                Some(Hit::PickerItem(i)) => {
                    if let Overlay::Picker(p) = &mut self.overlay {
                        if p.selected == i {
                            let action = p.current().map(|it| it.action.clone());
                            match action {
                                Some(PickAction::BrowseDir(dir)) => self.open_file_browser(&dir, ""),
                                Some(a) => {
                                    self.overlay = Overlay::None;
                                    self.pick(a, false);
                                }
                                None => self.overlay = Overlay::None,
                            }
                        } else {
                            p.selected = i;
                        }
                    }
                }
                Some(Hit::PickerToggleMode) => {
                    if let Overlay::Picker(p) = &self.overlay
                        && let Some(mode) = p.finder.clone()
                    {
                        self.toggle_finder_mode(&mode);
                    }
                }
                Some(Hit::MenuItem(i)) => {
                    if let Overlay::Menu(m) = std::mem::replace(&mut self.overlay, Overlay::None) {
                        let a = m.items[i].2.clone();
                        self.menu_action(a);
                    }
                }
                Some(Hit::ConfirmButton(i)) => {
                    if let Overlay::Confirm(c) = std::mem::replace(&mut self.overlay, Overlay::None) {
                        let a = c.buttons[i].1.clone();
                        self.confirm(a);
                    }
                }
                Some(Hit::PickerScrollbar { rect }) => {
                    if let Overlay::Picker(p) = &mut self.overlay
                        && !p.filtered.is_empty()
                    {
                        let list_h = rect.height as usize;
                        let max_off = p.filtered.len().saturating_sub(list_h);
                        let off = scroll_offset_from_y(rect, y, max_off);
                        p.scroll = off;
                        p.selected = p.selected.clamp(off, (off + list_h.saturating_sub(1)).min(p.filtered.len() - 1));
                    }
                }
                Some(Hit::Overlay) => {}
                _ => {
                    if !matches!(self.overlay, Overlay::Confirm(_)) {
                        self.overlay = Overlay::None;
                    }
                }
            }
            return;
        }
        let Some(hit) = hit else { return };
        match hit {
            Hit::CompletionItem(i) => {
                if let Some(c) = &mut self.completion {
                    c.selected = i;
                }
                self.accept_completion();
            }
            Hit::Tab { pane, idx } => {
                self.focus_pane(pane);
                self.set_active_tab(idx);
            }
            Hit::TabClose { pane, idx } => self.request_close_tab(pane, idx, false),
            Hit::TabFind => {
                self.blur();
                self.open_finder("");
            }
            Hit::Text { pane, rect } => {
                self.focus_pane(pane);
                let Some(pos) = self.pos_at(pane, rect, x, y) else { return };
                let count = self.click_count(x, y);
                let hybrid = self.mode == InteractionMode::Hybrid;
                let rope = match self.editor.doc() {
                    Some(d) => d.rope().clone(),
                    None => return,
                };
                let mut selecting = false;
                if let Some(v) = self.editor.view_mut() {
                    v.sticky_col = None;
                    match count {
                        2 => {
                            if let Some((s, e)) = mv::word_at(&rope, pos) {
                                v.sel = Selection::single(if hybrid { Range::new(s, e - 1) } else { Range::new(s, e) });
                                selecting = true;
                            }
                        }
                        3 => {
                            let l = rope.char_to_line(pos.min(rope.len_chars()));
                            let s = text::line_start(&rope, l);
                            let e = text::line_end_incl(&rope, l);
                            v.sel = Selection::single(if hybrid {
                                Range::new(s, e.saturating_sub(1).max(s))
                            } else {
                                Range::new(s, e)
                            });
                            selecting = true;
                        }
                        _ => {
                            if ctrl {
                                if !v.sel.remove_at(pos) {
                                    v.sel.push(Range::point(pos));
                                }
                            } else {
                                v.sel = Selection::point(pos);
                            }
                        }
                    }
                }
                self.completion = None;
                self.with_engine(|e, c| e.on_mouse_selection(selecting, c));
                if count == 1 && !ctrl {
                    self.drag = Some(Drag::Text { pane, anchor: pos });
                }
            }
            Hit::ExplorerRow(i) => {
                self.blur();
                self.focus = Focus::Explorer;
                self.explorer.selected = i;
                if let Some(node) = self.tree.rows().get(i).cloned() {
                    if node.is_dir {
                        self.tree.toggle(i);
                    } else {
                        self.open_path(&node.path);
                    }
                }
            }
            Hit::ExplorerArea => {
                self.blur();
                self.focus = Focus::Explorer;
            }
            Hit::SidebarBorder => self.drag = Some(Drag::Sidebar),
            Hit::Split { id, dir, area } => self.drag = Some(Drag::Split { id, dir, area }),
            Hit::StatusMode => {
                let next = self.mode.next();
                self.set_mode(next);
            }
            Hit::Welcome(a) => match a {
                WelcomeAction::Recent(i) => {
                    if let Some(p) = self.recent.get(i).cloned() {
                        self.open_workspace(&p);
                    }
                }
                WelcomeAction::Finder => self.open_finder(""),
                WelcomeAction::Palette => self.open_palette(),
                WelcomeAction::NewFile => self.run_command("enew"),
                WelcomeAction::OpenFolder => {
                    self.overlay = Overlay::Prompt(Prompt {
                        title: "Open folder".into(),
                        input: LineInput::with(&format!("{}/", self.root.display())),
                        action: PromptAction::OpenWorkspace,
                    })
                }
                WelcomeAction::NewProject => self.new_project(""),
                WelcomeAction::Help => self.run_command("help"),
            },
            Hit::Scrollbar { pane, rect } => {
                self.focus_pane(pane);
                self.scroll_pane_to_y(pane, rect, y);
                self.drag = Some(Drag::Scrollbar { pane, rect });
            }
            Hit::ExplorerScrollbar { rect } => {
                self.blur();
                self.focus = Focus::Explorer;
                self.scroll_explorer_to_y(rect, y);
                self.drag = Some(Drag::ExplorerScrollbar { rect });
            }
            Hit::PickerScrollbar { .. } => {}
            Hit::Gutter { pane, rect } => {
                let line = self.row_at(pane, rect, y).filter(|rw| rw.first).map(|rw| rw.line);
                self.focus_pane(pane);
                // The leftmost column (the sign column) toggles a breakpoint.
                if x == rect.x
                    && let Some(l) = line
                    && let Some(path) =
                        self.editor.doc().and_then(|d| d.path()).filter(|p| p.is_absolute()).map(Path::to_path_buf)
                {
                    self.debug_toggle_at(&path, l, None, None);
                    return;
                }
                if line.is_some_and(|l| self.toggle_fold_at(pane, l)) {
                    self.ensure_visible();
                } else {
                    self.mouse_down(Some(Hit::Text { pane, rect }), x, y, ctrl);
                }
            }
            Hit::SidebarTab(v) => match v {
                SidebarView::Explorer => {
                    self.sidebar = SidebarView::Explorer;
                    self.blur();
                    self.focus = Focus::Explorer;
                }
                SidebarView::Search => self.open_search(None),
                SidebarView::Database => self.open_db(""),
            },
            Hit::SearchField(i) => {
                self.blur();
                self.focus = Focus::Search;
                self.search_view.field = i;
            }
            Hit::SearchToggle(i) => self.search_toggle(i),
            Hit::SearchReplaceAll => self.confirm_replace_all(),
            Hit::SearchRow(i) => {
                self.blur();
                self.focus = Focus::Search;
                self.search_view.field = crate::search_ui::RESULTS;
                self.activate_search_row(i, true);
            }
            Hit::PanelBorder => self.drag = Some(Drag::Panel),
            Hit::PanelTab(t) => self.show_panel(t, true),
            Hit::PanelClose => self.hide_panel(),
            Hit::PanelRow(i) => {
                self.blur();
                self.focus = Focus::Panel;
                if self.panel.tab == PanelTab::Problems {
                    if self.panel.problems_sel == i || self.click_count(x, y) > 1 {
                        self.open_problem(i);
                    } else {
                        self.panel.problems_sel = i;
                    }
                }
            }
            Hit::PanelArea => {
                self.blur();
                self.focus = Focus::Panel;
            }
            Hit::TermTab(i) | Hit::TermArea(i) => self.focus_terminal(i),
            Hit::TermClose(i) => self.close_terminal(i),
            Hit::TermNew => {
                self.new_terminal(None, None, None);
                self.show_panel(PanelTab::Terminal, true);
            }
            Hit::TermSplit => self.split_terminal(),
            Hit::StatusDiagnostics => self.show_panel(PanelTab::Problems, true),
            Hit::StatusBranch => self.git_branch_picker(),
            Hit::Git(g) => self.git_click(g, x, y),
            Hit::Docker(d) => self.docker_click(d, false),
            Hit::Wizard(w) => self.wizard_click(w),
            Hit::Db(d) => {
                let double = self.click_count(x, y) >= 2;
                self.db_click(d, double)
            }
            Hit::Debug(d) => {
                let double = self.click_count(x, y) >= 2;
                self.debug_click(d, double)
            }
            Hit::DbArea => {
                self.blur();
                self.focus = Focus::Database;
            }
            Hit::PickerItem(_) | Hit::PickerToggleMode | Hit::MenuItem(_) | Hit::ConfirmButton(_) | Hit::Overlay => {}
        }
    }

    fn mouse_drag(&mut self, x: u16, y: u16) {
        match self.drag {
            Some(Drag::Text { pane, anchor }) => {
                let Some(rect) = self.text_rect(pane) else { return };
                // Auto-scroll when dragging past the edges.
                if y < rect.y {
                    if let Some(v) = self.editor.view_mut() {
                        v.scroll_line = v.scroll_line.saturating_sub(1);
                    }
                } else if y >= rect.y + rect.height {
                    let last = self.editor.doc().map(|d| text::line_count(d.rope())).unwrap_or(1);
                    if let Some(v) = self.editor.view_mut() {
                        v.scroll_line = (v.scroll_line + 1).min(last.saturating_sub(1));
                    }
                }
                let cy = y.clamp(rect.y, rect.y + rect.height.saturating_sub(1));
                let Some(pos) = self.pos_at(pane, rect, x, cy) else { return };
                let hybrid = self.mode == InteractionMode::Hybrid;
                if let Some(v) = self.editor.view_mut() {
                    v.sel = Selection::single(Range::new(anchor, pos));
                }
                let selecting = pos != anchor || !hybrid;
                if hybrid {
                    self.with_engine(|e, c| e.on_mouse_selection(selecting, c));
                }
                if !hybrid {
                    self.ensure_visible();
                }
            }
            Some(Drag::Scrollbar { pane, rect }) => self.scroll_pane_to_y(pane, rect, y),
            Some(Drag::ExplorerScrollbar { rect }) => self.scroll_explorer_to_y(rect, y),
            Some(Drag::Sidebar) => {
                self.explorer.width = x.clamp(12, 80);
            }
            Some(Drag::Panel) => {
                // The panel's top edge follows the mouse.
                let bottom = self.screen_height.saturating_sub(2);
                self.panel.height = bottom.saturating_sub(y).clamp(4, bottom.saturating_sub(6).max(4));
            }
            Some(Drag::Split { id, dir, area }) => {
                let r = match dir {
                    Dir::Vertical => (x.saturating_sub(area.x)) as f32 / area.width.max(1) as f32,
                    Dir::Horizontal => (y.saturating_sub(area.y)) as f32 / area.height.max(1) as f32,
                };
                self.editor.layout.set_ratio(id, r);
            }
            None => {}
        }
    }

    fn scroll_pane_to_y(&mut self, pane: PaneId, rect: Rect, y: u16) {
        let Some(p) = self.editor.panes.get_mut(&pane) else { return };
        let Some(v) = p.view_mut() else { return };
        let Some(doc) = self.editor.docs.get(&v.doc) else { return };
        let rope = doc.rope();
        let count = text::line_count(rope);
        v.folds.sync(doc);
        let fm = v.folds.map(rope);
        let total_vis = fm.rows_between(0, count);
        let max_off = total_vis.saturating_sub(rect.height as usize);
        let target_vis = scroll_offset_from_y(rect, y, max_off);
        v.scroll_line = fm.advance(0, target_vis, count);
    }

    fn scroll_explorer_to_y(&mut self, rect: Rect, y: u16) {
        let n = self.tree.rows().len();
        let max_off = n.saturating_sub(self.explorer.height);
        self.explorer.scroll = scroll_offset_from_y(rect, y, max_off);
    }

    fn mouse_scroll(&mut self, hit: Option<Hit>, down: bool) {
        let n = self.config.editor.mouse_scroll_lines.max(1);
        match (&mut self.overlay, hit) {
            (Overlay::Picker(p), _) => {
                p.move_sel(if down { 1 } else { -1 });
                return;
            }
            (Overlay::None, _) => {}
            _ => return,
        }
        match hit {
            Some(Hit::Text { pane, .. }) | Some(Hit::Tab { pane, .. }) | Some(Hit::Scrollbar { pane, .. }) => {
                let last = self
                    .editor
                    .panes
                    .get(&pane)
                    .and_then(|p| p.view())
                    .and_then(|v| self.editor.docs.get(&v.doc))
                    .map(|d| text::line_count(d.rope()))
                    .unwrap_or(1);
                let ed = &mut self.editor;
                if let Some(v) = ed.panes.get_mut(&pane).and_then(|p| p.view_mut())
                    && let Some(doc) = ed.docs.get(&v.doc)
                {
                    v.folds.sync(doc);
                    let fm = v.folds.map(doc.rope());
                    v.scroll_line =
                        if down { fm.advance(v.scroll_line, n, last) } else { fm.retreat(v.scroll_line, n) };
                }
            }
            Some(Hit::SearchRow(_)) => {
                let max = self.search_view.rows().len().saturating_sub(self.search_view.height);
                let sv = &mut self.search_view;
                sv.scroll = if down { (sv.scroll + n).min(max) } else { sv.scroll.saturating_sub(n) };
                // Keep the selection inside the view so rendering does not scroll back.
                sv.sel = sv.sel.clamp(sv.scroll, sv.scroll + sv.height.saturating_sub(1));
            }
            Some(Hit::Git(g)) => self.git_scroll(g, down),
            Some(Hit::Docker(_)) => self.docker_scroll(down),
            Some(Hit::Db(crate::db_ui::DbHit::Row(_))) | Some(Hit::DbArea) => self.db_scroll(down, true),
            Some(Hit::Db(_)) => self.db_scroll(down, false),
            Some(Hit::Debug(_)) => self.debug_scroll(down),
            Some(Hit::PanelRow(_)) | Some(Hit::PanelArea) | Some(Hit::TermArea(_)) => {
                if let Some(Hit::TermArea(i)) = hit {
                    self.terms.active = i;
                }
                self.panel_scroll(down);
            }
            Some(Hit::ExplorerRow(_)) | Some(Hit::ExplorerArea) | Some(Hit::ExplorerScrollbar { .. }) => {
                let max = self.tree.rows().len().saturating_sub(self.explorer.height);
                self.explorer.scroll =
                    if down { (self.explorer.scroll + n).min(max) } else { self.explorer.scroll.saturating_sub(n) };
            }
            _ => {}
        }
    }

    fn context_menu(&mut self, hit: Option<Hit>, x: u16, y: u16) {
        let items: Vec<(String, String, MenuAction)> = match hit {
            Some(Hit::Text { pane, rect }) => {
                self.focus_pane(pane);
                // Move the cursor unless right-clicking inside the selection.
                if let Some(pos) = self.pos_at(pane, rect, x, y) {
                    let inside = self.editor.view().is_some_and(|v| {
                        v.sel.ranges().iter().any(|r| !r.is_empty() && r.from() <= pos && pos <= r.to())
                    });
                    if !inside {
                        if let Some(v) = self.editor.view_mut() {
                            v.sel = Selection::point(pos);
                        }
                        self.with_engine(|e, c| e.on_mouse_selection(false, c));
                    }
                }
                vec![
                    ("Cut".into(), "Ctrl-X".into(), MenuAction::Cut),
                    ("Copy".into(), "Ctrl-C".into(), MenuAction::Copy),
                    ("Paste".into(), "Ctrl-V".into(), MenuAction::Paste),
                    ("Select all".into(), "Ctrl-A".into(), MenuAction::SelectAll),
                    ("Undo".into(), "Ctrl-Z / u".into(), MenuAction::Undo),
                    ("Redo".into(), "Ctrl-Y / C-r".into(), MenuAction::Redo),
                    ("Go to definition".into(), "gd".into(), MenuAction::Lsp(ez_input::LspRequest::Definition)),
                    ("Find references".into(), "gr".into(), MenuAction::Lsp(ez_input::LspRequest::References)),
                    ("Show hover".into(), "K".into(), MenuAction::Lsp(ez_input::LspRequest::Hover)),
                    ("Rename symbol".into(), "gR".into(), MenuAction::Lsp(ez_input::LspRequest::Rename)),
                    ("Code actions".into(), "ga".into(), MenuAction::Lsp(ez_input::LspRequest::CodeAction)),
                    ("Format document".into(), ":format".into(), MenuAction::Lsp(ez_input::LspRequest::Format)),
                    ("Toggle fold".into(), "za".into(), MenuAction::Ex("fold".into())),
                    ("Split right".into(), "C-w v".into(), MenuAction::Ex("vsplit".into())),
                    ("Split down".into(), "C-w s".into(), MenuAction::Ex("split".into())),
                    ("File finder...".into(), "Ctrl-P".into(), MenuAction::Ex("open".into())),
                    ("Save".into(), "Ctrl-S / :w".into(), MenuAction::Ex("w".into())),
                ]
            }
            Some(Hit::ExplorerRow(i)) => {
                self.explorer.selected = i;
                self.focus = Focus::Explorer;
                let Some(node) = self.tree.rows().get(i).cloned() else { return };
                let dir = self.tree.target_dir(Some(i));
                vec![
                    ("New file".into(), "a".into(), MenuAction::NewFile(dir.clone())),
                    ("New folder".into(), "A".into(), MenuAction::NewDir(dir)),
                    ("Rename".into(), "r".into(), MenuAction::Rename(node.path.clone())),
                    ("Delete".into(), "d".into(), MenuAction::Delete(node.path.clone())),
                    ("Copy path".into(), "y".into(), MenuAction::CopyPath(node.path)),
                    ("File finder...".into(), "Ctrl-P".into(), MenuAction::Ex("open".into())),
                    ("Refresh".into(), "R".into(), MenuAction::Ex("refresh".into())),
                ]
            }
            Some(Hit::ExplorerArea) => {
                let root = self.root.clone();
                vec![
                    ("New file".into(), "a".into(), MenuAction::NewFile(root.clone())),
                    ("New folder".into(), "A".into(), MenuAction::NewDir(root)),
                    ("File finder...".into(), "Ctrl-P".into(), MenuAction::Ex("open".into())),
                    ("Refresh".into(), "R".into(), MenuAction::Ex("refresh".into())),
                ]
            }
            Some(Hit::Tab { pane, idx }) => {
                self.focus_pane(pane);
                self.set_active_tab(idx);
                vec![
                    ("Close".into(), "Alt-W".into(), MenuAction::Ex("close".into())),
                    ("Split right".into(), "C-w v".into(), MenuAction::Ex("vsplit".into())),
                    ("Split down".into(), "C-w s".into(), MenuAction::Ex("split".into())),
                    ("Reveal in explorer".into(), "".into(), MenuAction::Ex("reveal".into())),
                ]
            }
            Some(Hit::Git(g)) => {
                let items = self.git_context_menu_items(g);
                if items.is_empty() {
                    return;
                }
                items
            }
            _ => return,
        };
        self.overlay = Overlay::Menu(ContextMenu { x, y, items, selected: 0 });
    }
}

/// Whether the chars of `needle` appear in order in `hay`.
fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

/// Map a vertical coordinate within `rect` to an offset in `0..=max_off`.
fn scroll_offset_from_y(rect: Rect, y: u16, max_off: usize) -> usize {
    if rect.height <= 1 || max_off == 0 {
        return 0;
    }
    let row = y.saturating_sub(rect.y).min(rect.height - 1) as usize;
    let span = (rect.height - 1) as usize;
    (row * max_off + span / 2) / span
}

fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
