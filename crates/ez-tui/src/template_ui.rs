//! New-project wizard (`:newproject`): pick a template, answer its variables in a
//! form, review conflicts, generate, then open the project and optionally run
//! its setup steps in a terminal.

use std::path::{Path, PathBuf};

use ez_core::{Key, KeyCode};
use ez_templates::{Answers, Plan, Template, VarKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Clear;

use crate::app::{App, Hit};
use crate::render::{fill, put_str};
use crate::ui::{Confirm, ConfirmAction, LineInput, Overlay, PickAction, PickItem, Picker};

/// The destination field comes first; then one field per template variable.
const DEST: usize = usize::MAX;

struct Field {
    /// Index into the template's variables, or `DEST`.
    var: usize,
    input: LineInput,
    /// Edited by the user: no longer follows its default.
    touched: bool,
}

pub struct Wizard {
    template: Template,
    fields: Vec<Field>,
    /// Index into `visible()`; `visible().len()` is the Create button.
    focus: usize,
    error: Option<String>,
    /// Folder the default destination is placed in.
    parent: PathBuf,
    /// Infrastructure templates add files to the current workspace.
    in_place: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateConfirm {
    Overwrite,
    Open { setup: bool },
}

impl Wizard {
    fn new(template: Template, root: &Path) -> Wizard {
        let in_place = !template.git_init() || template.info().category == "infra";
        let parent = if in_place { root.to_path_buf() } else { root.parent().unwrap_or(root).to_path_buf() };
        let mut fields = vec![Field { var: DEST, input: LineInput::with(""), touched: false }];
        for i in 0..template.variables().len() {
            fields.push(Field { var: i, input: LineInput::with(""), touched: false });
        }
        let mut w = Wizard { template, fields, focus: 0, error: None, parent, in_place };
        w.refresh_defaults();
        // Start on the first variable: the destination usually follows the name.
        w.focus = if w.visible().len() > 1 { 1 } else { 0 };
        w
    }

    /// Answers typed so far (untouched fields excluded, so defaults can follow).
    fn touched_answers(&self) -> Answers {
        let vars = self.template.variables();
        self.fields
            .iter()
            .filter(|f| f.var != DEST && f.touched)
            .map(|f| (vars[f.var].name.clone(), f.input.text.clone()))
            .collect()
    }

    fn answers(&self) -> Answers {
        let vars = self.template.variables();
        self.fields.iter().filter(|f| f.var != DEST).map(|f| (vars[f.var].name.clone(), f.input.text.clone())).collect()
    }

    fn refresh_defaults(&mut self) {
        let resolved = self.template.resolve_defaults(&self.touched_answers()).unwrap_or_default();
        let vars = self.template.variables().to_vec();
        for f in self.fields.iter_mut().filter(|f| f.var != DEST && !f.touched) {
            let v = &vars[f.var];
            let value = resolved.get(&v.name).cloned().unwrap_or_default();
            let value = match v.kind {
                VarKind::Bool if value.is_empty() => "false".into(),
                VarKind::Choice if value.is_empty() => v.choices.first().cloned().unwrap_or_default(),
                _ => value,
            };
            f.input.set(&value);
        }
        if !self.fields[0].touched {
            let name = resolved.get("project_name").cloned().unwrap_or_default();
            let dest = if self.in_place || name.is_empty() { self.parent.clone() } else { self.parent.join(name) };
            self.fields[0].input.set(&dest.to_string_lossy());
        }
    }

    /// Field indices currently shown (variables whose condition holds).
    fn visible(&self) -> Vec<usize> {
        let answers = self.answers();
        let vars = self.template.variables();
        (0..self.fields.len())
            .filter(|&i| self.fields[i].var == DEST || vars[self.fields[i].var].applies(&answers))
            .collect()
    }

    fn label(&self, i: usize) -> String {
        let f = &self.fields[i];
        if f.var == DEST { "Destination".into() } else { self.template.variables()[f.var].prompt.clone() }
    }

    fn kind(&self, i: usize) -> VarKind {
        let f = &self.fields[i];
        if f.var == DEST { VarKind::String } else { self.template.variables()[f.var].kind }
    }

    /// Space / arrows on a bool or choice field.
    fn cycle(&mut self, i: usize, delta: isize) {
        match self.kind(i) {
            VarKind::Bool => {
                let v = self.fields[i].input.text == "true";
                self.fields[i].input.set(if v { "false" } else { "true" });
            }
            VarKind::Choice => {
                let choices = self.template.variables()[self.fields[i].var].choices.clone();
                if choices.is_empty() {
                    return;
                }
                let cur = choices.iter().position(|c| *c == self.fields[i].input.text).unwrap_or(0) as isize;
                let n = choices.len() as isize;
                self.fields[i].input.set(&choices[(cur + delta).rem_euclid(n) as usize]);
            }
            VarKind::String => return,
        }
        self.fields[i].touched = true;
        self.refresh_defaults();
    }

    fn dest(&self) -> PathBuf {
        let raw = self.fields[0].input.text.trim();
        let expanded = match raw.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().map(|h| h.join(rest)).unwrap_or_else(|| PathBuf::from(raw)),
            None => PathBuf::from(raw),
        };
        if expanded.is_absolute() { expanded } else { self.parent.join(expanded) }
    }
}

impl App {
    /// `:newproject [template]`: pick a template, or open the form for one.
    pub fn new_project(&mut self, id: &str) {
        if !id.is_empty() {
            return match ez_templates::load(id, Some(&self.root)) {
                Ok(t) => self.overlay = Overlay::Wizard(Box::new(Wizard::new(t, &self.root))),
                Err(e) => self.err(format!("{e}")),
            };
        }
        let items: Vec<PickItem> = ez_templates::list(Some(&self.root))
            .into_iter()
            .map(|t| {
                let detail = format!("{} · {}", t.language, t.description);
                PickItem::new(&t.name, &detail, PickAction::RunCommand(format!("newproject {}", t.id)))
            })
            .collect();
        self.overlay = Overlay::Picker(Picker::new("New project from template", items, false));
    }

    pub fn wizard_key(&mut self, mut w: Box<Wizard>, key: Key) {
        let vis = w.visible();
        let on_button = w.focus >= vis.len();
        let field = vis.get(w.focus).copied();
        w.error = None;
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Tab | KeyCode::Down => w.focus = (w.focus + 1).min(vis.len()),
            KeyCode::BackTab | KeyCode::Up => w.focus = w.focus.saturating_sub(1),
            KeyCode::Enter if on_button || (key.mods.ctrl) || w.focus + 1 == vis.len() => {
                return self.wizard_create(w);
            }
            KeyCode::Enter => w.focus += 1,
            KeyCode::Char('s') if key.mods.ctrl => return self.wizard_create(w),
            KeyCode::Char(' ') if field.is_some_and(|i| w.kind(i) != VarKind::String) => w.cycle(field.unwrap_or(0), 1),
            KeyCode::Left | KeyCode::Char('h') if field.is_some_and(|i| w.kind(i) == VarKind::Choice) => {
                w.cycle(field.unwrap_or(0), -1)
            }
            KeyCode::Right | KeyCode::Char('l') if field.is_some_and(|i| w.kind(i) == VarKind::Choice) => {
                w.cycle(field.unwrap_or(0), 1)
            }
            _ => {
                if let Some(i) = field.filter(|i| w.kind(*i) == VarKind::String)
                    && w.fields[i].input.handle(key)
                {
                    w.fields[i].touched = true;
                    w.refresh_defaults();
                }
            }
        }
        self.overlay = Overlay::Wizard(w);
    }

    pub fn wizard_paste(&mut self, text: &str) {
        if let Overlay::Wizard(w) = &mut self.overlay {
            let vis = w.visible();
            if let Some(i) = vis.get(w.focus).copied().filter(|i| w.kind(*i) == VarKind::String) {
                w.fields[i].input.insert_str(text.lines().next().unwrap_or(""));
                w.fields[i].touched = true;
                w.refresh_defaults();
            }
        }
    }

    pub fn wizard_click(&mut self, hit: WizardHit) {
        let Overlay::Wizard(w) = &mut self.overlay else { return };
        match hit {
            WizardHit::Field(i) => {
                let vis = w.visible();
                if let Some(pos) = vis.iter().position(|v| *v == i) {
                    if w.focus == pos {
                        w.cycle(i, 1);
                    }
                    w.focus = pos;
                }
            }
            WizardHit::Create => {
                let Overlay::Wizard(w) = std::mem::replace(&mut self.overlay, Overlay::None) else { return };
                self.wizard_create(w);
            }
            WizardHit::Cancel => self.overlay = Overlay::None,
        }
    }

    fn wizard_create(&mut self, mut w: Box<Wizard>) {
        let answers = w.answers();
        if let Err(errors) = w.template.validate(&answers) {
            let (var, msg) = &errors[0];
            w.error = Some(format!("{var}: {msg}"));
            if let Some(pos) = w
                .visible()
                .iter()
                .position(|&i| w.fields[i].var != DEST && w.template.variables()[w.fields[i].var].name == *var)
            {
                w.focus = pos;
            }
            self.overlay = Overlay::Wizard(w);
            return;
        }
        let dest = w.dest();
        let plan = match w.template.plan(&answers, &dest) {
            Ok(p) => p,
            Err(e) => {
                w.error = Some(e.to_string());
                self.overlay = Overlay::Wizard(w);
                return;
            }
        };
        let conflicts = plan.conflicts().count();
        if conflicts > 0 || (plan.dest_not_empty && !w.in_place) {
            let message = if conflicts > 0 {
                let names: Vec<String> = plan.conflicts().take(4).map(|f| f.rel_path.display().to_string()).collect();
                format!("{conflicts} file(s) already exist and will be replaced: {}", names.join(", "))
            } else {
                format!("{} is not empty. Add the project's files to it?", dest.display())
            };
            self.pending_plan = Some(plan);
            self.overlay = Overlay::Confirm(Confirm {
                title: "New project".into(),
                message,
                buttons: vec![
                    ("Continue".into(), ConfirmAction::Template(TemplateConfirm::Overwrite)),
                    ("Cancel".into(), ConfirmAction::Cancel),
                ],
                selected: 1,
            });
            return;
        }
        self.generate_plan(plan, false);
    }

    fn generate_plan(&mut self, plan: Plan, overwrite: bool) {
        let in_place = plan.dest == self.root;
        match ez_templates::generate(&plan, overwrite) {
            Ok(report) => {
                let git = match &report.git {
                    ez_templates::GitStatus::Initialized => ", git repository initialised",
                    ez_templates::GitStatus::Failed(_) => ", git init failed",
                    _ => "",
                };
                let summary = format!("Created {} files in {}{git}", report.files.len(), report.dest.display());
                if in_place {
                    self.tree.refresh();
                    self.msg(summary);
                    if let Some(first) = report.files.first() {
                        self.open_path(first);
                    }
                    return;
                }
                self.msg(summary.clone());
                let mut buttons =
                    vec![("Open project".into(), ConfirmAction::Template(TemplateConfirm::Open { setup: false }))];
                if !report.post_create.is_empty() {
                    buttons.push((
                        format!("Open + run setup ({})", report.post_create.len()),
                        ConfirmAction::Template(TemplateConfirm::Open { setup: true }),
                    ));
                }
                buttons.push(("Stay here".into(), ConfirmAction::Cancel));
                let steps: Vec<String> = report.post_create.iter().map(|s| s.description.clone()).collect();
                let message =
                    if steps.is_empty() { summary } else { format!("{summary}. Setup steps: {}", steps.join("; ")) };
                self.pending_report = Some(report);
                self.overlay =
                    Overlay::Confirm(Confirm { title: "Project created".into(), message, buttons, selected: 0 });
            }
            Err(e) => self.err(format!("Could not create the project: {e}")),
        }
    }

    pub fn template_confirm(&mut self, c: TemplateConfirm) {
        match c {
            TemplateConfirm::Overwrite => {
                if let Some(plan) = self.pending_plan.take() {
                    self.generate_plan(plan, true);
                }
            }
            TemplateConfirm::Open { setup } => {
                let Some(report) = self.pending_report.take() else { return };
                self.open_workspace(&report.dest);
                if let Some(readme) =
                    ["README.md", "README.compose.md"].iter().map(|n| report.dest.join(n)).find(|p| p.exists())
                {
                    self.open_path(&readme);
                }
                if setup && !report.post_create.is_empty() {
                    let script: Vec<String> = report
                        .post_create
                        .iter()
                        .map(|s| {
                            format!(
                                "printf '\\033[1m==> %s\\033[0m\\n' {} && {}",
                                crate::term_ui::sh_quote(&s.description),
                                s.command
                            )
                        })
                        .collect();
                    let cmd = script.join(" && ");
                    if self.new_terminal_in(None, Some(cmd), Some("setup".into()), report.dest.clone()).is_some() {
                        self.show_panel(crate::panel::PanelTab::Terminal, false);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardHit {
    Field(usize),
    Create,
    Cancel,
}

pub fn draw_wizard(f: &mut Frame, w: &Wizard, area: Rect, t: &crate::theme::Theme, hits: &mut crate::app::HitMap) {
    let vis = w.visible();
    let width = area.width.saturating_sub(4).min(96);
    let height = (vis.len() as u16 + 7).min(area.height.saturating_sub(2));
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(Clear, rect);
    let title = format!("New project: {}", w.template.info().name);
    f.render_widget(crate::render::block(&title, t), rect);
    hits.push(rect, Hit::Overlay);
    let inner = Rect { x: rect.x + 2, y: rect.y + 1, width: rect.width.saturating_sub(4), height: rect.height - 2 };
    let base = Style::default().bg(t.popup_bg).fg(t.fg);
    put_str(f.buffer_mut(), inner.x, inner.y, &w.template.info().description, inner.width, base.fg(t.dim));
    let label_w = vis.iter().map(|&i| w.label(i).chars().count()).max().unwrap_or(10).min(32) as u16 + 2;
    let rows = inner.height.saturating_sub(4) as usize;
    let scroll = w.focus.saturating_sub(rows.saturating_sub(1)).min(vis.len().saturating_sub(rows));
    for (row, &i) in vis.iter().enumerate().skip(scroll).take(rows) {
        let y = inner.y + 2 + (row - scroll) as u16;
        let focused = row == w.focus;
        let lstyle = if focused { base.fg(t.accent).add_modifier(Modifier::BOLD) } else { base.fg(t.dim) };
        put_str(f.buffer_mut(), inner.x, y, &w.label(i), label_w - 2, lstyle);
        let vx = inner.x + label_w;
        let vw = inner.width.saturating_sub(label_w);
        let field = Rect { x: vx, y, width: vw, height: 1 };
        let fbg = if focused { t.selection } else { t.panel_bg };
        fill(f.buffer_mut(), field, base.bg(fbg));
        let text = &w.fields[i].input.text;
        let shown = match w.kind(i) {
            VarKind::Bool => format!(" [{}]", if text == "true" { "x" } else { " " }),
            VarKind::Choice => format!(" ‹ {text} ›"),
            VarKind::String => format!(" {text}"),
        };
        put_str(f.buffer_mut(), vx, y, &shown, vw, base.bg(fbg));
        if focused && w.kind(i) == VarKind::String {
            let cx = vx + 1 + text.chars().take(w.fields[i].input.cursor).count() as u16;
            f.set_cursor_position(Position { x: cx.min(vx + vw.saturating_sub(1)), y });
        }
        hits.push(Rect { x: inner.x, width: inner.width, ..field }, Hit::Wizard(WizardHit::Field(i)));
    }
    // Help or error line, then buttons.
    let help_y = rect.y + rect.height - 3;
    let focused_field = vis.get(w.focus).copied();
    let (msg, style) = match (&w.error, focused_field) {
        (Some(e), _) => (e.clone(), base.fg(t.error)),
        (None, Some(i)) if w.fields[i].var != DEST => {
            let v = &w.template.variables()[w.fields[i].var];
            let hint = match v.kind {
                VarKind::Bool => "Space toggles",
                VarKind::Choice => "Space or ←/→ choose",
                VarKind::String => "",
            };
            (format!("{} {hint}", v.help.clone().unwrap_or_default()).trim().to_string(), base.fg(t.dim))
        }
        (None, Some(_)) => ("Folder to create (~ is your home)".into(), base.fg(t.dim)),
        (None, None) => (String::new(), base),
    };
    put_str(f.buffer_mut(), inner.x, help_y, &msg, inner.width, style);
    let by = rect.y + rect.height - 2;
    let on_button = w.focus >= vis.len();
    let create_style =
        if on_button { base.bg(t.accent).fg(t.bg).add_modifier(Modifier::BOLD) } else { base.bg(t.border) };
    let x = put_str(f.buffer_mut(), inner.x, by, " Create ", 8, create_style);
    hits.push(Rect { x: inner.x, y: by, width: 8, height: 1 }, Hit::Wizard(WizardHit::Create));
    let cx = x + 2;
    put_str(f.buffer_mut(), cx, by, " Cancel ", 8, base.bg(t.border));
    hits.push(Rect { x: cx, y: by, width: 8, height: 1 }, Hit::Wizard(WizardHit::Cancel));
    put_str(
        f.buffer_mut(),
        cx + 10,
        by,
        "Tab next · Enter on the last field creates · Esc cancel",
        inner.width.saturating_sub(cx + 10 - inner.x),
        base.fg(t.dim),
    );
}
