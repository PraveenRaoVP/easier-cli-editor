//! Postman collection v2.0/v2.1 import into `.http` text.

use serde_norway::Value;

use crate::HttpError;
use crate::json::pretty_json;
use crate::util::url_encode;

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn enabled(v: &Value) -> bool {
    v.get("disabled").and_then(Value::as_bool) != Some(true)
}

/// Convert a Postman collection (v2.0 / v2.1 JSON) into a `.http` file. Folders become name
/// prefixes (`Folder / Request`), collection variables become `@var = value`, and bearer/basic/
/// API-key auth (request, folder or collection level) becomes headers. Postman already uses
/// `{{var}}`, so references carry over. Pre-request and test scripts are dropped.
pub fn postman_to_http(collection: &str) -> Result<String, HttpError> {
    let root: Value =
        serde_norway::from_str(collection).map_err(|e| HttpError::Import(format!("invalid JSON: {e}")))?;
    if root.get("item").is_none() {
        return Err(HttpError::Import("not a Postman collection (no `item` array)".into()));
    }
    let mut out = String::new();
    if let Some(name) = root.get("info").and_then(|i| s(i, "name")) {
        out.push_str(&format!("# {name}\n# Imported from Postman\n\n"));
    }
    let mut vars = false;
    for v in root.get("variable").and_then(Value::as_sequence).into_iter().flatten() {
        if let Some(k) = s(v, "key")
            && enabled(v)
        {
            out.push_str(&format!("@{k} = {}\n", v.get("value").map(text).unwrap_or_default()));
            vars = true;
        }
    }
    if vars {
        out.push('\n');
    }
    walk(&root, "", root.get("auth"), &mut out);
    Ok(out.trim_end().to_string() + "\n")
}

fn walk(node: &Value, prefix: &str, auth: Option<&Value>, out: &mut String) {
    for item in node.get("item").and_then(Value::as_sequence).into_iter().flatten() {
        let name = s(item, "name").unwrap_or("request");
        let full = if prefix.is_empty() { name.to_string() } else { format!("{prefix} / {name}") };
        let auth = item.get("auth").or(auth);
        if item.get("item").is_some() {
            walk(item, &full, auth, out);
        } else if let Some(req) = item.get("request") {
            request(&full, req, auth, out);
        }
    }
}

fn request(name: &str, req: &Value, inherited_auth: Option<&Value>, out: &mut String) {
    out.push_str(&format!("### {name}\n"));
    if let Value::String(url) = req {
        out.push_str(&format!("GET {url}\n\n"));
        return;
    }
    if let Some(desc) = s(req, "description").and_then(|d| d.lines().next()).filter(|d| !d.trim().is_empty()) {
        out.push_str(&format!("# {}\n", desc.trim()));
    }
    let method = s(req, "method").unwrap_or("GET").to_ascii_uppercase();
    let url = match req.get("url") {
        Some(Value::String(u)) => u.clone(),
        Some(u) => s(u, "raw").map(str::to_string).unwrap_or_else(|| url_from_parts(u)),
        None => String::new(),
    };
    out.push_str(&format!("{method} {url}\n"));
    let mut headers: Vec<(String, String)> = Vec::new();
    for h in req.get("header").and_then(Value::as_sequence).into_iter().flatten() {
        if let Some(k) = s(h, "key")
            && enabled(h)
        {
            headers.push((k.to_string(), h.get("value").map(text).unwrap_or_default()));
        }
    }
    let has = |headers: &[(String, String)], n: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
    if let Some(auth) = req.get("auth").or(inherited_auth)
        && !has(&headers, "authorization")
    {
        let field = |kind: &str, key: &str| -> String {
            auth.get(kind)
                .and_then(Value::as_sequence)
                .into_iter()
                .flatten()
                .find(|e| s(e, "key") == Some(key))
                .and_then(|e| e.get("value"))
                .map(text)
                .unwrap_or_default()
        };
        match s(auth, "type") {
            Some("bearer") => headers.push(("Authorization".into(), format!("Bearer {}", field("bearer", "token")))),
            Some("basic") => headers.push((
                "Authorization".into(),
                format!("Basic {}:{}", field("basic", "username"), field("basic", "password")),
            )),
            Some("apikey") if field("apikey", "in") != "query" => {
                let key = field("apikey", "key");
                headers.push((if key.is_empty() { "X-API-Key".into() } else { key }, field("apikey", "value")));
            }
            _ => {}
        }
    }

    let mut body = None;
    if let Some(b) = req.get("body") {
        match s(b, "mode") {
            Some("raw") => {
                let raw = s(b, "raw").unwrap_or("").to_string();
                let lang = b.get("options").and_then(|o| o.get("raw")).and_then(|r| s(r, "language"));
                if lang == Some("json") || pretty_json(&raw).is_some() {
                    if !has(&headers, "content-type") {
                        headers.push(("Content-Type".into(), "application/json".into()));
                    }
                    body = Some(pretty_json(&raw).unwrap_or(raw));
                } else if !raw.is_empty() {
                    body = Some(raw);
                }
            }
            Some("urlencoded") => {
                let pairs: Vec<String> = b
                    .get("urlencoded")
                    .and_then(Value::as_sequence)
                    .into_iter()
                    .flatten()
                    .filter(|p| enabled(p))
                    .map(|p| {
                        let k = s(p, "key").unwrap_or("");
                        let v = p.get("value").map(text).unwrap_or_default();
                        // Keep {{var}} references readable.
                        let enc = |x: &str| if x.contains("{{") { x.to_string() } else { url_encode(x) };
                        format!("{}={}", enc(k), enc(&v))
                    })
                    .collect();
                if !has(&headers, "content-type") {
                    headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
                }
                body = Some(pairs.join("&"));
            }
            Some("formdata") => {
                const B: &str = "WebAppBoundary";
                let mut text_body = String::new();
                for p in b.get("formdata").and_then(Value::as_sequence).into_iter().flatten().filter(|p| enabled(p)) {
                    let k = s(p, "key").unwrap_or("field");
                    text_body.push_str(&format!("--{B}\n"));
                    if s(p, "type") == Some("file") {
                        let src = p.get("src").map(text).unwrap_or_else(|| format!("./{k}"));
                        let file_name = src.rsplit('/').next().unwrap_or(&src).to_string();
                        text_body.push_str(&format!(
                            "Content-Disposition: form-data; name=\"{k}\"; filename=\"{file_name}\"\n\n< {src}\n"
                        ));
                    } else {
                        let v = p.get("value").map(text).unwrap_or_default();
                        text_body.push_str(&format!("Content-Disposition: form-data; name=\"{k}\"\n\n{v}\n"));
                    }
                }
                text_body.push_str(&format!("--{B}--"));
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                headers.push(("Content-Type".into(), format!("multipart/form-data; boundary={B}")));
                body = Some(text_body);
            }
            Some("graphql") => {
                if let Some(g) = b.get("graphql") {
                    let q = serde_json::json!({
                        "query": s(g, "query").unwrap_or(""),
                        "variables": s(g, "variables")
                            .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
                            .unwrap_or(serde_json::Value::Null),
                    });
                    if !has(&headers, "content-type") {
                        headers.push(("Content-Type".into(), "application/json".into()));
                    }
                    body = pretty_json(&q.to_string());
                }
            }
            _ => {}
        }
    }
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\n"));
    }
    if let Some(b) = body {
        out.push('\n');
        out.push_str(&b);
        out.push('\n');
    }
    out.push('\n');
}

fn url_from_parts(u: &Value) -> String {
    let protocol = s(u, "protocol").unwrap_or("https");
    let join = |key: &str, sep: &str| -> String {
        match u.get(key) {
            Some(Value::Sequence(parts)) => parts.iter().map(text).collect::<Vec<_>>().join(sep),
            Some(v) => text(v),
            None => String::new(),
        }
    };
    let mut url = format!("{protocol}://{}", join("host", "."));
    let path = join("path", "/");
    if !path.is_empty() {
        url.push('/');
        url.push_str(&path);
    }
    let query: Vec<String> = u
        .get("query")
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
        .filter(|q| enabled(q))
        .map(|q| format!("{}={}", s(q, "key").unwrap_or(""), q.get("value").map(text).unwrap_or_default()))
        .collect();
    if !query.is_empty() {
        url.push('?');
        url.push_str(&query.join("&"));
    }
    url
}
