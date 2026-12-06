//! Ex commands (`:w`, `:vsplit`, `:%s/a/b/g`, ...) and the command list
//! used for completion and the command palette.

use std::path::{Path, PathBuf};

use ez_config::{InteractionMode, LineNumbers};
use ez_core::{Change, Selection, Transaction, text};

use crate::app::{App, Focus};
use crate::editor::Dir;
use crate::ui::{Overlay, Prompt, PromptAction};

pub struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub args: &'static str,
    pub desc: &'static str,
}

macro_rules! cmd {
    ($name:expr, [$($alias:expr),*], $args:expr, $desc:expr) => {
        CommandSpec { name: $name, aliases: &[$($alias),*], args: $args, desc: $desc }
    };
}

pub const COMMANDS: &[CommandSpec] = &[
    cmd!("write", ["w"], "[path]", "Save the current file"),
    cmd!("wall", ["wa"], "", "Save all modified files"),
    cmd!("quit", ["q"], "", "Close the current tab; quit when it is the last"),
    cmd!("qall", ["qa", "quitall"], "", "Quit the editor"),
    cmd!("wq", ["x", "xit", "exit"], "", "Save and close"),
    cmd!("xall", ["wqa", "xa"], "", "Save all and quit"),
    cmd!("edit", ["e"], "[path]", "Open a file (no path: reload; ! discards changes)"),
    cmd!("enew", ["ene"], "", "New untitled file"),
    cmd!("open", ["o", "find", "files"], "[query]", "Fuzzy-find and open a file"),
    cmd!("browse", ["findfile"], "[path]", "Browse folders and open a file"),
    cmd!("vsplit", ["vs", "vsp"], "[path]", "Split the editor vertically"),
    cmd!("split", ["sp"], "[path]", "Split the editor horizontally"),
    cmd!("vnew", ["vne"], "", "Vertical split with a new file"),
    cmd!("new", [], "", "Horizontal split with a new file"),
    cmd!("close", ["clo", "bdelete", "bd"], "", "Close the current tab"),
    cmd!("only", ["on"], "", "Close all other split panes"),
    cmd!("bnext", ["bn", "tabnext", "tabn"], "", "Next tab"),
    cmd!("bprevious", ["bp", "bprev", "tabprevious", "tabp"], "", "Previous tab"),
    cmd!("buffers", ["ls", "files!"], "", "List open buffers"),
    cmd!("nohlsearch", ["noh", "nohl"], "", "Clear search highlighting"),
    cmd!("substitute", ["s"], "/pat/rep/[g]", "Replace with a regex (use % for the whole file)"),
    cmd!("sort", [], "", "Sort lines (range or whole file)"),
    cmd!("set", ["se"], "option", "Change a setting (number, relativenumber, tabstop=4, expandtab ...)"),
    cmd!("mode", [], "vim|mouse|hybrid", "Switch the interaction mode (also F2 / Ctrl+Shift+M)"),
    cmd!("explorer", ["Ex", "Explore", "E", "tree"], "", "Toggle the file explorer"),
    cmd!("reveal", [], "", "Show the current file in the explorer"),
    cmd!("refresh", [], "", "Re-read the file tree"),
    cmd!("workspace", ["ws", "cd"], "[path]", "Open a folder as the workspace"),
    cmd!("recent", ["workspaces"], "", "Switch to a recent workspace"),
    cmd!("newfile", ["touch"], "name", "Create a file in the workspace"),
    cmd!("http", ["send"], "[send|cancel|list|curl|save|clear]", "Send the HTTP request under the cursor"),
    cmd!("httpenv", [], "[name|none]", "Choose the HTTP client environment"),
    cmd!("httpimport", [], "curl <cmd>|openapi <file>|postman <file>", "Import requests into a .http file"),
    cmd!("db", ["database"], "[connection]", "Database explorer sidebar"),
    cmd!("dbuse", [], "[connection]", "Connection that SQL buffers run on"),
    cmd!("sql", [], "[all|explain|cancel]", "Run the SQL statement under the cursor"),
    cmd!("dbexport", [], "[file.csv|json|sql]", "Export the query result"),
    cmd!("dbedit", [], "", "Edit the workspace database connections"),
    cmd!("debug", [], "[config|attach|stop|restart|pause]", "Start debugging, or continue (F5)"),
    cmd!("break", ["breakpoint"], "[condition|hits <n>]", "Toggle a breakpoint, or set its condition (F9)"),
    cmd!("logpoint", [], "message", "Log a message instead of stopping ({expr} interpolates)"),
    cmd!("breakclear", [], "", "Remove all breakpoints"),
    cmd!("watch", [], "expression", "Add a watch expression"),
    cmd!("eval", [], "expression", "Evaluate in the debugger"),
    cmd!("debuginit", [], "", "Write a starter .ez/launch.toml"),
    cmd!("newproject", ["scaffold"], "[template]", "New project from a template"),
    cmd!("mkdir", [], "name", "Create a folder in the workspace"),
    cmd!("rename", ["mv"], "newname", "Rename the current file"),
    cmd!("delete", ["rm"], "", "Delete the current file"),
    cmd!("saveas", ["sav"], "path", "Save the current file under a new name"),
    cmd!("pwd", [], "", "Show the workspace folder"),
    cmd!("info", ["checkhealth", "health"], "", "Show terminal capabilities (keyboard protocol, mouse, clipboard)"),
    cmd!("config", [], "[workspace]", "Edit the global (or workspace) settings"),
    cmd!("theme", ["colorscheme", "colo"], "tokyonight|terminal", "Change the colour theme"),
    cmd!("palette", [], "", "Open the command palette (F1)"),
    cmd!("lsp", ["LspInfo"], "", "Show language server status"),
    cmd!("definition", ["def"], "", "Go to definition (gd)"),
    cmd!("references", ["refs"], "", "Find references (gr)"),
    cmd!("implementation", ["impl"], "", "Go to implementation"),
    cmd!("hover", [], "", "Show documentation for the symbol under the cursor (K)"),
    cmd!("renamesymbol", ["rn"], "[newname]", "Rename the symbol under the cursor in all files (gR)"),
    cmd!("codeaction", ["ca"], "", "Quick fixes and refactorings (ga)"),
    cmd!("format", ["fmt"], "", "Format the document with the language server"),
    cmd!("problems", ["diagnostics", "copen"], "", "Show the Problems panel (Alt-M)"),
    cmd!("output", [], "", "Show the Output panel"),
    cmd!("panel", [], "", "Toggle the bottom panel (Alt-J)"),
    cmd!("terminal", ["term"], "[shell]", "Open a new terminal (Alt-T focuses the terminal)"),
    cmd!("termsplit", ["vterm"], "", "Open a terminal beside the current one"),
    cmd!("shell", ["shells"], "", "Open a terminal with a chosen shell"),
    cmd!("grep", ["rg", "search"], "[pattern]", "Search the whole project (Alt-F)"),
    cmd!("task", ["run"], "[name]", "Run a task (! repeats the last one)"),
    cmd!("taskinit", [], "", "Write a starter .ez/tasks.toml from detected tasks"),
    cmd!("session", [], "save|restore|forget", "Save, restore or forget the workspace session"),
    cmd!("docker", ["containers"], "[containers|compose|images|volumes|networks]", "Container and compose manager"),
    cmd!("compose", [], "up|down|logs|ps", "Docker Compose for this workspace"),
    cmd!("profile", [], "[name|none]", "Pick the environment profile for terminals, tasks and compose"),
    cmd!("fold", ["foldtoggle"], "", "Toggle the fold at the cursor (za)"),
    cmd!("foldall", ["foldclose"], "", "Close all folds (zM)"),
    cmd!("unfoldall", ["foldopen"], "", "Open all folds (zR)"),
    cmd!("git", ["G"], "", "Open the Git view (Alt-G)"),
    cmd!("commit", [], "[message]", "Commit staged changes (! amends)"),
    cmd!("push", [], "", "Push the current branch (! force-with-lease)"),
    cmd!("pull", [], "", "Pull the current branch (! rebases)"),
    cmd!("fetch", [], "", "Fetch all remotes"),
    cmd!("branch", ["branches"], "[name]", "Switch branch, or create one with a name"),
    cmd!("stash", [], "[message]", "Stash changes (! includes untracked files)"),
    cmd!("blame", [], "", "Show who last changed each line"),
    cmd!("conflict", [], "ours|theirs|both|base", "Resolve the merge conflict under the cursor"),
    cmd!("pr", ["prs"], "[create]", "GitHub pull requests (needs gh)"),
    cmd!("help", ["h"], "", "Show the key reference"),
];

pub fn lookup(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|c| c.name == name || c.aliases.contains(&name))
}

/// Command-name completions for what has been typed so far.
pub fn complete(input: &str) -> Vec<String> {
    let t = input.trim_start_matches(':');
    if t.contains(' ') || t.contains('/') {
        return Vec::new();
    }
    // Skip a leading range (`%`, `'<,'>`, digits).
    let name: String = t.chars().skip_while(|c| !c.is_ascii_alphabetic()).collect();
    let prefix = &t[..t.len() - name.len()];
    let mut out: Vec<String> =
        COMMANDS.iter().filter(|c| c.name.starts_with(&name)).map(|c| format!("{prefix}{}", c.name)).collect();
    if out.is_empty() && !name.is_empty() {
        out = COMMANDS.iter().filter(|c| c.name.contains(&name)).map(|c| format!("{prefix}{}", c.name)).collect();
    }
    out.truncate(12);
    out
}

/// Parse a Vim line range at the start of `s`. Returns 0-based inclusive
/// lines and the remainder of the command.
fn parse_range(s: &str, cur: usize, last: usize, visual: Option<(usize, usize)>) -> (Option<(usize, usize)>, &str) {
    if let Some(rest) = s.strip_prefix('%') {
        return (Some((0, last)), rest);
    }
    fn addr(s: &str, cur: usize, last: usize, visual: Option<(usize, usize)>) -> Option<(usize, &str)> {
        let (mut base, mut rest) = if let Some(r) = s.strip_prefix('.') {
            (cur as isize, r)
        } else if let Some(r) = s.strip_prefix('$') {
            (last as isize, r)
        } else if let Some(r) = s.strip_prefix("'<") {
            (visual?.0 as isize, r)
        } else if let Some(r) = s.strip_prefix("'>") {
            (visual?.1 as isize, r)
        } else {
            let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                if s.starts_with('+') || s.starts_with('-') {
                    (cur as isize, s)
                } else {
                    return None;
                }
            } else {
                (digits.parse::<isize>().ok()? - 1, &s[digits.len()..])
            }
        };
        while let Some(c) = rest.chars().next().filter(|c| *c == '+' || *c == '-') {
            let after = &rest[1..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            let n: isize = if digits.is_empty() { 1 } else { digits.parse().ok()? };
            base += if c == '+' { n } else { -n };
            rest = &after[digits.len()..];
        }
        Some((base.clamp(0, last as isize) as usize, rest))
    }
    let Some((a, rest)) = addr(s, cur, last, visual) else { return (None, s) };
    if let Some(r2) = rest.strip_prefix(',')
        && let Some((b, rest2)) = addr(r2, cur, last, visual)
    {
        return (Some((a.min(b), a.max(b))), rest2);
    }
    (Some((a, a)), rest)
}

/// Convert Vim replacement syntax (`\1`, `&`) to regex crate syntax.
fn convert_replacement(rep: &str) -> String {
    let mut out = String::new();
    let mut chars = rep.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(d) if d.is_ascii_digit() => out.push_str(&format!("${{{d}}}")),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('&') => out.push('&'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            },
            '&' => out.push_str("${0}"),
            '$' => out.push_str("$$"),
            o => out.push(o),
        }
    }
    out
}

impl App {
    fn current_line_info(&self) -> (usize, usize) {
        match (self.editor.view(), self.editor.doc()) {
            (Some(v), Some(d)) => {
                let rope = d.rope();
                (rope.char_to_line(v.sel.primary().head.min(rope.len_chars())), text::line_count(rope) - 1)
            }
            _ => (0, 0),
        }
    }

    pub fn run_command(&mut self, line: &str) {
        let line = line.trim().trim_start_matches(':').trim();
        if line.is_empty() {
            return;
        }
        self.last_ex = Some(line.to_string());
        let (cur, last) = self.current_line_info();
        let (range, rest) = parse_range(line, cur, last, self.vim.last_visual_lines());
        let rest = rest.trim_start();
        if rest.is_empty() {
            if let Some((_, b)) = range {
                self.goto_line(b);
            }
            return;
        }
        let name: String = rest.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let after = &rest[name.len()..];
        let bang = after.starts_with('!');
        let args = after.trim_start_matches('!').trim();

        // `:s/pat/rep/flags` (any non-alphanumeric delimiter).
        if (name == "s" || name == "substitute")
            && after.chars().next().is_some_and(|c| !c.is_alphanumeric() && c != ' ')
        {
            self.substitute(range.unwrap_or((cur, cur)), after);
            return;
        }

        let Some(spec) = lookup(&name) else {
            self.err(format!("E492: Not an editor command: {rest}"));
            return;
        };
        match spec.name {
            "write" => {
                let path = (!args.is_empty()).then(|| PathBuf::from(args));
                if self.save_current(path) {
                    self.reload_config_if_needed();
                }
            }
            "saveas" => {
                if args.is_empty() {
                    self.overlay = Overlay::Prompt(Prompt {
                        title: "Save as".into(),
                        input: Default::default(),
                        action: PromptAction::SaveAs,
                    });
                } else {
                    self.save_current(Some(PathBuf::from(args)));
                }
            }
            "wall" => {
                let n = self.save_all();
                self.msg(format!("{n} file(s) written"));
            }
            "quit" => self.quit_tab(bang),
            "qall" => self.request_quit(bang),
            "wq" => {
                let modified =
                    self.editor.doc().is_some_and(|d| d.is_modified() || d.path().is_some_and(|p| !p.exists()));
                if !modified || self.save_current(None) {
                    self.quit_tab(false);
                }
            }
            "xall" => {
                self.save_all();
                self.request_quit(false);
            }
            "edit" => {
                if args.is_empty() {
                    if self.editor.doc().is_some_and(|d| d.is_modified()) && !bang {
                        self.err("E37: No write since last change (add ! to override)");
                    } else {
                        self.reload_current();
                    }
                } else {
                    let p = ez_workspace::resolve(&self.root, args);
                    self.open_path(&p);
                }
            }
            "enew" => {
                self.blur();
                let id = self.editor.add_doc(ez_core::Document::new());
                self.editor.show_doc(id);
                self.focus = Focus::Editor;
            }
            "open" => {
                let p = ez_workspace::resolve(&self.root, args);
                if !args.is_empty() && p.is_file() {
                    self.open_path(&p);
                } else {
                    self.blur();
                    self.open_finder(args);
                }
            }
            "browse" => {
                self.blur();
                let dir = if args.trim().is_empty() {
                    self.default_browse_dir()
                } else {
                    ez_workspace::resolve(&self.root, args)
                };
                self.open_file_browser(&dir, "");
            }
            "vsplit" | "split" | "vnew" | "new" => {
                self.blur();
                let dir = if matches!(spec.name, "vsplit" | "vnew") { Dir::Vertical } else { Dir::Horizontal };
                self.editor.split(dir);
                if matches!(spec.name, "vnew" | "new") {
                    let id = self.editor.add_doc(ez_core::Document::new());
                    self.editor.pane_mut().tabs.clear();
                    self.editor.show_doc(id);
                } else if !args.is_empty() {
                    let p = ez_workspace::resolve(&self.root, args);
                    self.open_path(&p);
                }
                self.focus = Focus::Editor;
            }
            "close" => {
                let pane = self.editor.focused;
                if self.editor.pane().tabs.is_empty() {
                    self.editor.close_pane(pane);
                } else {
                    let idx = self.editor.pane().active;
                    self.request_close_tab(pane, idx, bang);
                }
            }
            "only" => {
                self.blur();
                self.editor.only();
            }
            "bnext" => self.cycle_tab(1),
            "bprevious" => self.cycle_tab(-1),
            "buffers" => self.open_buffers(),
            "nohlsearch" => self.search.highlight = false,
            "sort" => {
                let (a, b) = range.unwrap_or((0, last));
                self.sort_lines(a, b, bang);
            }
            "set" => self.set_option(args),
            "mode" => match InteractionMode::parse(args) {
                Some(m) => self.set_mode(m),
                None if args.is_empty() => {
                    let next = self.mode.next();
                    self.set_mode(next);
                }
                None => self.err("Usage: :mode vim|mouse|hybrid"),
            },
            "explorer" => self.toggle_explorer_focus(),
            "reveal" => {
                if let Some(p) = self.editor.doc().and_then(|d| d.path().map(Path::to_path_buf)) {
                    self.explorer.visible = true;
                    if let Some(i) = self.tree.reveal(&p) {
                        self.explorer.selected = i;
                    }
                }
            }
            "refresh" => {
                self.invalidate_files();
                self.msg("Explorer refreshed");
            }
            "workspace" => {
                if args.is_empty() || args == "switch" || args == "recent" {
                    self.open_recent();
                } else {
                    let arg = args.strip_prefix("open ").unwrap_or(args);
                    let p = ez_workspace::resolve(&self.root, arg);
                    if p.is_dir() {
                        self.open_workspace(&p);
                    } else {
                        self.err(format!("Not a directory: {}", p.display()));
                    }
                }
            }
            "recent" => self.open_recent(),
            "newfile" | "mkdir" => {
                if args.is_empty() {
                    let root = self.root.clone();
                    self.prompt_new(root, spec.name == "mkdir");
                } else {
                    let p = ez_workspace::resolve(&self.root, args);
                    let res =
                        if spec.name == "mkdir" { ez_workspace::create_dir(&p) } else { ez_workspace::create_file(&p) };
                    match res {
                        Ok(()) => {
                            self.invalidate_files();
                            if spec.name == "newfile" {
                                self.open_path(&p);
                            }
                        }
                        Err(e) => self.err(e.to_string()),
                    }
                }
            }
            "rename" => {
                let Some(p) = self.editor.doc().and_then(|d| d.path().map(Path::to_path_buf)) else {
                    self.err("No file to rename");
                    return;
                };
                if args.is_empty() {
                    self.prompt_rename(p);
                } else {
                    self.overlay = Overlay::Prompt(Prompt {
                        title: String::new(),
                        input: crate::ui::LineInput::with(args),
                        action: PromptAction::Rename(p),
                    });
                    if let Overlay::Prompt(pr) = std::mem::replace(&mut self.overlay, Overlay::None) {
                        self.submit_prompt_public(pr);
                    }
                }
            }
            "delete" => match self.editor.doc().and_then(|d| d.path().map(Path::to_path_buf)) {
                Some(p) if p.exists() => self.confirm_delete(p),
                _ => self.err("No file to delete"),
            },
            "pwd" => {
                let r = self.root.display().to_string();
                self.msg(r);
            }
            "info" => {
                let kb = if self.kitty_keyboard {
                    "kitty keyboard protocol: yes (Ctrl+Shift+M works)"
                } else {
                    "kitty keyboard protocol: no (use F2 to switch modes)"
                };
                let mouse = if self.mouse_enabled { "mouse: captured" } else { "mouse: terminal-native (Vim mode)" };
                let info = format!(
                    "ez {} · {kb} · {mouse} · clipboard: {}",
                    env!("CARGO_PKG_VERSION"),
                    self.clipboard_backend
                );
                self.msg(info);
            }
            "config" => {
                let path = if args == "workspace" || args == "ws" {
                    Some(ez_config::workspace_config_path(&self.root))
                } else {
                    ez_config::global_config_path()
                };
                if let Some(p) = path {
                    if let Err(e) = ez_config::ensure_file(&p) {
                        self.err(e.to_string());
                        return;
                    }
                    self.open_path(&p);
                    self.msg("Settings apply when you save this file");
                }
            }
            "theme" => {
                if args.is_empty() {
                    self.msg(format!("theme = {} (available: tokyonight, terminal)", self.config.ui.theme));
                } else {
                    self.config.ui.theme = args.to_string();
                    self.theme = crate::theme::Theme::by_name(args);
                    self.syntax_styles = self.theme.syntax_table();
                }
            }
            "palette" => self.open_palette(),
            "lsp" => self.lsp_status_report(),
            "definition" => self.lsp_request(ez_input::LspRequest::Definition),
            "references" => self.lsp_request(ez_input::LspRequest::References),
            "implementation" => self.lsp_request(ez_input::LspRequest::Implementation),
            "hover" => self.lsp_request(ez_input::LspRequest::Hover),
            "codeaction" => self.lsp_request(ez_input::LspRequest::CodeAction),
            "format" => self.lsp_request(ez_input::LspRequest::Format),
            "renamesymbol" => {
                if args.is_empty() {
                    self.lsp_request(ez_input::LspRequest::Rename);
                } else {
                    self.lsp_rename(args);
                }
            }
            "problems" => self.show_panel(crate::panel::PanelTab::Problems, true),
            "output" => self.show_panel(crate::panel::PanelTab::Output, true),
            "panel" => self.toggle_panel(),
            "terminal" => {
                let shell = (!args.is_empty()).then(|| args.to_string());
                self.new_terminal(shell, None, None);
                self.show_panel(crate::panel::PanelTab::Terminal, true);
            }
            "termsplit" => self.split_terminal(),
            "shell" => self.pick_shell(),
            "grep" => self.open_search((!args.is_empty()).then_some(args)),
            "task" => {
                if bang {
                    self.rerun_last_task();
                } else if args.is_empty() {
                    self.open_tasks();
                } else {
                    self.run_task(args);
                }
            }
            "taskinit" => self.task_init(),
            "docker" => {
                use crate::docker_ui::DockerTab as T;
                let tab = match args {
                    "" => None,
                    "containers" | "ps" => Some(T::Containers),
                    "compose" => Some(T::Compose),
                    "images" => Some(T::Images),
                    "volumes" => Some(T::Volumes),
                    "networks" => Some(T::Networks),
                    _ => return self.err(format!("E475: Invalid argument: {args}")),
                };
                self.open_docker(tab);
            }
            "compose" => self.compose_command(args),
            "newproject" => self.new_project(args),
            "debug" => self.debug_command(args),
            "break" => self.break_command(args),
            "logpoint" => {
                if args.is_empty() {
                    return self.err("E471: Argument required");
                }
                self.debug_toggle_breakpoint(None, Some(args.to_string()));
            }
            "breakclear" => self.debug_clear_breakpoints(),
            "watch" => self.debug_add_watch(args),
            "eval" => {
                self.debug_eval(args);
                self.show_panel(crate::panel::PanelTab::Console, false);
            }
            "debuginit" => self.debug_init(),
            "db" => self.open_db(args),
            "dbuse" => self.db_use(args),
            "sql" => self.sql_command(args),
            "dbexport" => self.db_export(args),
            "dbedit" => self.db_edit_config(),
            "http" => self.http_command(args),
            "httpenv" => self.http_env_command(args),
            "httpimport" => self.http_import(args),
            "profile" => self.profile_command(args),
            "session" => match args {
                "save" | "" => {
                    self.save_session();
                    self.msg("Session saved");
                }
                "restore" => {
                    if !self.restore_session() {
                        self.err("No saved session for this workspace");
                    }
                }
                "forget" => self.forget_session(),
                _ => self.err("E475: Invalid argument: use save, restore or forget"),
            },
            "fold" => self.fold_cmd(ez_input::FoldCmd::Toggle),
            "foldall" => self.fold_cmd(ez_input::FoldCmd::CloseAll),
            "unfoldall" => self.fold_cmd(ez_input::FoldCmd::OpenAll),
            "git" | "commit" | "push" | "pull" | "fetch" | "branch" | "stash" | "blame" | "conflict" | "pr" => {
                self.git_command(spec.name, args, bang)
            }
            "help" => {
                self.open_scratch("[Help] keys.md", crate::HELP_TEXT, Some("markdown"));
            }
            _ => self.err(format!("E492: Not an editor command: {rest}")),
        }
    }

    pub fn submit_prompt_public(&mut self, p: Prompt) {
        // Reuse the prompt flow for `:rename newname`.
        self.overlay = Overlay::Prompt(p);
        self.handle_key(ez_core::Key::plain(ez_core::KeyCode::Enter));
    }

    pub fn reload_config_if_needed(&mut self) {
        let Some(path) = self.editor.doc().and_then(|d| d.path().map(Path::to_path_buf)) else { return };
        let global = ez_config::global_config_path();
        let ws = ez_config::workspace_config_path(&self.root);
        if Some(&path) == global.as_ref() || path == ws {
            let (config, warnings) = ez_config::load(Some(&self.root));
            self.config = config;
            self.registers.sync_unnamed = self.config.editor.clipboard_unnamed;
            self.theme = crate::theme::Theme::by_name(&self.config.ui.theme);
            self.syntax_styles = self.theme.syntax_table();
            if self.mode != self.config.ui.interaction_mode {
                self.set_mode(self.config.ui.interaction_mode);
            }
            match warnings.first() {
                Some(w) => self.err(w.clone()),
                None => self.msg("Settings reloaded"),
            }
        }
    }

    fn goto_line(&mut self, line: usize) {
        self.push_jump_here();
        let Some(doc) = self.editor.doc() else { return };
        let rope = doc.rope().clone();
        let last = text::line_count(&rope) - 1;
        let p = text::first_non_blank(&rope, line.min(last));
        if let Some(v) = self.editor.view_mut() {
            v.sel = Selection::point(p);
            v.sticky_col = None;
        }
        self.ensure_visible();
    }

    fn substitute(&mut self, (a, b): (usize, usize), spec: &str) {
        let mut chars = spec.chars();
        let Some(delim) = chars.next() else { return };
        let body: String = chars.collect();
        // Split on unescaped delimiters.
        let mut parts = vec![String::new()];
        let mut esc = false;
        for c in body.chars() {
            if esc {
                if c != delim {
                    parts.last_mut().unwrap().push('\\');
                }
                parts.last_mut().unwrap().push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == delim && parts.len() < 3 {
                parts.push(String::new());
            } else {
                parts.last_mut().unwrap().push(c);
            }
        }
        let pattern = parts.first().cloned().unwrap_or_default();
        let pattern = if pattern.is_empty() { self.search.pattern.clone().unwrap_or_default() } else { pattern };
        let rep = convert_replacement(parts.get(1).map(String::as_str).unwrap_or(""));
        let flags = parts.get(2).cloned().unwrap_or_default();
        let global = flags.contains('g');
        let Some(mut re) = ez_core::search::build_regex(&pattern) else {
            self.err("E35: No previous regular expression");
            return;
        };
        if flags.contains('I')
            && let Ok(r) = ez_core::regex::Regex::new(&pattern)
        {
            re = r;
        }
        let Some(doc) = self.editor.doc() else { return };
        let rope = doc.rope().clone();
        let mut changes = Vec::new();
        let mut count = 0;
        let mut lines_changed = 0;
        let mut last_line = a;
        for l in a..=b.min(text::line_count(&rope) - 1) {
            let line = text::line_text(&rope, l);
            let new = if global { re.replace_all(&line, rep.as_str()) } else { re.replacen(&line, 1, rep.as_str()) };
            if new != line {
                count += if global { re.find_iter(&line).count() } else { 1 };
                lines_changed += 1;
                last_line = l;
                let s = text::line_start(&rope, l);
                changes.push(Change::replace(s, s + text::line_len(&rope, l), new.into_owned()));
            }
        }
        if changes.is_empty() {
            self.err(format!("E486: Pattern not found: {pattern}"));
            return;
        }
        let ed = &mut self.editor;
        let pane = ed.panes.get_mut(&ed.focused).unwrap();
        let view = pane.tabs.get_mut(pane.active).unwrap();
        let doc = ed.docs.get_mut(&view.doc).unwrap();
        let tx = Transaction::from_changes(changes);
        let before = view.sel.clone();
        let after = Selection::point(0);
        view.sel = doc.apply_with_selection(tx, &before, after);
        let r2 = doc.rope().clone();
        view.sel = Selection::point(text::first_non_blank(&r2, last_line));
        self.search.set(&pattern, true);
        self.search.highlight = false;
        self.msg(format!("{count} substitution(s) on {lines_changed} line(s)"));
        self.ensure_visible();
    }

    fn sort_lines(&mut self, a: usize, b: usize, reverse: bool) {
        let Some(doc) = self.editor.doc() else { return };
        let rope = doc.rope().clone();
        let b = b.min(text::line_count(&rope) - 1);
        if a >= b {
            return;
        }
        let mut lines: Vec<String> = (a..=b).map(|l| text::line_text(&rope, l)).collect();
        lines.sort();
        if reverse {
            lines.reverse();
        }
        let s = text::line_start(&rope, a);
        let e = text::line_end(&rope, b);
        let ed = &mut self.editor;
        let pane = ed.panes.get_mut(&ed.focused).unwrap();
        let view = pane.tabs.get_mut(pane.active).unwrap();
        let doc = ed.docs.get_mut(&view.doc).unwrap();
        let tx = Transaction::single(Change::replace(s, e, lines.join("\n")));
        let before = view.sel.clone();
        view.sel = doc.apply_with_selection(tx, &before, Selection::point(s));
        self.msg(format!("Sorted {} lines", b - a + 1));
    }

    fn set_option(&mut self, args: &str) {
        if args.is_empty() {
            let e = &self.config.editor;
            self.msg(format!(
                "tabstop={} expandtab={} autoindent={} number={:?} scrolloff={} clipboard_unnamed={} mode={}",
                e.tab_width,
                e.expand_tab,
                e.auto_indent,
                e.line_numbers,
                e.scrolloff,
                e.clipboard_unnamed,
                self.mode.label().to_lowercase()
            ));
            return;
        }
        for opt in args.split_whitespace() {
            let (key, val) = match opt.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (opt, None),
            };
            let num = val.and_then(|v| v.parse::<usize>().ok());
            let e = &mut self.config.editor;
            let ln = e.line_numbers;
            let (abs, rel) = match ln {
                LineNumbers::Off => (false, false),
                LineNumbers::Absolute => (true, false),
                LineNumbers::Relative => (false, true),
                LineNumbers::Hybrid => (true, true),
            };
            let combine = |abs: bool, rel: bool| match (abs, rel) {
                (false, false) => LineNumbers::Off,
                (true, false) => LineNumbers::Absolute,
                (false, true) => LineNumbers::Relative,
                (true, true) => LineNumbers::Hybrid,
            };
            match key {
                "number" | "nu" => e.line_numbers = combine(true, rel),
                "nonumber" | "nonu" => e.line_numbers = combine(false, rel),
                "relativenumber" | "rnu" => e.line_numbers = combine(abs, true),
                "norelativenumber" | "nornu" => e.line_numbers = combine(abs, false),
                "tabstop" | "ts" | "shiftwidth" | "sw" | "softtabstop" | "sts" => match num {
                    Some(n) if n > 0 && n <= 16 => e.tab_width = n,
                    _ => {
                        self.err(format!("E521: Number required after =: {opt}"));
                        return;
                    }
                },
                "expandtab" | "et" => e.expand_tab = true,
                "noexpandtab" | "noet" => e.expand_tab = false,
                "autoindent" | "ai" => e.auto_indent = true,
                "noautoindent" | "noai" => e.auto_indent = false,
                "cursorline" | "cul" => e.cursorline = true,
                "nocursorline" | "nocul" => e.cursorline = false,
                "wrap" => e.wrap = true,
                "nowrap" => e.wrap = false,
                "scrolloff" | "so" => e.scrolloff = num.unwrap_or(0),
                "autocomplete" => e.autocomplete = true,
                "noautocomplete" => e.autocomplete = false,
                "clipboard" => {
                    e.clipboard_unnamed = val.is_some_and(|v| v.contains("unnamed"));
                    self.registers.sync_unnamed = self.config.editor.clipboard_unnamed;
                }
                _ => {
                    self.err(format!("E518: Unknown option: {key}"));
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("%s/a/b/", 3, 9, None), (Some((0, 9)), "s/a/b/"));
        assert_eq!(parse_range("12", 3, 99, None), (Some((11, 11)), ""));
        assert_eq!(parse_range(".,.+2d", 3, 99, None), (Some((3, 5)), "d"));
        assert_eq!(parse_range("'<,'>s", 0, 99, Some((4, 7))), (Some((4, 7)), "s"));
        assert_eq!(parse_range("$", 3, 9, None), (Some((9, 9)), ""));
        assert_eq!(parse_range("w", 3, 9, None), (None, "w"));
    }

    #[test]
    fn replacement_conversion() {
        assert_eq!(convert_replacement(r"\1-&"), "${1}-${0}");
        assert_eq!(convert_replacement("a$b"), "a$$b");
    }

    #[test]
    fn completion() {
        assert!(complete("vs").contains(&"vsplit".to_string()));
        assert!(complete("'<,'>so").contains(&"'<,'>sort".to_string()));
        assert!(complete("w foo").is_empty());
    }
}
