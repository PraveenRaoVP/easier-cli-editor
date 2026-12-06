//! Project scaffolding for the ez editor.
//!
//! A template is a directory with a `template.toml` manifest and a `files/` tree. Built-in
//! templates live in `crates/ez-templates/templates/<id>/` and are embedded in the binary by
//! `build.rs`; user templates are loaded from `~/.config/ez/templates/<id>/` and
//! `<workspace>/.ez/templates/<id>/`, overriding built-ins (and each other, in that order) by id.
//!
//! The flow for a UI wizard is:
//!
//! 1. [`list`] the templates, [`load`] one;
//! 2. ask for each [`Template::variables`] entry (skipping those whose [`Variable::applies`] is
//!    false), using [`Template::resolve_defaults`] on the answers so far to prefill the next
//!    prompt, and [`Template::validate`] the result;
//! 3. [`Template::plan`] into a destination, show the files and conflicts;
//! 4. [`generate`], then offer to run the returned [`PostCreateStep`]s in a terminal.
//!
//! This crate never runs post-create steps itself; the only processes it starts are `git`.
//! See [`render`] for the placeholder syntax.

mod generate;
pub mod render;
mod template;

use std::path::{Path, PathBuf};

pub use generate::{GitStatus, Report, generate};
pub use render::Delimiters;
pub use template::{Answers, Plan, PlannedFile, PostCreateStep, Template, VarKind, Variable};

/// Variables every template can use without declaring them.
pub const BUILTIN_VARIABLES: &[&str] = &["year"];

/// Where a template was loaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateSource {
    Builtin,
    /// `~/.config/ez/templates/<id>/`.
    User(PathBuf),
    /// `<workspace>/.ez/templates/<id>/`.
    Workspace(PathBuf),
}

/// Summary of a template, for pickers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Primary language, e.g. "Java", "Python", "TypeScript"; empty for infrastructure.
    pub language: String,
    /// Grouping for pickers, e.g. "backend", "frontend", "native", "infra".
    pub category: String,
    pub tags: Vec<String>,
    pub source: TemplateSource,
}

/// `~/.config/ez/templates` (the same config directory ez-config uses).
pub fn user_templates_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("ez").join("templates"))
}

/// `<root>/.ez/templates`.
pub fn workspace_templates_dir(root: &Path) -> PathBuf {
    root.join(".ez").join("templates")
}

/// The set of template locations: built-ins plus optional user and workspace directories.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub user_dir: Option<PathBuf>,
    pub workspace_dir: Option<PathBuf>,
}

impl Catalog {
    /// Built-ins, `~/.config/ez/templates` and, if given, `<workspace>/.ez/templates`.
    pub fn new(workspace: Option<&Path>) -> Catalog {
        Catalog { user_dir: user_templates_dir(), workspace_dir: workspace.map(workspace_templates_dir) }
    }

    /// Built-ins only.
    pub fn builtin() -> Catalog {
        Catalog::default()
    }

    /// All templates, overridden by id, sorted by name, plus a message per broken user template.
    pub fn scan(&self) -> (Vec<TemplateInfo>, Vec<String>) {
        let mut found: Vec<TemplateInfo> = Vec::new();
        let mut errors = Vec::new();
        let mut add = |info: TemplateInfo| {
            found.retain(|t| t.id != info.id);
            found.push(info);
        };
        for t in template::builtin_ids() {
            match Template::builtin(t) {
                Ok(t) => add(t.info().clone()),
                Err(e) => errors.push(format!("built-in template {t}: {e:#}")),
            }
        }
        for (dir, user) in self.dirs() {
            for path in template::template_dirs(&dir) {
                match template::read_info(&path, user) {
                    Ok(info) => add(info),
                    Err(e) => errors.push(format!("{}: {e:#}", path.display())),
                }
            }
        }
        found.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        (found, errors)
    }

    pub fn list(&self) -> Vec<TemplateInfo> {
        self.scan().0
    }

    /// Load a template by id; the workspace wins over the user directory, which wins over
    /// built-ins.
    pub fn load(&self, id: &str) -> anyhow::Result<Template> {
        for (dir, user) in self.dirs().into_iter().rev() {
            for path in template::template_dirs(&dir) {
                if template::read_info(&path, user).is_ok_and(|i| i.id == id) {
                    return Template::from_dir(&path, user);
                }
            }
        }
        Template::builtin(id)
    }

    fn dirs(&self) -> Vec<(PathBuf, bool)> {
        let mut v = Vec::new();
        if let Some(d) = &self.user_dir {
            v.push((d.clone(), true));
        }
        if let Some(d) = &self.workspace_dir {
            v.push((d.clone(), false));
        }
        v
    }
}

/// All templates from the standard locations (see [`Catalog::new`]). Broken user templates are
/// skipped; use [`Catalog::scan`] to report them.
pub fn list(workspace: Option<&Path>) -> Vec<TemplateInfo> {
    Catalog::new(workspace).list()
}

/// Load a template by id from the standard locations.
pub fn load(id: &str, workspace: Option<&Path>) -> anyhow::Result<Template> {
    Catalog::new(workspace).load(id)
}
