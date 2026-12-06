//! Workspace sessions: open files, cursors, folds, the split layout, panels,
//! terminals and global marks are saved when ez quits (or switches workspace)
//! and restored when the workspace is opened again without files.
//!
//! Stored as JSON in `<data dir>/ez/sessions/<hash of the workspace path>.json`.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use ez_core::{Selection, text};
use serde::{Deserialize, Serialize};

use crate::app::{App, SidebarView};
use crate::editor::{Dir, Layout, Pane, PaneId, View};
use crate::panel::PanelTab;

const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Session {
    version: u32,
    root: PathBuf,
    layout: SLayout,
    panes: Vec<SPane>,
    focused: usize,
    explorer_visible: bool,
    explorer_width: u16,
    search_sidebar: bool,
    panel_visible: bool,
    panel_tab: String,
    panel_height: u16,
    terminals: Vec<PathBuf>,
    marks: Vec<(char, PathBuf, usize)>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    breakpoints: Vec<crate::dap_ui::SavedBreakpoint>,
    #[serde(default)]
    watches: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
enum SLayout {
    Pane(usize),
    Split { vertical: bool, ratio: f32, a: Box<SLayout>, b: Box<SLayout> },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SPane {
    tabs: Vec<STab>,
    active: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct STab {
    path: PathBuf,
    line: usize,
    col: usize,
    scroll_line: usize,
    folds: Vec<(usize, usize)>,
}

fn session_path(root: &Path) -> Option<PathBuf> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut h);
    Some(dirs::data_dir()?.join("ez").join("sessions").join(format!("{:016x}.json", h.finish())))
}

impl App {
    fn session_snapshot(&self) -> Session {
        let mut order = Vec::new();
        self.editor.layout.panes(&mut order);
        let index: HashMap<PaneId, usize> = order.iter().enumerate().map(|(i, p)| (*p, i)).collect();
        fn layout(l: &Layout, index: &HashMap<PaneId, usize>) -> SLayout {
            match l {
                Layout::Pane(p) => SLayout::Pane(index[p]),
                Layout::Split { dir, ratio, a, b, .. } => SLayout::Split {
                    vertical: *dir == Dir::Vertical,
                    ratio: *ratio,
                    a: Box::new(layout(a, index)),
                    b: Box::new(layout(b, index)),
                },
            }
        }
        let panes = order
            .iter()
            .map(|p| {
                let pane = &self.editor.panes[p];
                let mut out = SPane::default();
                for (i, v) in pane.tabs.iter().enumerate() {
                    let Some(doc) = self.editor.docs.get(&v.doc) else { continue };
                    // Scratch buffers and unnamed files are not restored.
                    let Some(path) = doc.path().filter(|p| p.exists()) else { continue };
                    let rope = doc.rope();
                    let head = v.sel.primary().head.min(rope.len_chars());
                    let line = rope.char_to_line(head);
                    let mut folds = v.folds.clone();
                    folds.sync(doc);
                    if i == pane.active {
                        out.active = out.tabs.len();
                    }
                    out.tabs.push(STab {
                        path: path.to_path_buf(),
                        line,
                        col: head - rope.line_to_char(line),
                        scroll_line: v.scroll_line,
                        folds: folds.ranges(rope),
                    });
                }
                out
            })
            .collect();
        let terminals = self
            .terms
            .terms
            .iter()
            .filter(|t| t.is_alive() && !self.task_runs.contains_key(&t.id()))
            .map(|t| t.cwd())
            .collect();
        Session {
            version: VERSION,
            root: self.root.clone(),
            layout: layout(&self.editor.layout, &index),
            panes,
            focused: index.get(&self.editor.focused).copied().unwrap_or(0),
            explorer_visible: self.explorer.visible,
            explorer_width: self.explorer.width,
            search_sidebar: self.sidebar == SidebarView::Search,
            panel_visible: self.panel.visible,
            panel_tab: format!("{:?}", self.panel.tab),
            panel_height: self.panel.height,
            terminals,
            marks: self.global_marks_for_session(),
            profile: self.docker.profile.clone(),
            breakpoints: self.debug_session_breakpoints(),
            watches: self.debug.watches.clone(),
        }
    }

    /// Save the session of the current workspace.
    pub fn save_session(&self) {
        if !self.config.ui.restore_session {
            return;
        }
        let Some(path) = session_path(&self.root) else { return };
        let session = self.session_snapshot();
        // Nothing worth restoring: leave an older session alone.
        if session.panes.iter().all(|p| p.tabs.is_empty())
            && session.terminals.is_empty()
            && session.breakpoints.is_empty()
        {
            let _ = std::fs::remove_file(&path);
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(&session) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    pub fn forget_session(&mut self) {
        if let Some(path) = session_path(&self.root) {
            let _ = std::fs::remove_file(path);
        }
        self.msg("Session forgotten");
    }

    /// Restore the saved session of the current workspace; false if there is none.
    pub fn restore_session(&mut self) -> bool {
        let Some(path) = session_path(&self.root) else { return false };
        let Ok(json) = std::fs::read_to_string(&path) else { return false };
        let Ok(s) = serde_json::from_str::<Session>(&json) else { return false };
        if s.version != VERSION || s.root != self.root {
            return false;
        }
        // Panes and their tabs.
        let mut panes: HashMap<PaneId, Pane> = HashMap::new();
        for (i, sp) in s.panes.iter().enumerate() {
            let mut pane = Pane { tabs: Vec::new(), active: 0 };
            for (t, tab) in sp.tabs.iter().enumerate() {
                let Ok(id) = self.load_doc(&tab.path) else { continue };
                let doc = &self.editor.docs[&id];
                let rope = doc.rope();
                let mut view = View::new(id);
                let line = tab.line.min(text::line_count(rope) - 1);
                let pos = (rope.line_to_char(line) + tab.col).min(text::line_end(rope, line));
                view.sel = Selection::point(pos);
                view.scroll_line = tab.scroll_line.min(line);
                view.folds.sync(doc);
                for r in &tab.folds {
                    view.folds.close_range(rope, *r);
                }
                if t == sp.active {
                    pane.active = pane.tabs.len();
                }
                pane.tabs.push(view);
            }
            panes.insert(PaneId(i as u64 + 1), pane);
        }
        let mut next_split = 0;
        fn layout(l: &SLayout, n: usize, next_split: &mut u64) -> Option<Layout> {
            Some(match l {
                SLayout::Pane(i) if *i < n => Layout::Pane(PaneId(*i as u64 + 1)),
                SLayout::Pane(_) => return None,
                SLayout::Split { vertical, ratio, a, b } => {
                    *next_split += 1;
                    Layout::Split {
                        id: *next_split,
                        dir: if *vertical { Dir::Vertical } else { Dir::Horizontal },
                        ratio: ratio.clamp(0.1, 0.9),
                        a: Box::new(layout(a, n, next_split)?),
                        b: Box::new(layout(b, n, next_split)?),
                    }
                }
            })
        }
        if let Some(l) = layout(&s.layout, panes.len(), &mut next_split) {
            self.editor.restore_layout(l, panes, PaneId(s.focused as u64 + 1));
        }
        // Chrome.
        self.explorer.visible = s.explorer_visible;
        self.explorer.width = s.explorer_width.max(12);
        if s.search_sidebar {
            self.sidebar = SidebarView::Search;
        }
        self.panel.height = s.panel_height.max(4);
        self.panel.tab = match s.panel_tab.as_str() {
            "Output" => PanelTab::Output,
            "Terminal" => PanelTab::Terminal,
            _ => PanelTab::Problems,
        };
        for cwd in &s.terminals {
            let cwd = if cwd.is_dir() { cwd.clone() } else { self.root.clone() };
            self.new_terminal_in(None, None, None, cwd);
        }
        self.panel.visible = s.panel_visible;
        if s.profile.is_some() {
            self.docker.profile = s.profile;
        }
        self.debug_restore_breakpoints(s.breakpoints);
        self.debug.watches = s.watches;
        for (mark, path, pos) in s.marks {
            self.restore_global_mark(mark, path, pos);
        }
        self.focus = crate::app::Focus::Editor;
        true
    }
}
