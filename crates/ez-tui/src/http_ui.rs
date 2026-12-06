//! API client: run the request under the cursor in a `.http` / `.rest` file,
//! show the response in a read-only split, pick environments, chain named
//! responses and import cURL commands, OpenAPI documents and Postman
//! collections. Requests stay ordinary text files in the project.

use std::path::{Path, PathBuf};

use ez_core::{Change, DocId, Document, Transaction};
use ez_http::{CancelToken, ExecOptions, HttpError, Response, ResponseStore};

use crate::app::App;
use crate::editor::{Dir, View};
use crate::ui::{Overlay, PickAction, PickItem, Picker};

#[derive(Default)]
pub struct HttpState {
    /// Selected environment (`:httpenv`).
    pub env: Option<String>,
    /// Named responses for `{{name.response.body.$.id}}` chaining.
    store: ResponseStore,
    running: Option<(CancelToken, String)>,
    response_doc: Option<DocId>,
    last: Option<(String, Response)>,
}

pub fn is_http_doc(doc: &Document) -> bool {
    doc.path().is_some_and(ez_http::is_http_file) || doc.language.as_deref() == Some("http")
}

fn size_text(n: usize) -> String {
    match n {
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => format!("{:.1} KB", n as f64 / 1024.0),
        n => format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)),
    }
}

fn summary(r: &Response) -> String {
    format!("{} {} · {} ms · {}", r.status, r.reason, r.elapsed.as_millis(), size_text(r.size))
}

impl App {
    /// The parsed file, the request index under the cursor and the file path.
    fn http_current(&mut self) -> Option<(ez_http::HttpFile, usize, Option<PathBuf>)> {
        let Some(doc) = self.editor.doc() else {
            self.err("E32: No file name (open a .http file)");
            return None;
        };
        if !is_http_doc(doc) {
            self.err("Not a request file: put requests in a .http or .rest file (:http lists them)");
            return None;
        }
        let path = doc.path().map(Path::to_path_buf);
        let mut file = ez_http::parse(&doc.text());
        file.path = path.clone();
        let line = self.editor.view().map(|v| doc.rope().char_to_line(v.sel.primary().head.min(doc.len_chars())))?;
        // Between blocks (e.g. on a `###` line after the last one) use the nearest request above.
        let idx = file
            .request_at_line(line)
            .map(|(i, _)| i)
            .or_else(|| file.requests.iter().rposition(|r| r.request_line <= line));
        match idx {
            Some(i) => Some((file, i, path)),
            None => {
                self.err("No request under the cursor");
                None
            }
        }
    }

    fn http_resolve(&mut self) -> Option<(ez_http::ResolvedRequest, String)> {
        let (file, idx, path) = self.http_current()?;
        let env = match ez_http::load_environment(&self.root, path.as_deref(), self.http.env.as_deref()) {
            Ok(e) => e,
            Err(e) => {
                self.err(format!("Environment: {e}"));
                return None;
            }
        };
        let label = file.requests[idx].label();
        match ez_http::resolve(&file, idx, &env, &self.http.store) {
            Ok(r) => Some((r, label)),
            Err(e) => {
                self.err(format!("{label}: {e}"));
                None
            }
        }
    }

    /// `:http` / `:send`: send the request under the cursor.
    pub fn http_send(&mut self) {
        if let Some((_, label)) = &self.http.running {
            return self.err(format!("Still waiting for {label} (:http cancel)"));
        }
        let Some((req, label)) = self.http_resolve() else { return };
        let defaults = ExecOptions::default();
        let cancel = CancelToken::new();
        let opts = ExecOptions {
            timeout: req.timeout.or(defaults.timeout),
            connect_timeout: req.connection_timeout.or(defaults.connect_timeout),
            follow_redirects: !req.no_redirect,
            user_agent: concat!("ez/", env!("CARGO_PKG_VERSION")).to_string(),
            cancel: cancel.clone(),
            ..defaults
        };
        self.msg(format!("{} {} …", req.method, req.url));
        self.http.running = Some((cancel, label.clone()));
        let name = req.name.clone();
        let target = format!("{} {}", req.method, req.url);
        self.events.spawn(
            move || ez_http::execute(&req, &opts),
            move |app, result| {
                app.http.running = None;
                match result {
                    Ok(resp) => {
                        app.msg(format!("{label}: {}", summary(&resp)));
                        app.show_response(&label, &target, &resp);
                        if let Some(n) = name {
                            app.http.store.insert(n, resp.clone());
                        }
                        app.http.last = Some((label, resp));
                    }
                    Err(HttpError::Cancelled) => app.msg("Request cancelled"),
                    Err(e) => app.err(format!("{label}: {e}")),
                }
            },
        );
    }

    fn show_response(&mut self, label: &str, target: &str, resp: &Response) {
        let mut text = format!("# {label}\n# {target}\n# {}\n", summary(resp));
        text.push_str(&resp.head_text());
        text.push('\n');
        text.push_str(&resp.pretty());
        let lang = match resp.extension() {
            "json" => Some("json"),
            "html" => Some("html"),
            "xml" | "svg" => Some("xml"),
            "js" => Some("javascript"),
            "css" => Some("css"),
            _ => None,
        };
        let mut doc = Document::from_str(&text);
        doc.set_path(PathBuf::from(format!("[Response] {}", resp.extension())));
        doc.readonly = true;
        doc.language = lang.map(str::to_string);
        let new_id = doc.id;
        self.editor.add_doc(doc);
        // Reuse the tab that shows the previous response.
        if let Some(old) = self.http.response_doc.take() {
            let mut reused = false;
            for pane in self.editor.panes.values_mut() {
                for v in pane.tabs.iter_mut().filter(|v| v.doc == old) {
                    *v = View::new(new_id);
                    reused = true;
                }
            }
            self.editor.docs.remove(&old);
            if reused {
                self.http.response_doc = Some(new_id);
                return;
            }
        }
        self.http.response_doc = Some(new_id);
        let origin = self.editor.focused;
        let pane = self.editor.split(Dir::Vertical);
        if let Some(p) = self.editor.panes.get_mut(&pane) {
            p.tabs = vec![View::new(new_id)];
            p.active = 0;
        }
        self.editor.focused = origin;
    }

    /// `:http [cancel|list|save|curl]`
    pub fn http_command(&mut self, args: &str) {
        match args {
            "" | "send" | "run" => {
                if self.editor.doc().is_some_and(is_http_doc) {
                    self.http_send();
                } else {
                    self.http_list();
                }
            }
            "cancel" => match self.http.running.take() {
                Some((c, label)) => {
                    c.cancel();
                    self.msg(format!("Cancelled {label}"));
                }
                None => self.msg("No request is running"),
            },
            "list" => self.http_list(),
            "curl" => self.http_copy_curl(),
            "save" => self.http_save(),
            "clear" => {
                self.http.store.clear();
                self.msg("Forgot the stored responses");
            }
            _ => self.err(format!("E475: Invalid argument: {args}")),
        }
    }

    fn http_list(&mut self) {
        let mut files = ez_http::find_http_files(&self.root);
        files.sort();
        if files.is_empty() {
            return self.err(format!(
                "No .http files in the workspace (create one, e.g. {}/api.http, or use :httpimport)",
                ez_workspace::display_path(&ez_http::collection_dir(&self.root), &self.root)
            ));
        }
        let items = files
            .iter()
            .map(|p| {
                let rel = ez_workspace::display_path(p, &self.root);
                let n = ez_http::parse_file(p).map(|f| f.requests.len()).unwrap_or(0);
                PickItem::new(&rel, &format!("{n} request(s)"), PickAction::OpenFile(p.clone()))
            })
            .collect();
        self.overlay = Overlay::Picker(Picker::new("Request files", items, true));
    }

    fn http_copy_curl(&mut self) {
        let Some((req, label)) = self.http_resolve() else { return };
        let curl = ez_http::to_curl(&req);
        self.registers.yank(Some('+'), ez_core::register::RegisterValue::new(curl, false));
        self.msg(format!("Copied {label} as a curl command"));
    }

    fn http_save(&mut self) {
        let Some((label, resp)) = &self.http.last else { return self.err("No response yet") };
        let name: String =
            label.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(40).collect();
        match ez_http::save_response(resp, &name, &ez_http::responses_dir(&self.root)) {
            Ok(path) => {
                self.msg(format!("Saved {}", ez_workspace::display_path(&path, &self.root)));
                self.open_path(&path);
            }
            Err(e) => self.err(format!("E212: Can't save the response: {e}")),
        }
    }

    /// `:httpenv [name|none]`
    pub fn http_env_command(&mut self, args: &str) {
        let file = self.editor.doc().filter(|d| is_http_doc(d)).and_then(|d| d.path().map(Path::to_path_buf));
        let file = file.unwrap_or_else(|| ez_http::collection_dir(&self.root).join("x.http"));
        match args {
            "" => {
                let names = ez_http::environments(&self.root, &file);
                if names.is_empty() {
                    return self.err(format!(
                        "No environments: add {} with {{\"dev\": {{\"host\": \"…\"}}}}",
                        ez_http::ENV_FILE
                    ));
                }
                let mut items: Vec<PickItem> = names
                    .iter()
                    .map(|n| {
                        let cur = if self.http.env.as_deref() == Some(n) { "current" } else { "" };
                        PickItem::new(n, cur, PickAction::RunCommand(format!("httpenv {n}")))
                    })
                    .collect();
                items.push(PickItem::new(
                    "none",
                    "only $shared and .env",
                    PickAction::RunCommand("httpenv none".into()),
                ));
                self.overlay = Overlay::Picker(Picker::new("HTTP environment", items, false));
            }
            "none" | "off" => {
                self.http.env = None;
                self.msg("HTTP environment: none");
            }
            name => match ez_http::load_environment(&self.root, Some(&file), Some(name)) {
                Ok(e) => {
                    self.http.env = Some(name.to_string());
                    self.msg(format!("HTTP environment: {name} ({} variables)", e.variables.len()));
                }
                Err(e) => self.err(format!("{e}")),
            },
        }
    }

    /// `:httpimport curl <command> | openapi <file> | postman <file>`
    pub fn http_import(&mut self, args: &str) {
        let (kind, rest) = args.split_once(' ').map(|(a, b)| (a, b.trim())).unwrap_or((args, ""));
        if rest.is_empty() {
            return self.err("E471: Argument required: :httpimport curl <command> | openapi <file> | postman <file>");
        }
        match kind {
            "curl" => {
                let cmd = rest.strip_prefix("curl ").map(|_| rest.to_string()).unwrap_or(format!("curl {rest}"));
                match ez_http::curl_to_http(&cmd) {
                    Ok(text) => self.http_insert_request(&text),
                    Err(e) => self.err(format!("{e}")),
                }
            }
            "openapi" | "swagger" | "postman" => {
                let src = match rest.strip_prefix("~/") {
                    Some(r) => dirs::home_dir().unwrap_or_default().join(r),
                    None => self.root.join(rest),
                };
                let input = match std::fs::read_to_string(&src) {
                    Ok(s) => s,
                    Err(e) => return self.err(format!("E484: Can't open file {}: {e}", src.display())),
                };
                let converted =
                    if kind == "postman" { ez_http::postman_to_http(&input) } else { ez_http::openapi_to_http(&input) };
                let text = match converted {
                    Ok(t) => t,
                    Err(e) => return self.err(format!("{e}")),
                };
                let dir = ez_http::collection_dir(&self.root);
                let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or("imported".into());
                let mut dest = dir.join(format!("{stem}.http"));
                let mut n = 2;
                while dest.exists() {
                    dest = dir.join(format!("{stem}-{n}.http"));
                    n += 1;
                }
                let written = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&dest, &text));
                match written {
                    Ok(()) => {
                        let count = ez_http::parse(&text).requests.len();
                        self.tree.refresh();
                        self.open_path(&dest);
                        self.msg(format!(
                            "Imported {count} request(s) into {}",
                            ez_workspace::display_path(&dest, &self.root)
                        ));
                    }
                    Err(e) => self.err(format!("E212: Can't open file for writing: {e}")),
                }
            }
            _ => self.err(format!("E475: Invalid argument: {kind} (curl, openapi or postman)")),
        }
    }

    /// Add a converted request after the one under the cursor, or to
    /// `.ez/http/imported.http` when no writable request file is focused.
    fn http_insert_request(&mut self, text: &str) {
        let here = self.editor.doc().filter(|d| is_http_doc(d) && !d.readonly).map(|d| d.id);
        let id = match here {
            Some(id) => id,
            None => {
                let path = ez_http::collection_dir(&self.root).join("imported.http");
                let _ = std::fs::create_dir_all(path.parent().unwrap_or(&self.root));
                self.open_path(&path);
                match self.editor.doc() {
                    Some(d) if d.path() == Some(path.as_path()) => d.id,
                    _ => return,
                }
            }
        };
        let doc = &self.editor.docs[&id];
        let rope = doc.rope();
        let src = doc.text();
        let file = ez_http::parse(&src);
        let line =
            self.editor.view().map(|v| rope.char_to_line(v.sel.primary().head.min(rope.len_chars()))).unwrap_or(0);
        let at_line = file.request_at_line(line).map(|(_, r)| r.lines.end).unwrap_or(ez_core::text::line_count(rope));
        let total = ez_core::text::line_count(rope);
        let (pos, insert) = if at_line >= total {
            let sep = if src.trim().is_empty() {
                ""
            } else if src.ends_with('\n') {
                "\n###\n"
            } else {
                "\n\n###\n"
            };
            (rope.len_chars(), format!("{sep}{}\n", text.trim_end()))
        } else {
            (rope.line_to_char(at_line), format!("{}\n\n###\n", text.trim_end()))
        };
        let lead = insert.len() - insert.trim_start_matches(['\n', '#']).len();
        let new_line = rope.char_to_line(pos) + insert[..lead].matches('\n').count();
        self.apply_transaction(id, Transaction::single(Change::insert(pos, insert)));
        let target = {
            let rope = self.editor.docs[&id].rope();
            rope.line_to_char(new_line.min(ez_core::text::line_count(rope) - 1))
        };
        if let Some(v) = self.editor.view_mut() {
            v.sel = ez_core::Selection::point(target);
        }
        self.ensure_visible();
        self.msg("Imported the curl command (:w to save, :http to send)");
    }
}
