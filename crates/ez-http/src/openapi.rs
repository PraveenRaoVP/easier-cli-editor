//! OpenAPI 3.x / Swagger 2.0 import (JSON or YAML) into `.http` text.

use std::collections::BTreeSet;

use serde_norway::Value;

use crate::HttpError;
use crate::util::url_encode;

/// Order-preserving JSON value used to render example bodies.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum J {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    /// Two-space indented JSON.
    pub(crate) fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0);
        out
    }

    fn write(&self, out: &mut String, indent: usize) {
        let pad = |out: &mut String, n: usize| out.push_str(&"  ".repeat(n));
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Num(n) => out.push_str(n),
            J::Str(s) => out.push_str(&serde_json::Value::String(s.clone()).to_string()),
            J::Arr(items) if items.is_empty() => out.push_str("[]"),
            J::Obj(items) if items.is_empty() => out.push_str("{}"),
            J::Arr(items) => {
                out.push_str("[\n");
                for (i, it) in items.iter().enumerate() {
                    pad(out, indent + 1);
                    it.write(out, indent + 1);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                pad(out, indent);
                out.push(']');
            }
            J::Obj(items) => {
                out.push_str("{\n");
                for (i, (k, v)) in items.iter().enumerate() {
                    pad(out, indent + 1);
                    out.push_str(&serde_json::Value::String(k.clone()).to_string());
                    out.push_str(": ");
                    v.write(out, indent + 1);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                pad(out, indent);
                out.push('}');
            }
        }
    }

    /// Text for a URL, header or form value.
    fn scalar_text(&self) -> String {
        match self {
            J::Str(s) => s.clone(),
            J::Num(n) => n.clone(),
            J::Bool(b) => b.to_string(),
            J::Null => String::new(),
            J::Arr(items) => items.iter().map(J::scalar_text).collect::<Vec<_>>().join(","),
            J::Obj(_) => {
                let mut s = String::new();
                self.write(&mut s, 0);
                s.split_whitespace().collect::<Vec<_>>().join(" ")
            }
        }
    }
}

fn key_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn to_j(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Number(n) => J::Num(n.to_string()),
        Value::String(s) => J::Str(s.clone()),
        Value::Sequence(items) => J::Arr(items.iter().map(to_j).collect()),
        Value::Mapping(m) => J::Obj(m.iter().map(|(k, v)| (key_text(k), to_j(v))).collect()),
        Value::Tagged(t) => to_j(&t.value),
    }
}

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

const METHODS: [&str; 8] = ["get", "put", "post", "delete", "options", "head", "patch", "trace"];

struct Importer<'a> {
    root: &'a Value,
    swagger2: bool,
    placeholders: BTreeSet<String>,
}

/// Convert an OpenAPI 3.x or Swagger 2.0 document (JSON or YAML) into a `.http` file: one
/// request per operation (`### operationId` or `### METHOD path`), `@baseUrl` from `servers[0]`
/// (or `schemes`/`host`/`basePath`), path parameters as `{{param}}` with an `@param = example`
/// definition, required query and header parameters with example values, an example body from
/// the request schema (`example`/`examples`/`default`/`enum`, else type-based; `$ref`s inside the
/// document are followed, recursion is cut), and Authorization/API-key placeholders for the
/// security schemes in force.
pub fn openapi_to_http(spec: &str) -> Result<String, HttpError> {
    let root: Value = serde_norway::from_str(spec).map_err(|e| HttpError::Import(format!("invalid JSON/YAML: {e}")))?;
    let swagger2 = s(&root, "swagger").is_some_and(|v| v.starts_with('2'));
    let is_oas3 = root.get("openapi").is_some();
    if !swagger2 && !is_oas3 {
        return Err(HttpError::Import("not an OpenAPI 3 or Swagger 2 document (no `openapi`/`swagger` key)".into()));
    }
    let mut imp = Importer { root: &root, swagger2, placeholders: BTreeSet::new() };
    let mut body = String::new();
    if let Some(Value::Mapping(paths)) = root.get("paths") {
        for (path, item) in paths {
            let path = key_text(path);
            let item = imp.deref(item);
            for (method, op) in item.as_mapping().into_iter().flatten() {
                let method = key_text(method);
                if !METHODS.contains(&method.as_str()) {
                    continue;
                }
                body.push_str(&imp.operation(&path, &method, item, op));
            }
        }
    }

    let info = root.get("info");
    let title = info.and_then(|i| s(i, "title")).unwrap_or("API");
    let version = info.and_then(|i| s(i, "version")).unwrap_or("");
    let mut out = format!("# {title} {version}\n").replace(" \n", "\n");
    out.push_str(&format!("# Imported from {}\n", if swagger2 { "Swagger 2.0" } else { "OpenAPI 3" }));
    if !imp.placeholders.is_empty() {
        let names: Vec<_> = imp.placeholders.iter().map(String::as_str).collect();
        out.push_str(&format!(
            "# Define these in http-client.env.json / http-client.private.env.json: {}\n",
            names.join(", ")
        ));
    }
    out.push_str(&format!("\n@baseUrl = {}\n\n", imp.base_url()));
    out.push_str(&body);
    Ok(out.trim_end().to_string() + "\n")
}

impl<'a> Importer<'a> {
    /// Follow `$ref` chains (`#/a/b` within this document).
    fn deref(&self, mut v: &'a Value) -> &'a Value {
        for _ in 0..32 {
            match s(v, "$ref").and_then(|r| self.lookup(r)) {
                Some(next) => v = next,
                None => break,
            }
        }
        v
    }

    fn lookup(&self, reference: &str) -> Option<&'a Value> {
        let pointer = reference.strip_prefix('#')?;
        let mut cur = self.root;
        for part in pointer.split('/').filter(|p| !p.is_empty()) {
            let part = part.replace("~1", "/").replace("~0", "~");
            let part = percent_decode(&part);
            cur = match cur {
                Value::Mapping(_) => cur.get(part.as_str())?,
                Value::Sequence(seq) => seq.get(part.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(cur)
    }

    fn base_url(&self) -> String {
        if self.swagger2 {
            let scheme = self
                .root
                .get("schemes")
                .and_then(Value::as_sequence)
                .and_then(|s| s.first())
                .and_then(Value::as_str)
                .unwrap_or("https");
            let host = s(self.root, "host").unwrap_or("localhost");
            let base = s(self.root, "basePath").unwrap_or("");
            return format!("{scheme}://{host}{}", base.trim_end_matches('/'));
        }
        let Some(server) = self.root.get("servers").and_then(Value::as_sequence).and_then(|s| s.first()) else {
            return "http://localhost".into();
        };
        let mut url = s(server, "url").unwrap_or("").to_string();
        if let Some(Value::Mapping(vars)) = server.get("variables") {
            for (name, var) in vars {
                let default = var.get("default").map(|d| to_j(d).scalar_text()).unwrap_or_default();
                url = url.replace(&format!("{{{}}}", key_text(name)), &default);
            }
        }
        if url.starts_with('/') || url.is_empty() {
            url = format!("http://localhost{url}");
        }
        url.trim_end_matches('/').to_string()
    }

    fn operation(&mut self, path: &str, method: &str, item: &'a Value, op: &'a Value) -> String {
        let op = self.deref(op);
        let upper = method.to_ascii_uppercase();
        let name = s(op, "operationId").map(str::to_string).unwrap_or_else(|| format!("{upper} {path}"));
        let mut out = format!("### {name}\n");
        if let Some(summary) = s(op, "summary").or_else(|| s(op, "description").and_then(|d| d.lines().next())) {
            let summary = summary.trim();
            if !summary.is_empty() {
                out.push_str(&format!("# {summary}\n"));
            }
        }
        if op.get("deprecated").and_then(Value::as_bool) == Some(true) {
            out.push_str("# deprecated\n");
        }

        // Parameters: path-level first, operation-level overrides by (name, in).
        let mut params: Vec<&'a Value> = Vec::new();
        for list in [item.get("parameters"), op.get("parameters")].into_iter().flatten() {
            for p in list.as_sequence().into_iter().flatten() {
                let p = self.deref(p);
                let key = (s(p, "name"), s(p, "in"));
                params.retain(|q| (s(q, "name"), s(q, "in")) != key);
                params.push(p);
            }
        }

        let mut url_path = String::new();
        let mut rest = path;
        while let Some(start) = rest.find('{') {
            let Some(end) = rest[start..].find('}') else { break };
            url_path.push_str(&rest[..start]);
            let pname = &rest[start + 1..start + end];
            url_path.push_str(&format!("{{{{{pname}}}}}"));
            let example = params
                .iter()
                .find(|p| s(p, "name") == Some(pname) && s(p, "in") == Some("path"))
                .map(|p| self.param_example(p))
                .unwrap_or_else(|| "1".into());
            out.push_str(&format!("@{pname} = {example}\n"));
            rest = &rest[start + end + 1..];
        }
        url_path.push_str(rest);

        let mut query = Vec::new();
        let mut headers: Vec<(String, String)> = Vec::new();
        for p in &params {
            let required = p.get("required").and_then(Value::as_bool) == Some(true);
            let (Some(pname), Some(loc)) = (s(p, "name"), s(p, "in")) else { continue };
            if !required {
                continue;
            }
            match loc {
                "query" => query.push(format!("{}={}", url_encode(pname), url_encode(&self.param_example(p)))),
                "header" => headers.push((pname.to_string(), self.param_example(p))),
                "cookie" => headers.push(("Cookie".into(), format!("{pname}={}", self.param_example(p)))),
                _ => {}
            }
        }

        // Security.
        let security = op.get("security").or_else(|| self.root.get("security"));
        if let Some(req) = security.and_then(Value::as_sequence).and_then(|s| s.first()).and_then(Value::as_mapping) {
            for (scheme_name, _) in req {
                let scheme_name = key_text(scheme_name);
                self.security(&scheme_name, &mut headers, &mut query);
            }
        }

        if let Some(accept) = self.accept(op) {
            headers.insert(0, ("Accept".into(), accept));
        }
        let body = self.body(op, &params);
        if let Some((ct, _)) = &body {
            headers.push(("Content-Type".into(), ct.clone()));
        }

        let mut url = format!("{{{{baseUrl}}}}{url_path}");
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query.join("&"));
        }
        out.push_str(&format!("{upper} {url}\n"));
        for (k, v) in headers {
            out.push_str(&format!("{k}: {v}\n"));
        }
        if let Some((_, b)) = body {
            out.push('\n');
            out.push_str(&b);
            out.push('\n');
        }
        out.push('\n');
        out
    }

    fn security(&mut self, scheme_name: &str, headers: &mut Vec<(String, String)>, query: &mut Vec<String>) {
        let schemes = if self.swagger2 {
            self.root.get("securityDefinitions")
        } else {
            self.root.get("components").and_then(|c| c.get("securitySchemes"))
        };
        let Some(scheme) = schemes.and_then(|s| s.get(scheme_name)).map(|s| self.deref(s)) else { return };
        let var = |name: &str| format!("{{{{{name}}}}}");
        match (s(scheme, "type").unwrap_or(""), s(scheme, "scheme").map(str::to_ascii_lowercase).as_deref()) {
            ("http", Some("basic")) | ("basic", _) => {
                self.placeholders.insert("username".into());
                self.placeholders.insert("password".into());
                headers.push(("Authorization".into(), format!("Basic {}:{}", var("username"), var("password"))));
            }
            ("http", Some(other)) if other != "bearer" => {
                self.placeholders.insert("token".into());
                let scheme_word = s(scheme, "scheme").unwrap_or(other);
                headers.push(("Authorization".into(), format!("{scheme_word} {}", var("token"))));
            }
            ("apiKey", _) => {
                let key = s(scheme, "name").unwrap_or("X-API-Key");
                let vname: String =
                    scheme_name.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect();
                self.placeholders.insert(vname.clone());
                match s(scheme, "in") {
                    Some("query") => query.push(format!("{}={}", url_encode(key), var(&vname))),
                    Some("cookie") => headers.push(("Cookie".into(), format!("{key}={}", var(&vname)))),
                    _ => headers.push((key.to_string(), var(&vname))),
                }
            }
            _ => {
                // http bearer, oauth2, openIdConnect
                self.placeholders.insert("token".into());
                headers.push(("Authorization".into(), format!("Bearer {}", var("token"))));
            }
        }
    }

    fn accept(&self, op: &'a Value) -> Option<String> {
        let pick = |types: Vec<String>| -> Option<String> {
            types.iter().find(|t| t.contains("json")).or_else(|| types.first()).cloned()
        };
        if self.swagger2 {
            let produces = op.get("produces").or_else(|| self.root.get("produces"))?;
            return pick(produces.as_sequence()?.iter().filter_map(Value::as_str).map(str::to_string).collect());
        }
        let responses = op.get("responses")?.as_mapping()?;
        let resp = responses
            .iter()
            .find(|(code, _)| key_text(code).starts_with('2'))
            .or_else(|| responses.iter().find(|(code, _)| key_text(code) == "default"))
            .map(|(_, r)| self.deref(r))?;
        pick(resp.get("content")?.as_mapping()?.keys().map(key_text).collect())
    }

    fn param_example(&self, p: &'a Value) -> String {
        if let Some(e) = p.get("example").or_else(|| p.get("x-example")) {
            return to_j(e).scalar_text();
        }
        if let Some(Value::Mapping(examples)) = p.get("examples")
            && let Some((_, ex)) = examples.iter().next()
            && let Some(v) = self.deref(ex).get("value")
        {
            return to_j(v).scalar_text();
        }
        // Swagger 2 keeps type/enum/default on the parameter itself.
        let schema = p.get("schema").unwrap_or(p);
        self.example(schema, 0, &mut Vec::new()).scalar_text()
    }

    /// `(content type, body text)` for the operation's request body.
    fn body(&self, op: &'a Value, params: &[&'a Value]) -> Option<(String, String)> {
        if self.swagger2 {
            let consumes: Vec<String> = op
                .get("consumes")
                .or_else(|| self.root.get("consumes"))
                .and_then(Value::as_sequence)
                .map(|s| s.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            if let Some(bp) = params.iter().find(|p| s(p, "in") == Some("body")) {
                let ct = consumes.iter().find(|c| c.contains("json")).or(consumes.first()).cloned();
                let ct = ct.unwrap_or_else(|| "application/json".into());
                let j = bp.get("schema").map(|sc| self.example(sc, 0, &mut Vec::new())).unwrap_or(J::Obj(vec![]));
                let text = if ct.contains("json") { j.pretty() } else { j.scalar_text() };
                return Some((ct, text));
            }
            let form: Vec<&&Value> = params.iter().filter(|p| s(p, "in") == Some("formData")).collect();
            if form.is_empty() {
                return None;
            }
            let multipart =
                consumes.iter().any(|c| c.contains("multipart")) || form.iter().any(|p| s(p, "type") == Some("file"));
            let fields: Vec<(String, J, bool)> = form
                .iter()
                .map(|p| {
                    let name = s(p, "name").unwrap_or("field").to_string();
                    let is_file = s(p, "type") == Some("file");
                    (name, self.example(p, 0, &mut Vec::new()), is_file)
                })
                .collect();
            return Some(if multipart { multipart_body(&fields) } else { urlencoded_body(&fields) });
        }

        let rb = self.deref(op.get("requestBody")?);
        let content = rb.get("content")?.as_mapping()?;
        let entries: Vec<(String, &Value)> = content.iter().map(|(k, v)| (key_text(k), v)).collect();
        let (ct, media) = entries
            .iter()
            .find(|(k, _)| k.contains("json"))
            .or_else(|| entries.iter().find(|(k, _)| k == "application/x-www-form-urlencoded"))
            .or_else(|| entries.iter().find(|(k, _)| k.starts_with("multipart/")))
            .or_else(|| entries.first())?;
        let media = self.deref(media);
        let j = if let Some(e) = media.get("example") {
            to_j(e)
        } else if let Some(v) = media
            .get("examples")
            .and_then(Value::as_mapping)
            .and_then(|m| m.iter().next())
            .and_then(|(_, ex)| self.deref(ex).get("value"))
        {
            to_j(v)
        } else {
            self.example(media.get("schema")?, 0, &mut Vec::new())
        };
        if ct.contains("json") {
            return Some((ct.clone(), j.pretty()));
        }
        let fields = || -> Vec<(String, J, bool)> {
            let schema = media.get("schema").map(|s| self.deref(s));
            match &j {
                J::Obj(items) => items
                    .iter()
                    .map(|(k, v)| {
                        let is_file = schema
                            .and_then(|s| s.get("properties"))
                            .and_then(|p| p.get(k.as_str()))
                            .map(|p| self.deref(p))
                            .is_some_and(|p| matches!(s(p, "format"), Some("binary" | "base64")));
                        (k.clone(), v.clone(), is_file)
                    })
                    .collect(),
                _ => Vec::new(),
            }
        };
        if ct == "application/x-www-form-urlencoded" {
            return Some(urlencoded_body(&fields()));
        }
        if ct.starts_with("multipart/") {
            return Some(multipart_body(&fields()));
        }
        Some((ct.clone(), j.scalar_text()))
    }

    /// Example value for a schema.
    fn example(&self, schema: &'a Value, depth: usize, stack: &mut Vec<String>) -> J {
        if depth > 12 {
            return J::Null;
        }
        if let Some(r) = s(schema, "$ref") {
            if stack.iter().any(|x| x == r) {
                return J::Null;
            }
            let Some(target) = self.lookup(r) else { return J::Null };
            stack.push(r.to_string());
            let j = self.example(target, depth + 1, stack);
            stack.pop();
            return j;
        }
        for key in ["example", "x-example", "default", "const"] {
            if let Some(e) = schema.get(key) {
                return to_j(e);
            }
        }
        if let Some(first) = schema.get("examples").and_then(Value::as_sequence).and_then(|s| s.first()) {
            return to_j(first);
        }
        if let Some(first) = schema.get("enum").and_then(Value::as_sequence).and_then(|s| s.first()) {
            return to_j(first);
        }
        if let Some(all) = schema.get("allOf").and_then(Value::as_sequence) {
            let mut merged: Vec<(String, J)> = Vec::new();
            let mut other = None;
            for sub in all {
                match self.example(sub, depth + 1, stack) {
                    J::Obj(items) => {
                        for (k, v) in items {
                            merged.retain(|(mk, _)| *mk != k);
                            merged.push((k, v));
                        }
                    }
                    j => other = other.or(Some(j)),
                }
            }
            // Sibling properties next to allOf.
            if let J::Obj(items) = self.object(schema, depth, stack) {
                merged.extend(items);
            }
            return if merged.is_empty() { other.unwrap_or(J::Obj(vec![])) } else { J::Obj(merged) };
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(first) = schema.get(key).and_then(Value::as_sequence).and_then(|s| s.first()) {
                return self.example(first, depth + 1, stack);
            }
        }
        let ty = match schema.get("type") {
            Some(Value::String(t)) => Some(t.as_str()),
            Some(Value::Sequence(ts)) => ts.iter().filter_map(Value::as_str).find(|t| *t != "null"),
            _ => None,
        };
        let ty = ty.or_else(|| {
            if schema.get("properties").is_some() {
                Some("object")
            } else if schema.get("items").is_some() {
                Some("array")
            } else {
                None
            }
        });
        match ty {
            Some("object") => self.object(schema, depth, stack),
            Some("array") => match schema.get("items") {
                Some(items) => J::Arr(vec![self.example(items, depth + 1, stack)]),
                None => J::Arr(vec![]),
            },
            Some("integer") => {
                J::Num(schema.get("minimum").map(|m| to_j(m).scalar_text()).unwrap_or_else(|| "0".into()))
            }
            Some("number") => {
                J::Num(schema.get("minimum").map(|m| to_j(m).scalar_text()).unwrap_or_else(|| "0.0".into()))
            }
            Some("boolean") => J::Bool(true),
            Some("string") => J::Str(
                match s(schema, "format") {
                    Some("date-time") => "2024-01-01T00:00:00Z",
                    Some("date") => "2024-01-01",
                    Some("time") => "00:00:00",
                    Some("email") => "user@example.com",
                    Some("uuid") => "00000000-0000-0000-0000-000000000000",
                    Some("uri" | "url") => "https://example.com",
                    Some("hostname") => "example.com",
                    Some("ipv4") => "127.0.0.1",
                    Some("ipv6") => "::1",
                    Some("password") => "password",
                    Some("binary" | "byte" | "base64") => "",
                    _ => "string",
                }
                .to_string(),
            ),
            Some("file") => J::Str(String::new()),
            _ => J::Null,
        }
    }

    fn object(&self, schema: &'a Value, depth: usize, stack: &mut Vec<String>) -> J {
        let mut items = Vec::new();
        if let Some(Value::Mapping(props)) = schema.get("properties") {
            for (k, v) in props {
                if self.deref(v).get("readOnly").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                items.push((key_text(k), self.example(v, depth + 1, stack)));
            }
        } else if let Some(ap @ Value::Mapping(_)) = schema.get("additionalProperties") {
            items.push(("key".into(), self.example(ap, depth + 1, stack)));
        }
        J::Obj(items)
    }
}

fn urlencoded_body(fields: &[(String, J, bool)]) -> (String, String) {
    let body = fields
        .iter()
        .map(|(k, v, _)| format!("{}={}", url_encode(k), url_encode(&v.scalar_text())))
        .collect::<Vec<_>>()
        .join("&");
    ("application/x-www-form-urlencoded".into(), body)
}

fn multipart_body(fields: &[(String, J, bool)]) -> (String, String) {
    const B: &str = "WebAppBoundary";
    let mut body = String::new();
    for (name, v, is_file) in fields {
        body.push_str(&format!("--{B}\n"));
        if *is_file {
            body.push_str(&format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{name}\"\n\n"));
            body.push_str(&format!("< ./{name}\n"));
        } else {
            body.push_str(&format!("Content-Disposition: form-data; name=\"{name}\"\n\n{}\n", v.scalar_text()));
        }
    }
    body.push_str(&format!("--{B}--"));
    (format!("multipart/form-data; boundary={B}"), body)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
