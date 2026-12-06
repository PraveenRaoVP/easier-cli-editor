//! Layered configuration: built-in defaults, then the user's global
//! `~/.config/ez/config.toml`, then the workspace's `.ez/settings.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum InteractionMode {
    Vim,
    Mouse,
    #[default]
    Hybrid,
}

impl InteractionMode {
    pub fn next(self) -> Self {
        match self {
            InteractionMode::Hybrid => InteractionMode::Vim,
            InteractionMode::Vim => InteractionMode::Mouse,
            InteractionMode::Mouse => InteractionMode::Hybrid,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            InteractionMode::Vim => "VIM",
            InteractionMode::Mouse => "MOUSE",
            InteractionMode::Hybrid => "HYBRID",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "vim" | "v" | "1" => Some(InteractionMode::Vim),
            "mouse" | "m" | "2" | "standard" => Some(InteractionMode::Mouse),
            "hybrid" | "h" | "3" => Some(InteractionMode::Hybrid),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LineNumbers {
    Off,
    Absolute,
    Relative,
    #[default]
    Hybrid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorConfig {
    pub tab_width: usize,
    pub expand_tab: bool,
    pub auto_indent: bool,
    pub line_numbers: LineNumbers,
    pub scrolloff: usize,
    pub cursorline: bool,
    /// Mirror the unnamed register to the system clipboard.
    pub clipboard_unnamed: bool,
    pub mouse_scroll_lines: usize,
    pub autocomplete: bool,
    pub autocomplete_min_chars: usize,
    /// Soft-wrap long lines at the window edge (`:set wrap`).
    pub wrap: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        EditorConfig {
            tab_width: 4,
            expand_tab: true,
            auto_indent: true,
            line_numbers: LineNumbers::Hybrid,
            scrolloff: 5,
            cursorline: true,
            clipboard_unnamed: false,
            mouse_scroll_lines: 3,
            wrap: false,
            autocomplete: true,
            autocomplete_min_chars: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub interaction_mode: InteractionMode,
    /// `tokyonight` or `terminal` (uses your terminal's ANSI palette).
    pub theme: String,
    pub explorer_width: u16,
    pub show_explorer: bool,
    /// Use Nerd Font glyphs in the explorer and tabs.
    pub icons: bool,
    /// Reopen the files, layout and terminals of the last session.
    pub restore_session: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            interaction_mode: InteractionMode::Hybrid,
            theme: "tokyonight".into(),
            explorer_width: 30,
            show_explorer: true,
            icons: false,
            restore_session: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub editor: EditorConfig,
    pub ui: UiConfig,
}

pub const DEFAULT_CONFIG_TOML: &str = r#"# ez configuration
# Global: ~/.config/ez/config.toml   Workspace: <project>/.ez/settings.toml
# Workspace settings override global ones key by key.

[editor]
tab_width = 4
expand_tab = true
auto_indent = true
line_numbers = "hybrid"      # off | absolute | relative | hybrid
scrolloff = 5
cursorline = true
clipboard_unnamed = false    # true = yank/delete also go to the system clipboard
mouse_scroll_lines = 3
autocomplete = true
autocomplete_min_chars = 2
wrap = false                 # soft-wrap long lines (:set wrap)

[ui]
interaction_mode = "hybrid"  # vim | mouse | hybrid
theme = "tokyonight"         # tokyonight | terminal
explorer_width = 30
show_explorer = true
icons = false                # true if your terminal font is a Nerd Font
restore_session = true       # reopen files, layout and terminals when ez starts without files
"#;

pub fn global_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("ez").join("config.toml"))
}

pub fn workspace_config_path(root: &Path) -> PathBuf {
    root.join(".ez").join("settings.toml")
}

fn merge(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

fn read_table(path: &Path) -> anyhow::Result<Option<toml::Table>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s.parse::<toml::Table>().map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Load the effective configuration. Errors in a file are returned as
/// warnings alongside the defaults so the editor still starts.
pub fn load(workspace: Option<&Path>) -> (Config, Vec<String>) {
    let mut table = toml::Table::try_from(Config::default()).unwrap_or_default();
    let mut warnings = Vec::new();
    let mut paths = Vec::new();
    if let Some(g) = global_config_path() {
        paths.push(g);
    }
    if let Some(w) = workspace {
        paths.push(workspace_config_path(w));
    }
    for p in paths {
        match read_table(&p) {
            Ok(Some(t)) => merge(&mut table, t),
            Ok(None) => {}
            Err(e) => warnings.push(e.to_string()),
        }
    }
    match Config::deserialize(toml::Value::Table(table)) {
        Ok(c) => (c, warnings),
        Err(e) => {
            warnings.push(format!("config: {e}"));
            (Config::default(), warnings)
        }
    }
}

/// Create a config file with commented defaults if it does not exist.
pub fn ensure_file(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, DEFAULT_CONFIG_TOML)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_template_parses_to_defaults() {
        let c: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        assert_eq!(c.editor.tab_width, 4);
        assert_eq!(c.ui.interaction_mode, InteractionMode::Hybrid);
    }

    #[test]
    fn merging_overrides_keys() {
        let mut base = toml::Table::try_from(Config::default()).unwrap();
        merge(&mut base, "[editor]\ntab_width = 2".parse().unwrap());
        let c = Config::deserialize(toml::Value::Table(base)).unwrap();
        assert_eq!(c.editor.tab_width, 2);
        assert!(c.editor.expand_tab);
    }
}
