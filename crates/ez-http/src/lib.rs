//! API client backend for ez.
//!
//! Requests live in plain-text `.http` / `.rest` files (the format used by the VS Code REST
//! Client and the JetBrains HTTP Client) inside the project and are edited like any other file.
//! A *collection* is one such file or a folder of them (by convention `<workspace>/.ez/http/`).
//!
//! The pipeline is:
//!
//! 1. [`parse`] the text into an [`HttpFile`] (requests with their line ranges, file variables);
//! 2. pick a request ([`request_at_line`]), load an [`Environment`] ([`load_environment`]);
//! 3. [`resolve`] it into a concrete [`ResolvedRequest`] (variables, system variables, chained
//!    responses from a [`ResponseStore`], `< file` bodies);
//! 4. [`execute`] it (blocking) or [`spawn`] it on a worker thread, getting a [`Response`].
//!
//! Importers turn cURL command lines ([`curl_to_http`]), OpenAPI 3 / Swagger 2 documents
//! ([`openapi_to_http`]) and Postman v2.1 collections ([`postman_to_http`]) into `.http` text;
//! [`to_curl`] goes the other way.
//!
//! This is a service crate: it knows nothing about the editor UI.

mod client;
mod curl;
mod env;
mod error;
mod json;
mod openapi;
mod parse;
mod postman;
mod resolve;
mod response;
mod util;

pub use client::{CancelToken, ExecOptions, RunningRequest, execute, spawn};
pub use curl::{CurlImport, curl_to_http, parse_curl, split_shell, to_curl};
pub use env::{
    ENV_FILE, Environment, PRIVATE_ENV_FILE, TOML_ENV_FILE, environment_files, environments, load_dotenv,
    load_environment,
};
pub use error::HttpError;
pub use json::{json_path, pretty_json};
pub use openapi::openapi_to_http;
pub use parse::{FileVariable, HttpFile, HttpRequest, RequestSettings, parse, parse_file, request_at_line};
pub use postman::postman_to_http;
pub use resolve::{ResolvedRequest, ResponseStore, resolve};
pub use response::{Response, save_response};

use std::path::{Path, PathBuf};

/// Default collection folder inside a workspace: `<workspace>/.ez/http`.
pub fn collection_dir(workspace: &Path) -> PathBuf {
    workspace.join(".ez").join("http")
}

/// Default folder for saved responses: `<workspace>/.ez/http/responses`.
pub fn responses_dir(workspace: &Path) -> PathBuf {
    collection_dir(workspace).join("responses")
}

/// Whether `path` looks like a request file (`*.http` or `*.rest`).
pub fn is_http_file(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()), Some(e) if e.eq_ignore_ascii_case("http") || e.eq_ignore_ascii_case("rest"))
}

/// All `*.http` / `*.rest` files under `dir` (recursively), sorted. Skips hidden directories
/// other than `.ez`, and the usual build/dependency folders (`target`, `node_modules`).
pub fn find_http_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
        if depth > 16 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if (name.starts_with('.') && name != ".ez") || name == "target" || name == "node_modules" {
                    continue;
                }
                walk(&path, out, depth + 1);
            } else if ft.is_file() && is_http_file(&path) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    if dir.is_file() {
        if is_http_file(dir) {
            out.push(dir.to_path_buf());
        }
        return out;
    }
    walk(dir, &mut out, 0);
    out.sort();
    out
}

#[cfg(test)]
mod tests;
