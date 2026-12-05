//! Application state and event handling.

use std::collections::{HashMap, HashSet};
use std::io::stdout;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ez_config::{Config, InteractionMode};
use ez_core::{DocId, Document, Key, KeyCode, Range, Registers, Selection, movement as mv, text};
use ez_input::{
    EditCtx, EditSettings, Effect, InputEngine, Scroll, SearchState, StandardEngine, ViewInfo, VimEngine, WindowCmd,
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
use crate::input::{convert_key, is_mode_switch};
use crate::theme::Theme;
use crate::ui::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Editor,
    Explorer,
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
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Tab { pane: PaneId, idx: usize },
    TabClose { pane: PaneId, idx: usize },
    Text { pane: PaneId, rect: Rect },
    ExplorerRow(usize),
    ExplorerArea,
    SidebarBorder,
    Split { id: u64, dir: Dir, area: Rect },
    StatusMode,
    PickerItem(usize),
    MenuItem(usize),
    ConfirmButton(usize),
    CompletionItem(usize),
    Welcome(WelcomeAction),
    Overlay,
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
    Sidebar,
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
}

impl App {
    pub fn new(root: PathBuf, files: Vec<PathBuf>, kitty_keyboard: bool) -> App {
        let (config, warnings) = ez_config::load(Some(&root));
        let theme = Theme::by_name(&config.ui.theme);
        let syntax_styles = theme.syntax_table();
        let mut registers = Registers::new();
        let cb = SystemClipboard::detect();
        let clipboard_backend = cb.backend_name();
        registers.set_clipboard(Box::new(cb));
        registers.sync_unnamed = config.editor.clipboard_unnamed;
        ez_workspace::recent::push(&root);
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
            syntax: SyntaxEngine::new(),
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
        };
        for f in files {
            app.open_path(&f);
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

    pub fn gutter_width(&self, doc: &Document) -> u16 {
        if self.config.editor.line_numbers == ez_config::LineNumbers::Off {
            return 1;
        }
        let digits = text::line_count(doc.rope()).to_string().len().max(3) as u16;
        digits + 2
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
                if doc.language.is_none() {
                    doc.language = ez_syntax::detect(&p, None).map(str::to_string);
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

    pub fn open_finder(&mut self, query: &str) {
        let files = self.file_list();
        let items = files
            .into_iter()
            .map(|f| PickItem { action: PickAction::OpenFile(self.root.join(&f)), label: f, detail: String::new() })
            .collect();
        let mut p = Picker::new("Open file", items, true);
        p.input.set(query);
        p.refilter();
        self.overlay = Overlay::Picker(p);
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
            _ => {}
        }
        if self.focus != Focus::Editor {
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
        if self.focus == Focus::Explorer {
            self.explorer_key(key);
            return;
        }
        self.editor_key(key);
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
        if !self.explorer.visible {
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

        let fx = self.with_engine(|e, ctx| e.handle_key(key, ctx)).unwrap_or_default();
        self.ensure_visible();
        self.process_effects(fx);
        let printable = key.printable().is_some() || key.code == KeyCode::Backspace;
        self.update_completion(printable, false);
    }

    fn accept_completion(&mut self) {
        let Some(comp) = self.completion.take() else { return };
        let Some(word) = comp.items.get(comp.selected).cloned() else { return };
        let n = comp.prefix.chars().count();
        let mut keys = vec![Key::plain(KeyCode::Backspace); n];
        keys.extend(word.chars().map(Key::char));
        for k in keys {
            let fx = self.with_engine(|e, ctx| e.handle_key(k, ctx)).unwrap_or_default();
            self.process_effects(fx);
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
        let min = if force { 1 } else { self.config.editor.autocomplete_min_chars.max(1) };
        if prefix.chars().count() < min {
            self.completion = None;
            return;
        }
        let ids: Vec<DocId> = self.editor.docs.keys().copied().collect();
        let mut all = HashSet::new();
        for id in ids {
            for w in self.words_of(id) {
                all.insert(w);
            }
        }
        let lower = prefix.to_lowercase();
        let mut items: Vec<String> =
            all.into_iter().filter(|w| *w != prefix && w.to_lowercase().starts_with(&lower)).collect();
        items.sort_by(|a, b| {
            let ca = !a.starts_with(&prefix);
            let cb = !b.starts_with(&prefix);
            ca.cmp(&cb).then(a.len().cmp(&b.len())).then(a.cmp(b))
        });
        items.truncate(12);
        self.completion = if items.is_empty() { None } else { Some(Completion { items, selected: 0, prefix }) };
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
                Effect::Lsp(r) => self.msg(format!("{r:?}: language servers arrive in Phase 2 (see docs/ROADMAP.md)")),
                Effect::Message(m) => self.msg(m),
                Effect::Error(m) => self.err(m),
                Effect::RepeatLastCommand => {
                    if let Some(c) = self.last_ex.clone() {
                        self.run_command(&c);
                    }
                }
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
        let Some(view) = self.editor.view_mut() else { return };
        let line = rope.char_to_line(view.sel.primary().head.min(rope.len_chars()));
        match s {
            Scroll::CursorCenter => view.scroll_line = line.saturating_sub(h / 2),
            Scroll::CursorTop => view.scroll_line = line.saturating_sub(so),
            Scroll::CursorBottom => view.scroll_line = (line + so + 1).saturating_sub(h),
            Scroll::LinesDown(n) => view.scroll_line = (view.scroll_line + n).min(last),
            Scroll::LinesUp(n) => view.scroll_line = view.scroll_line.saturating_sub(n),
        }
        if matches!(s, Scroll::LinesDown(_) | Scroll::LinesUp(_)) {
            // Keep the cursor inside the viewport, like Vim's Ctrl-e/Ctrl-y.
            let top = view.scroll_line + so;
            let bottom = (view.scroll_line + h).saturating_sub(so + 1);
            let target = line.clamp(top.min(last), bottom.max(top).min(last));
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
        let w = (rect.width as usize).saturating_sub(gutter).max(1);
        let so = self.config.editor.scrolloff.min(h.saturating_sub(1) / 2);
        let Some(view) = self.editor.view_mut() else { return };
        let head = view.sel.primary().head.min(rope.len_chars());
        let line = rope.char_to_line(head);
        if line < view.scroll_line + so {
            view.scroll_line = line.saturating_sub(so);
        } else if line + so >= view.scroll_line + h {
            view.scroll_line = (line + so + 1).saturating_sub(h);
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
            Overlay::Picker(mut p) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    if let Some(item) = p.current().cloned() {
                        self.pick(item.action, key.mods.ctrl);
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
            PickAction::RunCommand(c) => self.run_command(&c),
            PickAction::FillCommand(c) => self.open_cmdline(':', &c),
            PickAction::OpenWorkspace(p) => self.open_workspace(&p),
            PickAction::SwitchBuffer(id) => {
                self.blur();
                self.editor.show_doc(id);
                self.focus = Focus::Editor;
            }
        }
    }

    fn submit_prompt(&mut self, p: Prompt) {
        let input = p.input.text.trim().to_string();
        if input.is_empty() {
            return;
        }
        match p.action {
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
        let last = text::line_count(rope) - 1;
        let row = y.saturating_sub(rect.y) as usize;
        let line = (v.scroll_line + row).min(last);
        let tx = rect.x + gutter;
        let col = v.scroll_col + x.saturating_sub(tx) as usize;
        Some(text::pos_at_visual_col(rope, line, col, self.config.editor.tab_width.max(1)))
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
                            self.overlay = Overlay::None;
                            if let Some(a) = action {
                                self.pick(a, false);
                            }
                        } else {
                            p.selected = i;
                        }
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
                WelcomeAction::Help => self.run_command("help"),
            },
            Hit::PickerItem(_) | Hit::MenuItem(_) | Hit::ConfirmButton(_) | Hit::Overlay => {}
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
            Some(Drag::Sidebar) => {
                self.explorer.width = x.clamp(12, 80);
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
            Some(Hit::Text { pane, .. }) | Some(Hit::Tab { pane, .. }) => {
                let last = self
                    .editor
                    .panes
                    .get(&pane)
                    .and_then(|p| p.view())
                    .and_then(|v| self.editor.docs.get(&v.doc))
                    .map(|d| text::line_count(d.rope()))
                    .unwrap_or(1);
                if let Some(v) = self.editor.panes.get_mut(&pane).and_then(|p| p.view_mut()) {
                    v.scroll_line = if down {
                        (v.scroll_line + n).min(last.saturating_sub(1))
                    } else {
                        v.scroll_line.saturating_sub(n)
                    };
                }
            }
            Some(Hit::ExplorerRow(_)) | Some(Hit::ExplorerArea) => {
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
                    ("Split right".into(), "C-w v".into(), MenuAction::Ex("vsplit".into())),
                    ("Split down".into(), "C-w s".into(), MenuAction::Ex("split".into())),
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
                    ("Refresh".into(), "R".into(), MenuAction::Ex("refresh".into())),
                ]
            }
            Some(Hit::ExplorerArea) => {
                let root = self.root.clone();
                vec![
                    ("New file".into(), "a".into(), MenuAction::NewFile(root.clone())),
                    ("New folder".into(), "A".into(), MenuAction::NewDir(root)),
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
            _ => return,
        };
        self.overlay = Overlay::Menu(ContextMenu { x, y, items, selected: 0 });
    }
}
