//! Editor model: open documents, panes with tabs, and the split layout.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use ez_core::{DocId, Document, Selection};
use ratatui::layout::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub u64);

/// A tab: one document seen through its own cursor and scroll position.
#[derive(Debug, Clone)]
pub struct View {
    pub doc: DocId,
    pub sel: Selection,
    pub scroll_line: usize,
    pub scroll_col: usize,
    pub sticky_col: Option<usize>,
    pub folds: ez_core::fold::Folds,
}

impl View {
    pub fn new(doc: DocId) -> Self {
        View {
            doc,
            sel: Selection::point(0),
            scroll_line: 0,
            scroll_col: 0,
            sticky_col: None,
            folds: ez_core::fold::Folds::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pane {
    pub tabs: Vec<View>,
    pub active: usize,
}

impl Pane {
    pub fn view(&self) -> Option<&View> {
        self.tabs.get(self.active)
    }
    pub fn view_mut(&mut self) -> Option<&mut View> {
        self.tabs.get_mut(self.active)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Children side by side (`:vsplit`).
    Vertical,
    /// Children stacked (`:split`).
    Horizontal,
}

#[derive(Debug, Clone)]
pub enum Layout {
    Pane(PaneId),
    Split { id: u64, dir: Dir, ratio: f32, a: Box<Layout>, b: Box<Layout> },
}

impl Layout {
    fn contains(&self, p: PaneId) -> bool {
        match self {
            Layout::Pane(x) => *x == p,
            Layout::Split { a, b, .. } => a.contains(p) || b.contains(p),
        }
    }

    /// Replace the leaf `target` with `with`.
    fn replace(&mut self, target: PaneId, with: Layout) -> bool {
        match self {
            Layout::Pane(x) if *x == target => {
                *self = with;
                true
            }
            Layout::Pane(_) => false,
            Layout::Split { a, b, .. } => {
                if a.contains(target) {
                    a.replace(target, with)
                } else {
                    b.replace(target, with)
                }
            }
        }
    }

    /// Remove the leaf `target`, collapsing its parent split.
    fn remove(&mut self, target: PaneId) -> bool {
        match self {
            Layout::Pane(_) => false,
            Layout::Split { a, b, .. } => {
                if matches!(**a, Layout::Pane(x) if x == target) {
                    *self = (**b).clone();
                    true
                } else if matches!(**b, Layout::Pane(x) if x == target) {
                    *self = (**a).clone();
                    true
                } else {
                    a.remove(target) || b.remove(target)
                }
            }
        }
    }

    pub fn set_ratio(&mut self, split_id: u64, r: f32) {
        if let Layout::Split { id, ratio, a, b, .. } = self {
            if *id == split_id {
                *ratio = r.clamp(0.1, 0.9);
            } else {
                a.set_ratio(split_id, r);
                b.set_ratio(split_id, r);
            }
        }
    }

    fn max_split_id(&self) -> u64 {
        match self {
            Layout::Pane(_) => 0,
            Layout::Split { id, a, b, .. } => (*id).max(a.max_split_id()).max(b.max_split_id()),
        }
    }

    pub fn panes(&self, out: &mut Vec<PaneId>) {
        match self {
            Layout::Pane(p) => out.push(*p),
            Layout::Split { a, b, .. } => {
                a.panes(out);
                b.panes(out);
            }
        }
    }

    /// Compute pane rectangles and split borders inside `area`.
    /// Borders are `(split_id, dir, border_rect, split_area)`.
    pub fn compute(&self, area: Rect, panes: &mut Vec<(PaneId, Rect)>, borders: &mut Vec<(u64, Dir, Rect, Rect)>) {
        match self {
            Layout::Pane(p) => panes.push((*p, area)),
            Layout::Split { id, dir, ratio, a, b } => match dir {
                Dir::Vertical => {
                    let total = area.width.saturating_sub(1);
                    let wa = ((total as f32) * ratio).round() as u16;
                    let wa = wa.clamp(1.min(total), total.saturating_sub(1).max(1));
                    let ra = Rect { width: wa, ..area };
                    let border = Rect { x: area.x + wa, width: 1, ..area };
                    let rb = Rect { x: area.x + wa + 1, width: area.width.saturating_sub(wa + 1), ..area };
                    borders.push((*id, *dir, border, area));
                    a.compute(ra, panes, borders);
                    b.compute(rb, panes, borders);
                }
                Dir::Horizontal => {
                    let total = area.height;
                    let ha = ((total as f32) * ratio).round() as u16;
                    let ha = ha.clamp(1.min(total), total.saturating_sub(1).max(1));
                    let ra = Rect { height: ha, ..area };
                    let rb = Rect { y: area.y + ha, height: area.height.saturating_sub(ha), ..area };
                    // The lower pane's tab bar acts as the border.
                    let border = Rect { y: area.y + ha, height: 1, ..area };
                    borders.push((*id, *dir, border, area));
                    a.compute(ra, panes, borders);
                    b.compute(rb, panes, borders);
                }
            },
        }
    }
}

pub struct Editor {
    pub docs: BTreeMap<DocId, Document>,
    pub panes: HashMap<PaneId, Pane>,
    pub layout: Layout,
    pub focused: PaneId,
    next_pane: u64,
    next_split: u64,
    /// Pane rectangles from the last render (for focus movement).
    pub pane_rects: HashMap<PaneId, Rect>,
}

impl Editor {
    pub fn new() -> Self {
        let id = PaneId(1);
        let mut panes = HashMap::new();
        panes.insert(id, Pane { tabs: Vec::new(), active: 0 });
        Editor {
            docs: BTreeMap::new(),
            panes,
            layout: Layout::Pane(id),
            focused: id,
            next_pane: 2,
            next_split: 1,
            pane_rects: HashMap::new(),
        }
    }

    pub fn pane(&self) -> &Pane {
        &self.panes[&self.focused]
    }

    pub fn pane_mut(&mut self) -> &mut Pane {
        self.panes.get_mut(&self.focused).expect("focused pane exists")
    }

    pub fn view(&self) -> Option<&View> {
        self.pane().view()
    }

    pub fn view_mut(&mut self) -> Option<&mut View> {
        self.pane_mut().view_mut()
    }

    pub fn doc(&self) -> Option<&Document> {
        self.view().and_then(|v| self.docs.get(&v.doc))
    }

    pub fn doc_mut(&mut self) -> Option<&mut Document> {
        let id = self.view()?.doc;
        self.docs.get_mut(&id)
    }

    pub fn find_doc_by_path(&self, path: &Path) -> Option<DocId> {
        let canon = path.canonicalize().ok();
        self.docs.iter().find_map(|(id, d)| {
            let p = d.path()?;
            let same = p == path || (canon.is_some() && p.canonicalize().ok() == canon);
            same.then_some(*id)
        })
    }

    /// Replace the layout and panes (restoring a session).
    pub fn restore_layout(&mut self, layout: Layout, panes: HashMap<PaneId, Pane>, focused: PaneId) {
        let mut ids = Vec::new();
        layout.panes(&mut ids);
        if ids.is_empty() || ids.iter().any(|p| !panes.contains_key(p)) || !panes.contains_key(&focused) {
            return;
        }
        self.next_pane = ids.iter().map(|p| p.0).max().unwrap_or(0) + 1;
        self.next_split = layout.max_split_id() + 1;
        self.layout = layout;
        self.panes = panes;
        self.focused = focused;
    }

    pub fn add_doc(&mut self, doc: Document) -> DocId {
        let id = doc.id;
        self.docs.insert(id, doc);
        id
    }

    /// Show `doc` in the focused pane, reusing an existing tab if any.
    pub fn show_doc(&mut self, doc: DocId) {
        let pane = self.pane_mut();
        if let Some(i) = pane.tabs.iter().position(|v| v.doc == doc) {
            pane.active = i;
        } else {
            let at = if pane.tabs.is_empty() { 0 } else { pane.active + 1 };
            pane.tabs.insert(at, View::new(doc));
            pane.active = at;
        }
    }

    /// Is the document visible in any tab?
    pub fn doc_in_use(&self, doc: DocId) -> bool {
        self.panes.values().any(|p| p.tabs.iter().any(|v| v.doc == doc))
    }

    /// Close a tab. Documents no longer shown anywhere are dropped.
    /// Returns the closed document id if it was dropped.
    pub fn close_tab(&mut self, pane: PaneId, idx: usize) -> Option<DocId> {
        let p = self.panes.get_mut(&pane)?;
        if idx >= p.tabs.len() {
            return None;
        }
        let v = p.tabs.remove(idx);
        if p.active >= p.tabs.len() && !p.tabs.is_empty() {
            p.active = p.tabs.len() - 1;
        } else if idx < p.active {
            p.active -= 1;
        }
        let empty = p.tabs.is_empty();
        if empty && self.panes.len() > 1 {
            self.close_pane(pane);
        }
        if !self.doc_in_use(v.doc) {
            self.docs.remove(&v.doc);
            return Some(v.doc);
        }
        None
    }

    pub fn split(&mut self, dir: Dir) -> PaneId {
        let new_id = PaneId(self.next_pane);
        self.next_pane += 1;
        let split_id = self.next_split;
        self.next_split += 1;
        let tabs: Vec<View> = self.pane().view().cloned().into_iter().collect();
        self.panes.insert(new_id, Pane { tabs, active: 0 });
        let old = self.focused;
        self.layout.replace(
            old,
            Layout::Split {
                id: split_id,
                dir,
                ratio: 0.5,
                a: Box::new(Layout::Pane(old)),
                b: Box::new(Layout::Pane(new_id)),
            },
        );
        self.focused = new_id;
        new_id
    }

    pub fn close_pane(&mut self, pane: PaneId) -> bool {
        if self.panes.len() <= 1 {
            return false;
        }
        self.layout.remove(pane);
        let removed = self.panes.remove(&pane);
        if self.focused == pane {
            let mut ids = Vec::new();
            self.layout.panes(&mut ids);
            self.focused = ids[0];
        }
        if let Some(p) = removed {
            for v in p.tabs {
                if !self.doc_in_use(v.doc) {
                    self.docs.remove(&v.doc);
                }
            }
        }
        true
    }

    /// Close every pane except the focused one.
    pub fn only(&mut self) {
        let keep = self.focused;
        let mut ids = Vec::new();
        self.layout.panes(&mut ids);
        for id in ids {
            if id != keep {
                self.close_pane(id);
            }
        }
    }

    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut ids = Vec::new();
        self.layout.panes(&mut ids);
        ids
    }

    /// Neighbouring pane in a direction, using last rendered geometry.
    pub fn neighbor(&self, dx: i32, dy: i32) -> Option<PaneId> {
        let cur = *self.pane_rects.get(&self.focused)?;
        let cx = cur.x as i32 + cur.width as i32 / 2;
        let cy = cur.y as i32 + cur.height as i32 / 2;
        self.pane_rects
            .iter()
            .filter(|(id, _)| **id != self.focused)
            .filter(|(_, r)| {
                let overlap_y = (r.y as i32) < (cur.y + cur.height) as i32 && ((r.y + r.height) as i32) > cur.y as i32;
                let overlap_x = (r.x as i32) < (cur.x + cur.width) as i32 && ((r.x + r.width) as i32) > cur.x as i32;
                match (dx, dy) {
                    (-1, 0) => (r.x + r.width) as i32 <= cur.x as i32 && overlap_y,
                    (1, 0) => r.x as i32 >= (cur.x + cur.width) as i32 && overlap_y,
                    (0, -1) => (r.y + r.height) as i32 <= cur.y as i32 && overlap_x,
                    (0, 1) => r.y as i32 >= (cur.y + cur.height) as i32 && overlap_x,
                    _ => false,
                }
            })
            .min_by_key(|(_, r)| {
                let rx = r.x as i32 + r.width as i32 / 2;
                let ry = r.y as i32 + r.height as i32 / 2;
                (rx - cx).abs() + (ry - cy).abs()
            })
            .map(|(id, _)| *id)
    }

    pub fn modified_docs(&self) -> Vec<&Document> {
        self.docs.values().filter(|d| d.is_modified()).collect()
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}
