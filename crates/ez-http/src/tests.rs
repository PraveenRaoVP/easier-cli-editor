use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use super::*;
use crate::util;

// ---------------------------------------------------------------- helpers

fn resolve_text(text: &str, index: usize, env: &Environment) -> Result<ResolvedRequest, HttpError> {
    resolve(&parse(text), index, env, &ResponseStore::new())
}

fn body_str(r: &ResolvedRequest) -> String {
    String::from_utf8(r.body.clone()).unwrap()
}

fn json_response(body: &str) -> Response {
    Response {
        status: 200,
        reason: "OK".into(),
        http_version: "HTTP/1.1".into(),
        headers: vec![("Content-Type".into(), "application/json".into()), ("X-Token".into(), "abc123".into())],
        body: body.as_bytes().to_vec(),
        size: body.len(),
        content_type: Some("application/json".into()),
        ..Default::default()
    }
}

// ---------------------------------------------------------------- parser

#[test]
fn parses_requests_names_and_line_ranges() {
    let text = "\
### Get users
GET https://example.com/users HTTP/1.1
Accept: application/json

###
# @name create
POST https://example.com/users
Content-Type: application/json

{
  \"name\": \"ann\"
}

### third
https://example.com/plain
";
    let f = parse(text);
    assert_eq!(f.requests.len(), 3);
    let a = &f.requests[0];
    assert_eq!(a.name.as_deref(), Some("Get users"));
    assert_eq!(a.method, "GET");
    assert_eq!(a.url, "https://example.com/users");
    assert_eq!(a.http_version.as_deref(), Some("HTTP/1.1"));
    assert_eq!(a.headers, vec![("Accept".to_string(), "application/json".to_string())]);
    assert_eq!(a.body, None);
    assert_eq!(a.lines, 0..4);
    assert_eq!(a.request_line, 1);

    let b = &f.requests[1];
    assert_eq!(b.name.as_deref(), Some("create"));
    assert_eq!(b.method, "POST");
    assert_eq!(b.body.as_deref(), Some("{\n  \"name\": \"ann\"\n}"));
    assert_eq!(b.lines, 4..13);
    assert_eq!(b.request_line, 6);

    let c = &f.requests[2];
    assert_eq!(c.name.as_deref(), Some("third"));
    assert_eq!(c.method, "GET");
    assert_eq!(c.url, "https://example.com/plain");
    assert_eq!(c.lines, 13..15);

    assert_eq!(request_at_line(&f, 0).map(|(i, _)| i), Some(0));
    assert_eq!(request_at_line(&f, 3).map(|(i, _)| i), Some(0));
    assert_eq!(request_at_line(&f, 4).map(|(i, _)| i), Some(1));
    assert_eq!(request_at_line(&f, 10).map(|(i, _)| i), Some(1));
    assert_eq!(request_at_line(&f, 14).map(|(i, _)| i), Some(2));
    assert_eq!(request_at_line(&f, 99), None);
    assert_eq!(f.find("create"), Some(1));
    assert_eq!(f.requests[2].label(), "third");
}

#[test]
fn comments_continuation_custom_methods_and_directives() {
    let text = "\
// leading comment
# @no-redirect
# @timeout 2.5
# @connection-timeout 500 ms
PROPFIND https://example.com/api
    ?page=2
    &size=10
// a comment between headers
X-A: 1
# another
X-B: two words

### lower-case method
delete https://example.com/x/1
";
    let f = parse(text);
    assert_eq!(f.requests.len(), 2);
    let r = &f.requests[0];
    assert_eq!(r.method, "PROPFIND");
    assert_eq!(r.url, "https://example.com/api?page=2&size=10");
    assert_eq!(r.headers.len(), 2);
    assert_eq!(r.headers[1], ("X-B".to_string(), "two words".to_string()));
    assert!(r.settings.no_redirect);
    assert_eq!(r.settings.timeout, Some(Duration::from_millis(2500)));
    assert_eq!(r.settings.connection_timeout, Some(Duration::from_millis(500)));
    assert_eq!(f.requests[1].method, "DELETE");
}

#[test]
fn body_without_blank_line_and_handlers_are_skipped() {
    let text = "\
POST http://h/x
Content-Type: application/json
{\"a\": 1}

> {%
    client.global.set(\"t\", response.body.token);
%}
>> out.json

### next
GET http://h/y
";
    let f = parse(text);
    assert_eq!(f.requests[0].body.as_deref(), Some("{\"a\": 1}"));
    assert_eq!(f.requests[1].url, "http://h/y");
}

#[test]
fn blocks_without_request_are_ignored_and_vars_collected() {
    let text = "@host = https://example.com\n@token=abc\n\n###\n# only a comment\n\n###\nGET {{host}}/a\n";
    let f = parse(text);
    assert_eq!(f.variables.len(), 2);
    assert_eq!(f.variables[1].name, "token");
    assert_eq!(f.variables[1].value, "abc");
    assert_eq!(f.requests.len(), 1);
    assert_eq!(f.requests[0].lines, 6..8);
}

#[test]
fn json_body_line_is_not_a_header() {
    let f = parse("POST http://h\n{\"key\": \"v\"}\n");
    assert!(f.requests[0].headers.is_empty());
    assert_eq!(f.requests[0].body.as_deref(), Some("{\"key\": \"v\"}"));
}

// ---------------------------------------------------------------- variables

#[test]
fn file_variables_are_scoped_to_lines_above() {
    let text = "\
@host = https://one.example
@base = {{host}}/api

GET {{base}}/a

###
@host = https://two.example
GET {{host}}/b

###
GET {{later}}

###
@later = x
";
    let env = Environment::default();
    assert_eq!(resolve_text(text, 0, &env).unwrap().url, "https://one.example/api/a");
    assert_eq!(resolve_text(text, 1, &env).unwrap().url, "https://two.example/b");
    assert_eq!(resolve_text(text, 2, &env).unwrap_err(), HttpError::UnresolvedVariable("later".into()));
}

#[test]
fn variables_in_headers_and_body_and_env_fallback() {
    let text = "\
@id = 42
POST {{host}}/items/{{id}}
Authorization: Bearer {{token}}
{{hdr}}: yes

{\"id\": {{id}}, \"env\": \"{{ envName }}\"}
";
    let env = Environment::from_vars([
        ("host", "http://localhost:1"),
        ("token", "{{secret}}"),
        ("secret", "s3"),
        ("hdr", "X-Custom"),
        ("envName", "dev"),
    ]);
    let r = resolve_text(text, 0, &env).unwrap();
    assert_eq!(r.url, "http://localhost:1/items/42");
    assert_eq!(r.header("authorization"), Some("Bearer s3"));
    assert_eq!(r.header("X-Custom"), Some("yes"));
    assert_eq!(body_str(&r), "{\"id\": 42, \"env\": \"dev\"}");
}

#[test]
fn file_variable_can_shadow_env_of_same_name() {
    let env = Environment::from_vars([("host", "env.example")]);
    let r = resolve_text("@host = https://{{host}}\nGET {{host}}/x\n", 0, &env).unwrap();
    assert_eq!(r.url, "https://env.example/x");
}

#[test]
fn recursion_is_detected() {
    let env = Environment::from_vars([("a", "{{b}}"), ("b", "{{a}}")]);
    assert!(matches!(resolve_text("GET http://h/{{a}}", 0, &env), Err(HttpError::InvalidRequest(_))));
}

#[test]
fn system_variables() {
    let text = "\
GET http://h/x
X-Uuid: {{$uuid}}
X-Guid: {{$guid}}
X-Ts: {{$timestamp}}
X-Ts-Past: {{$timestamp -1 d}}
X-Rand: {{$randomInt 5 8}}
X-Rand2: {{$random.integer(10, 11)}}
X-Iso: {{$datetime iso8601}}
X-Rfc: {{$datetime rfc1123}}
X-Custom: {{$datetime \"YYYY-MM-DD\" 1 y}}
X-Path: {{$processEnv PATH}}
X-Indirect: {{$processEnv %envKey}}
X-Dot: {{$dotenv API_KEY}}
";
    let mut env = Environment::from_vars([("envKey", "PATH")]);
    env.dotenv.insert("API_KEY".into(), "dot-secret".into());
    let r = resolve_text(text, 0, &env).unwrap();
    let uuid = r.header("X-Uuid").unwrap();
    assert_eq!(uuid.len(), 36);
    assert_eq!(&uuid[14..15], "4");
    assert_ne!(uuid, r.header("X-Guid").unwrap());
    let ts: i64 = r.header("X-Ts").unwrap().parse().unwrap();
    let past: i64 = r.header("X-Ts-Past").unwrap().parse().unwrap();
    assert!((ts - past - 86_400).abs() <= 1);
    let rand: i64 = r.header("X-Rand").unwrap().parse().unwrap();
    assert!((5..8).contains(&rand));
    assert_eq!(r.header("X-Rand2"), Some("10"));
    assert!(r.header("X-Iso").unwrap().ends_with('Z'));
    assert!(r.header("X-Rfc").unwrap().ends_with("GMT"));
    let custom = r.header("X-Custom").unwrap();
    assert_eq!(custom.len(), 10);
    let year: i64 = custom[..4].parse().unwrap();
    assert!(year >= 2025);
    let path = std::env::var("PATH").unwrap_or_default();
    assert_eq!(r.header("X-Path"), Some(path.as_str()));
    assert_eq!(r.header("X-Indirect"), Some(path.as_str()));
    assert_eq!(r.header("X-Dot"), Some("dot-secret"));

    let err = resolve_text("GET http://h/{{$nope}}", 0, &Environment::default()).unwrap_err();
    assert_eq!(err, HttpError::UnresolvedVariable("$nope".into()));
    let err = resolve_text("GET http://h/{{$dotenv MISSING}}", 0, &Environment::default()).unwrap_err();
    assert!(matches!(err, HttpError::UnresolvedVariable(_)));
}

#[test]
fn request_chaining_from_response_store() {
    let text = "\
# @name next
GET http://h/items/{{login.response.body.$.data[0].id}}
Authorization: Bearer {{login.response.body.$.token}}
X-Echo: {{login.response.headers.x-token}}
X-Last: {{login.response.body.$.data[-1].id}}
X-Obj: {{login.response.body.$.data[0]}}
X-Quoted: {{login.response.body.$['odd key']}}
";
    let mut store = ResponseStore::new();
    store.insert("login", json_response(r#"{"token":"tok","data":[{"id":7},{"id":9}],"odd key":"v"}"#));
    let r = resolve(&parse(text), 0, &Environment::default(), &store).unwrap();
    assert_eq!(r.url, "http://h/items/7");
    assert_eq!(r.header("Authorization"), Some("Bearer tok"));
    assert_eq!(r.header("X-Echo"), Some("abc123"));
    assert_eq!(r.header("X-Last"), Some("9"));
    assert_eq!(r.header("X-Obj"), Some(r#"{"id":7}"#));
    assert_eq!(r.header("X-Quoted"), Some("v"));

    let missing = resolve(&parse("GET http://h/{{other.response.body.$.x}}"), 0, &Environment::default(), &store);
    assert!(matches!(missing, Err(HttpError::UnresolvedVariable(m)) if m.contains("run it first")));
    let bad_path = resolve(&parse("GET http://h/{{login.response.body.$.nope}}"), 0, &Environment::default(), &store);
    assert!(matches!(bad_path, Err(HttpError::UnresolvedVariable(_))));
}

#[test]
fn basic_auth_is_encoded() {
    let env = Environment::default();
    let r = resolve_text("GET http://h\nAuthorization: Basic user:pass\n", 0, &env).unwrap();
    assert_eq!(r.header("Authorization"), Some("Basic dXNlcjpwYXNz"));
    let r = resolve_text("GET http://h\nAuthorization: Basic user pass\n", 0, &env).unwrap();
    assert_eq!(r.header("Authorization"), Some("Basic dXNlcjpwYXNz"));
    let r = resolve_text("GET http://h\nAuthorization: Basic dXNlcjpwYXNz\n", 0, &env).unwrap();
    assert_eq!(r.header("Authorization"), Some("Basic dXNlcjpwYXNz"));
}

#[test]
fn bodies_from_files_and_host_header_urls() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("body.json"), "{\"raw\": \"{{notSubstituted}}\"}").unwrap();
    std::fs::write(dir.path().join("tpl.json"), "{\"id\": \"{{id}}\"}").unwrap();
    std::fs::write(dir.path().join("bin.dat"), [0u8, 159, 146, 150]).unwrap();
    let text = "\
POST http://h/a
Content-Type: application/json

< ./body.json

###
@id = 5
POST http://h/b

<@ ./tpl.json

###
POST http://h/c
Content-Type: multipart/form-data; boundary=B

--B
Content-Disposition: form-data; name=\"f\"; filename=\"bin.dat\"

< ./bin.dat
--B--

###
GET /path
Host: example.com:8080
";
    let path = dir.path().join("req.http");
    std::fs::write(&path, text).unwrap();
    let f = parse_file(&path).unwrap();
    let env = Environment::default();
    let store = ResponseStore::new();
    assert_eq!(body_str(&resolve(&f, 0, &env, &store).unwrap()), "{\"raw\": \"{{notSubstituted}}\"}");
    assert_eq!(body_str(&resolve(&f, 1, &env, &store).unwrap()), "{\"id\": \"5\"}");
    let multipart = resolve(&f, 2, &env, &store).unwrap().body;
    let mut expected = b"--B\nContent-Disposition: form-data; name=\"f\"; filename=\"bin.dat\"\n\n".to_vec();
    expected.extend_from_slice(&[0, 159, 146, 150]);
    expected.extend_from_slice(b"\n--B--");
    assert_eq!(multipart, expected);
    assert_eq!(resolve(&f, 3, &env, &store).unwrap().url, "http://example.com:8080/path");

    std::fs::remove_file(dir.path().join("body.json")).unwrap();
    assert!(matches!(resolve(&f, 0, &env, &store), Err(HttpError::Io(_))));
}

// ---------------------------------------------------------------- environments

#[test]
fn environments_merge_shared_private_and_nested_dirs() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path();
    let sub = root.join("api").join("v1");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        root.join(ENV_FILE),
        r#"{"$shared": {"version": "v1", "host": "shared-host"},
            "dev": {"host": "dev.example", "port": 8080, "auth": {"user": "ann"}},
            "prod": {"host": "prod.example"}}"#,
    )
    .unwrap();
    std::fs::write(root.join(PRIVATE_ENV_FILE), r#"{"dev": {"token": "secret"}, "$shared": {"key": "k"}}"#).unwrap();
    std::fs::write(sub.join(ENV_FILE), r#"{"dev": {"host": "nearer.dev"}, "staging": {}}"#).unwrap();
    std::fs::create_dir_all(root.join(".ez")).unwrap();
    std::fs::write(root.join(TOML_ENV_FILE), "[local]\nhost = \"localhost\"\n\n[dev]\nfromToml = true\n").unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/settings.json"),
        "{\n  // comment\n  \"rest-client.environmentVariables\": {\n    \"vscodeEnv\": {\"a\": \"b\"},\n  },\n}\n",
    )
    .unwrap();
    std::fs::write(sub.join(".env"), "API_KEY=\"from env\"\n# c\nexport OTHER=1 # trailing\n").unwrap();
    let file = sub.join("x.http");

    assert_eq!(environments(root, &file), vec!["dev", "local", "prod", "staging", "vscodeEnv"]);

    let env = load_environment(root, Some(&file), Some("dev")).unwrap();
    assert_eq!(env.name.as_deref(), Some("dev"));
    let v = |k: &str| env.variables.get(k).map(String::as_str);
    assert_eq!(v("host"), Some("nearer.dev"));
    assert_eq!(v("port"), Some("8080"));
    assert_eq!(v("auth.user"), Some("ann"));
    assert_eq!(v("token"), Some("secret"));
    assert_eq!(v("version"), Some("v1"));
    assert_eq!(v("key"), Some("k"));
    assert_eq!(v("fromToml"), Some("true"));
    assert_eq!(env.dotenv.get("API_KEY").map(String::as_str), Some("from env"));
    assert_eq!(env.dotenv.get("OTHER").map(String::as_str), Some("1"));

    // Requests at the root don't see the nested file.
    let env = load_environment(root, Some(&root.join("y.http")), Some("dev")).unwrap();
    assert_eq!(env.variables.get("host").map(String::as_str), Some("dev.example"));
    // Shared only.
    let env = load_environment(root, Some(&file), None).unwrap();
    assert_eq!(env.variables.get("host").map(String::as_str), Some("shared-host"));
    assert!(load_environment(root, Some(&file), Some("nope")).is_err());

    // Used through resolve.
    let env = load_environment(root, Some(&file), Some("prod")).unwrap();
    let r = resolve_text("GET https://{{host}}/{{version}}\n", 0, &env).unwrap();
    assert_eq!(r.url, "https://prod.example/v1");
}

#[test]
fn malformed_env_file_is_reported() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join(ENV_FILE), "{ nope").unwrap();
    let err = load_environment(ws.path(), Some(&ws.path().join("a.http")), Some("dev")).unwrap_err();
    assert!(matches!(err, HttpError::Parse(m) if m.contains(ENV_FILE)));
    assert!(environments(ws.path(), &ws.path().join("a.http")).is_empty());
}

// ---------------------------------------------------------------- utilities

#[test]
fn time_helpers() {
    assert_eq!(util::iso8601(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(util::iso8601(951_782_400_000), "2000-02-29T00:00:00.000Z");
    assert_eq!(util::rfc1123(784_111_777_000), "Sun, 06 Nov 1994 08:49:37 GMT");
    assert_eq!(util::custom_format(784_111_777_000, "YYYY-MM-DD HH:mm:ss [at] h A"), "1994-11-06 08:49:37 at 8 AM");
    assert_eq!(util::compact_timestamp(784_111_777_000), "19941106-084937");
    // 2000-01-31 + 1 month -> 2000-02-29 (clamped).
    let jan31 = util::days_from_civil(2000, 1, 31) * 86_400_000;
    assert_eq!(util::iso8601(util::apply_offset(jan31, 1, "M").unwrap()), "2000-02-29T00:00:00.000Z");
    assert_eq!(util::iso8601(util::apply_offset(jan31, -1, "y").unwrap()), "1999-01-31T00:00:00.000Z");
    assert_eq!(util::apply_offset(0, 2, "h"), Some(7_200_000));
    assert_eq!(util::apply_offset(0, 2, "fortnights"), None);
}

#[test]
fn base64_and_url_encoding() {
    assert_eq!(util::base64(b""), "");
    assert_eq!(util::base64(b"f"), "Zg==");
    assert_eq!(util::base64(b"fo"), "Zm8=");
    assert_eq!(util::base64(b"foo"), "Zm9v");
    assert_eq!(util::base64(b"user:pass"), "dXNlcjpwYXNz");
    assert_eq!(util::url_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
    assert_eq!(util::shell_quote("it's"), "'it'\\''s'");
    assert_eq!(util::shell_quote("plain"), "plain");
}

#[test]
fn pretty_json_preserves_order_and_numbers() {
    let p = pretty_json(r#"{"z":1,"a":[1,2.50,{}],"s":"x,{y}:","e":[]}"#).unwrap();
    assert_eq!(p, "{\n  \"z\": 1,\n  \"a\": [\n    1,\n    2.50,\n    {}\n  ],\n  \"s\": \"x,{y}:\",\n  \"e\": []\n}");
    assert_eq!(pretty_json("not json"), None);
    assert_eq!(pretty_json("\"q\\\"\""), Some("\"q\\\"\"".into()));
}

#[test]
fn json_path_subset() {
    let v: serde_json::Value = serde_json::from_str(r#"{"a":{"b":[{"c":1},{"c":2}]},"x y":true}"#).unwrap();
    assert_eq!(json_path(&v, "$.a.b[1].c"), Some(&serde_json::json!(2)));
    assert_eq!(json_path(&v, "a.b.0.c"), Some(&serde_json::json!(1)));
    assert_eq!(json_path(&v, "$[\"x y\"]"), Some(&serde_json::json!(true)));
    assert_eq!(json_path(&v, "*"), Some(&v));
    assert_eq!(json_path(&v, "$.a.b[5]"), None);
    assert_eq!(json_path(&v, "$.a.missing"), None);
}

#[test]
fn response_helpers() {
    let mut r = json_response(r#"{"b":1,"a":2}"#);
    assert!(r.is_json());
    assert_eq!(r.pretty(), "{\n  \"b\": 1,\n  \"a\": 2\n}");
    assert_eq!(r.extension(), "json");
    r.content_type = Some("text/plain; charset=ISO-8859-1".into());
    r.body = vec![b'c', b'a', b'f', 0xE9];
    assert_eq!(r.charset().as_deref(), Some("iso-8859-1"));
    assert_eq!(r.body_text(), "café");
    assert!(!r.is_json());
    r.content_type = Some("text/plain; charset=utf-16le".into());
    r.body = vec![b'h', 0, b'i', 0];
    assert_eq!(r.body_text(), "hi");
    r.content_type = None;
    r.body = b"[1]".to_vec();
    assert!(r.is_json());
    r.content_type = Some("text/html".into());
    r.body = b"<p>x</p>".to_vec();
    assert_eq!(r.pretty(), "<p>x</p>");
    assert_eq!(r.extension(), "html");
}

#[test]
fn save_response_writes_body_and_headers() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("responses");
    let r = json_response(r#"{"ok":true}"#);
    let p1 = save_response(&r, "get users", &out).unwrap();
    let p2 = save_response(&r, "get users", &out).unwrap();
    assert_ne!(p1, p2);
    let name = p1.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.starts_with("get_users-") && name.ends_with(".json"), "{name}");
    assert_eq!(std::fs::read_to_string(&p1).unwrap(), "{\n  \"ok\": true\n}");
    let head = std::fs::read_to_string(p1.with_extension("headers")).unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\n"));
    assert!(head.contains("X-Token: abc123"));
}

#[test]
fn collection_helpers() {
    let ws = tempfile::tempdir().unwrap();
    let col = collection_dir(ws.path());
    std::fs::create_dir_all(col.join("nested")).unwrap();
    std::fs::create_dir_all(ws.path().join("node_modules")).unwrap();
    std::fs::write(col.join("a.http"), "GET http://h").unwrap();
    std::fs::write(col.join("nested/b.rest"), "GET http://h").unwrap();
    std::fs::write(col.join("c.txt"), "").unwrap();
    std::fs::write(ws.path().join("node_modules/x.http"), "").unwrap();
    std::fs::write(ws.path().join("top.HTTP"), "").unwrap();
    let files = find_http_files(ws.path());
    let names: Vec<_> = files.iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect();
    assert_eq!(names, vec!["a.http", "b.rest", "top.HTTP"]);
    assert_eq!(responses_dir(ws.path()), ws.path().join(".ez/http/responses"));
}

// ---------------------------------------------------------------- curl

#[test]
fn shell_splitting() {
    assert_eq!(split_shell("a 'b c' \"d \\\" e\" f\\ g").unwrap(), vec!["a", "b c", "d \" e", "f g"]);
    assert_eq!(split_shell("curl \\\n  -X POST \\\r\n  url").unwrap(), vec!["curl", "-X", "POST", "url"]);
    assert_eq!(split_shell("$'a\\nb\\'c\\x41\\u00e9'").unwrap(), vec!["a\nb'cAé"]);
    assert_eq!(split_shell("'' x").unwrap(), vec!["", "x"]);
    assert_eq!(split_shell("curl ^\n -v").unwrap(), vec!["curl", "-v"]);
    assert!(split_shell("'open").is_err());
    assert!(split_shell("\"open").is_err());
}

#[test]
fn curl_simple_get() {
    let c = parse_curl("curl https://api.example.com/users?page=1").unwrap();
    assert_eq!(c.method, "GET");
    assert_eq!(c.url, "https://api.example.com/users?page=1");
    assert!(c.headers.is_empty());
    assert_eq!(c.to_http(), "GET https://api.example.com/users?page=1\n");
}

#[test]
fn curl_post_json_with_headers() {
    let cmd = r#"curl -X POST 'https://api.example.com/users' \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer abc" \
  -d '{"name":"ann","age":3}'"#;
    let http = curl_to_http(cmd).unwrap();
    assert_eq!(
        http,
        "POST https://api.example.com/users\nContent-Type: application/json\nAuthorization: Bearer abc\n\n{\n  \"name\": \"ann\",\n  \"age\": 3\n}\n"
    );
    // Round-trip through the parser.
    let f = parse(&http);
    assert_eq!(f.requests[0].method, "POST");
    assert_eq!(f.requests[0].headers.len(), 2);
}

#[test]
fn curl_data_defaults_and_joining() {
    let c =
        parse_curl("curl https://h/form -d a=1 -d b=2 --data-urlencode 'q=hello world' --data-urlencode =x&y").unwrap();
    assert_eq!(c.method, "POST");
    assert_eq!(c.body.as_deref(), Some("a=1&b=2&q=hello%20world&x%26y"));
    assert_eq!(c.headers, vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())]);
}

#[test]
fn curl_get_flag_moves_data_to_query() {
    let c = parse_curl("curl -G https://h/search?x=0 -d q=rust --data-urlencode 'tag=a b'").unwrap();
    assert_eq!(c.method, "GET");
    assert_eq!(c.url, "https://h/search?x=0&q=rust&tag=a%20b");
    assert_eq!(c.body, None);
    assert!(c.headers.is_empty());
}

#[test]
fn curl_json_flag_user_cookie_and_misc() {
    let c = parse_curl(
        "curl --json '{\"a\":1}' -u admin:s3cret -b 'sid=1; theme=dark' -A 'agent/1' -e https://ref -k -sSL \
         --compressed -m 30 --url https://h/api",
    )
    .unwrap();
    assert_eq!(c.method, "POST");
    assert_eq!(c.url, "https://h/api");
    let h = |n: &str| c.headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    assert_eq!(h("Authorization"), Some("Basic admin:s3cret"));
    assert_eq!(h("Cookie"), Some("sid=1; theme=dark"));
    assert_eq!(h("User-Agent"), Some("agent/1"));
    assert_eq!(h("Referer"), Some("https://ref"));
    assert_eq!(h("Content-Type"), Some("application/json"));
    assert_eq!(h("Accept"), Some("application/json"));
    assert_eq!(c.timeout.as_deref(), Some("30"));
    assert_eq!(c.notes.len(), 1);
    assert!(c.notes[0].contains("insecure"));
    let http = c.to_http();
    assert!(http.starts_with("# note: -k/--insecure"));
    assert!(http.contains("# @timeout 30\n"));
    // The readable Basic form is encoded on resolve.
    let r = resolve_text(&http, 0, &Environment::default()).unwrap();
    assert_eq!(r.header("Authorization"), Some(format!("Basic {}", util::base64(b"admin:s3cret")).as_str()));
    assert_eq!(r.timeout, Some(Duration::from_secs(30)));
}

#[test]
fn curl_attached_values_and_equals_form() {
    let c = parse_curl("curl -XPUT -H'X-A: 1' --header=X-B:2 --data-raw=@literal https://h/x").unwrap();
    assert_eq!(c.method, "PUT");
    assert_eq!(c.headers[0], ("X-A".to_string(), "1".to_string()));
    assert_eq!(c.headers[1], ("X-B".to_string(), "2".to_string()));
    assert_eq!(c.body.as_deref(), Some("@literal"));
}

#[test]
fn curl_files_head_and_forms() {
    let c = parse_curl("curl -X POST https://h/up --data-binary @payload.json -H 'Content-Type: application/json'")
        .unwrap();
    assert_eq!(c.body.as_deref(), Some("< payload.json"));
    assert_eq!(parse_curl("curl -I https://h").unwrap().method, "HEAD");

    let c = parse_curl("curl -F name=ann -F 'avatar=@/tmp/me.png;type=image/png' https://h/form").unwrap();
    assert_eq!(c.method, "POST");
    assert_eq!(
        c.headers,
        vec![("Content-Type".to_string(), "multipart/form-data; boundary=WebAppBoundary".to_string())]
    );
    assert_eq!(
        c.body.as_deref(),
        Some(
            "--WebAppBoundary\nContent-Disposition: form-data; name=\"name\"\n\nann\n--WebAppBoundary\n\
             Content-Disposition: form-data; name=\"avatar\"; filename=\"me.png\"\nContent-Type: image/png\n\n\
             < /tmp/me.png\n--WebAppBoundary--"
        )
    );
}

#[test]
fn curl_chrome_copy_as_curl() {
    let cmd = r#"curl 'https://www.example.com/api/graphql' \
  -H 'accept: */*' \
  -H 'accept-language: en-US,en;q=0.9' \
  -H 'content-type: application/json' \
  -b 'session=abc; other=def' \
  -H 'origin: https://www.example.com' \
  --data-raw $'{"query":"{ me { name } }","note":"it\'s"}' \
  --compressed"#;
    let c = parse_curl(cmd).unwrap();
    assert_eq!(c.method, "POST");
    assert_eq!(c.headers.len(), 5);
    assert_eq!(c.body.as_deref(), Some(r#"{"query":"{ me { name } }","note":"it's"}"#));
    assert!(c.notes.is_empty());
}

#[test]
fn curl_errors_and_scheme_default() {
    assert!(parse_curl("curl -X POST").is_err());
    assert!(parse_curl("curl -H").is_err());
    assert_eq!(parse_curl("curl localhost:8080/x").unwrap().url, "http://localhost:8080/x");
    let c = parse_curl("curl --weird-flag https://h").unwrap();
    assert!(c.notes[0].contains("--weird-flag"));
}

#[test]
fn to_curl_export() {
    let r = ResolvedRequest {
        method: "POST".into(),
        url: "https://h/x?a=1&b=2".into(),
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: br#"{"it's":1}"#.to_vec(),
        ..Default::default()
    };
    let cmd = to_curl(&r);
    assert_eq!(
        cmd,
        "curl \\\n  -X POST \\\n  'https://h/x?a=1&b=2' \\\n  -L \\\n  -H 'Content-Type: application/json' \\\n  --data-raw '{\"it'\\''s\":1}'"
    );
    // And back.
    let back = parse_curl(&cmd).unwrap();
    assert_eq!(back.method, "POST");
    assert_eq!(back.url, "https://h/x?a=1&b=2");
    assert_eq!(back.body.as_deref(), Some(r#"{"it's":1}"#));
    let get =
        ResolvedRequest { method: "GET".into(), url: "https://h".into(), no_redirect: true, ..Default::default() };
    assert_eq!(to_curl(&get), "curl \\\n  https://h");
}

// ---------------------------------------------------------------- OpenAPI / Postman

const PETSTORE_JSON: &str = r##"{
  "openapi": "3.0.0",
  "info": {"title": "Swagger Petstore", "version": "1.0.0"},
  "servers": [{"url": "https://{env}.petstore.io/v1/", "variables": {"env": {"default": "api"}}}],
  "security": [{"bearerAuth": []}],
  "paths": {
    "/pets": {
      "get": {
        "summary": "List all pets",
        "operationId": "listPets",
        "parameters": [
          {"name": "limit", "in": "query", "required": true, "schema": {"type": "integer", "example": 20}},
          {"name": "offset", "in": "query", "required": false, "schema": {"type": "integer"}},
          {"name": "X-Request-Id", "in": "header", "required": true, "schema": {"type": "string", "format": "uuid"}}
        ],
        "responses": {"200": {"description": "ok", "content": {"application/json": {"schema": {"type": "array", "items": {"$ref": "#/components/schemas/Pet"}}}}}}
      },
      "post": {
        "summary": "Create a pet",
        "operationId": "createPets",
        "requestBody": {"$ref": "#/components/requestBodies/NewPet"},
        "responses": {"201": {"description": "created"}}
      }
    },
    "/pets/{petId}": {
      "parameters": [{"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}, "example": "42"}],
      "get": {
        "operationId": "showPetById",
        "security": [{"apiKey": []}],
        "responses": {"200": {"description": "ok", "content": {"application/xml": {}}}}
      },
      "delete": {
        "deprecated": true,
        "security": [],
        "responses": {"204": {"description": "gone"}}
      }
    },
    "/upload": {
      "put": {
        "operationId": "upload",
        "security": [{"basicAuth": []}],
        "requestBody": {"content": {"multipart/form-data": {"schema": {"type": "object", "properties": {
          "file": {"type": "string", "format": "binary"}, "label": {"type": "string", "default": "x"}}}}}},
        "responses": {"200": {"description": "ok"}}
      }
    }
  },
  "components": {
    "securitySchemes": {
      "bearerAuth": {"type": "http", "scheme": "bearer"},
      "apiKey": {"type": "apiKey", "in": "header", "name": "X-API-Key"},
      "basicAuth": {"type": "http", "scheme": "basic"}
    },
    "requestBodies": {
      "NewPet": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Pet"}}}}
    },
    "schemas": {
      "Pet": {
        "type": "object",
        "required": ["id", "name"],
        "properties": {
          "id": {"type": "integer", "format": "int64", "readOnly": true},
          "name": {"type": "string", "example": "doggie"},
          "tag": {"type": "string", "enum": ["dog", "cat"]},
          "born": {"type": "string", "format": "date-time"},
          "owner": {"$ref": "#/components/schemas/Owner"},
          "photos": {"type": "array", "items": {"type": "string", "format": "uri"}},
          "meta": {"allOf": [{"type": "object", "properties": {"a": {"type": "boolean"}}}, {"properties": {"b": {"type": "number"}}}]}
        }
      },
      "Owner": {
        "type": "object",
        "properties": {
          "email": {"type": "string", "format": "email"},
          "pets": {"type": "array", "items": {"$ref": "#/components/schemas/Pet"}}
        }
      }
    }
  }
}"##;

const PETSTORE_EXPECTED: &str = r#"# Swagger Petstore 1.0.0
# Imported from OpenAPI 3
# Define these in http-client.env.json / http-client.private.env.json: apiKey, password, token, username

@baseUrl = https://api.petstore.io/v1

### listPets
# List all pets
GET {{baseUrl}}/pets?limit=20
Accept: application/json
X-Request-Id: 00000000-0000-0000-0000-000000000000
Authorization: Bearer {{token}}

### createPets
# Create a pet
POST {{baseUrl}}/pets
Authorization: Bearer {{token}}
Content-Type: application/json

{
  "name": "doggie",
  "tag": "dog",
  "born": "2024-01-01T00:00:00Z",
  "owner": {
    "email": "user@example.com",
    "pets": [
      null
    ]
  },
  "photos": [
    "https://example.com"
  ],
  "meta": {
    "a": true,
    "b": 0.0
  }
}

### showPetById
@petId = 42
GET {{baseUrl}}/pets/{{petId}}
Accept: application/xml
X-API-Key: {{apiKey}}

### DELETE /pets/{petId}
# deprecated
@petId = 42
DELETE {{baseUrl}}/pets/{{petId}}

### upload
PUT {{baseUrl}}/upload
Authorization: Basic {{username}}:{{password}}
Content-Type: multipart/form-data; boundary=WebAppBoundary

--WebAppBoundary
Content-Disposition: form-data; name="file"; filename="file"

< ./file
--WebAppBoundary
Content-Disposition: form-data; name="label"

x
--WebAppBoundary--
"#;

#[test]
fn openapi_json_import() {
    let http = openapi_to_http(PETSTORE_JSON).unwrap();
    assert_eq!(http, PETSTORE_EXPECTED);
    let f = parse(&http);
    assert_eq!(f.requests.len(), 5);
    assert_eq!(f.requests[0].name.as_deref(), Some("listPets"));
    // Path params resolve from the generated per-request variable.
    let env = Environment::from_vars([("token", "t"), ("apiKey", "k"), ("username", "u"), ("password", "p")]);
    let r = resolve(&f, 2, &env, &ResponseStore::new()).unwrap();
    assert_eq!(r.url, "https://api.petstore.io/v1/pets/42");
    assert_eq!(r.header("X-API-Key"), Some("k"));
    let r = resolve(&f, 1, &env, &ResponseStore::new()).unwrap();
    assert!(serde_json::from_slice::<serde_json::Value>(&r.body).is_ok());
}

#[test]
fn openapi_yaml_import_matches_json() {
    // Convert the JSON fixture to YAML through serde_norway to exercise the YAML path,
    // plus a hand-written YAML spec.
    let v: serde_norway::Value = serde_norway::from_str(PETSTORE_JSON).unwrap();
    let yaml = serde_norway::to_string(&v).unwrap();
    assert!(!yaml.trim_start().starts_with('{'));
    assert_eq!(openapi_to_http(&yaml).unwrap(), PETSTORE_EXPECTED);

    let spec = "\
openapi: 3.1.0
info:
  title: Mini
  version: '2'
servers:
  - url: /api
paths:
  /things/{id}:
    patch:
      operationId: patchThing
      parameters:
        - name: id
          in: path
          required: true
          schema: {type: integer}
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              properties:
                name: {type: string, example: a b}
                count: {type: [integer, 'null']}
";
    let http = openapi_to_http(spec).unwrap();
    assert_eq!(
        http,
        "# Mini 2\n# Imported from OpenAPI 3\n\n@baseUrl = http://localhost/api\n\n### patchThing\n@id = 0\n\
         PATCH {{baseUrl}}/things/{{id}}\nContent-Type: application/x-www-form-urlencoded\n\nname=a%20b&count=0\n"
    );
}

#[test]
fn swagger2_import() {
    let spec = r##"{
      "swagger": "2.0",
      "info": {"title": "Old", "version": "1"},
      "host": "old.example.com",
      "basePath": "/v2",
      "schemes": ["http"],
      "consumes": ["application/json"],
      "produces": ["application/json"],
      "securityDefinitions": {"key": {"type": "apiKey", "in": "query", "name": "api_key"}},
      "paths": {
        "/pet": {
          "post": {
            "operationId": "addPet",
            "security": [{"key": []}],
            "parameters": [{"in": "body", "name": "body", "required": true, "schema": {"$ref": "#/definitions/Pet"}}]
          }
        },
        "/pet/{id}/upload": {
          "post": {
            "operationId": "uploadFile",
            "consumes": ["multipart/form-data"],
            "parameters": [
              {"name": "id", "in": "path", "required": true, "type": "integer", "x-example": 7},
              {"name": "meta", "in": "formData", "type": "string"},
              {"name": "file", "in": "formData", "type": "file"}
            ]
          }
        }
      },
      "definitions": {"Pet": {"type": "object", "properties": {"name": {"type": "string"}, "kids": {"type": "array", "items": {"$ref": "#/definitions/Pet"}}}}}
    }"##;
    let http = openapi_to_http(spec).unwrap();
    assert!(http.contains("@baseUrl = http://old.example.com/v2\n"), "{http}");
    assert!(http.contains("POST {{baseUrl}}/pet?api_key={{key}}\nAccept: application/json\nContent-Type: application/json\n\n{\n  \"name\": \"string\",\n  \"kids\": [\n    null\n  ]\n}\n"), "{http}");
    assert!(http.contains("@id = 7\nPOST {{baseUrl}}/pet/{{id}}/upload\n"), "{http}");
    assert!(http.contains("Content-Type: multipart/form-data; boundary=WebAppBoundary"), "{http}");
    assert!(http.contains("filename=\"file\"\n\n< ./file\n"), "{http}");
}

#[test]
fn openapi_rejects_other_documents() {
    assert!(matches!(openapi_to_http("{\"hello\": 1}"), Err(HttpError::Import(_))));
    assert!(matches!(openapi_to_http("{ not: [valid"), Err(HttpError::Import(_))));
}

#[test]
fn postman_import() {
    let collection = r#"{
      "info": {"name": "Demo", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "variable": [{"key": "base", "value": "https://api.example.com"}],
      "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{token}}"}]},
      "item": [
        {"name": "Users", "item": [
          {"name": "List", "request": {"method": "GET", "header": [{"key": "Accept", "value": "application/json"}, {"key": "X-Off", "value": "1", "disabled": true}], "url": {"raw": "{{base}}/users?page=1"}}},
          {"name": "Create", "request": {"method": "POST", "url": "{{base}}/users", "auth": {"type": "basic", "basic": [{"key": "username", "value": "u"}, {"key": "password", "value": "p"}]},
            "body": {"mode": "raw", "raw": "{\"name\":\"ann\"}", "options": {"raw": {"language": "json"}}}}}
        ]},
        {"name": "Login", "request": {"method": "POST", "url": {"protocol": "https", "host": ["auth", "example", "com"], "path": ["token"]},
          "body": {"mode": "urlencoded", "urlencoded": [{"key": "grant_type", "value": "client credentials"}, {"key": "id", "value": "{{clientId}}"}]}}}
      ]
    }"#;
    let http = postman_to_http(collection).unwrap();
    assert_eq!(
        http,
        "# Demo\n# Imported from Postman\n\n@base = https://api.example.com\n\n\
### Users / List\nGET {{base}}/users?page=1\nAccept: application/json\nAuthorization: Bearer {{token}}\n\n\
### Users / Create\nPOST {{base}}/users\nAuthorization: Basic u:p\nContent-Type: application/json\n\n{\n  \"name\": \"ann\"\n}\n\n\
### Login\nPOST https://auth.example.com/token\nAuthorization: Bearer {{token}}\nContent-Type: application/x-www-form-urlencoded\n\n\
grant_type=client%20credentials&id={{clientId}}\n"
    );
    assert_eq!(parse(&http).requests.len(), 3);
    assert!(postman_to_http("{\"a\": 1}").is_err());
}

// ---------------------------------------------------------------- live HTTP

/// A tiny HTTP/1.1 server: echoes the request as JSON, plus a few special routes.
fn start_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || handle(stream));
        }
    });
    format!("http://{addr}")
}

fn handle(mut s: TcpStream) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let Ok(n) = s.read(&mut tmp) else { return };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_string();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = serde_json::Map::new();
    let mut len = 0usize;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            if k == "content-length" {
                len = v.trim().parse().unwrap_or(0);
            }
            headers.insert(k, serde_json::Value::String(v.trim().to_string()));
        }
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let Ok(n) = s.read(&mut tmp) else { return };
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }

    let respond = |s: &mut TcpStream, status: &str, extra: &str, ct: &str, body: &[u8]| {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
            body.len()
        );
        let _ = s.write_all(head.as_bytes());
        let _ = s.write_all(body);
    };
    match path.as_str() {
        "/redirect" => respond(&mut s, "302 Found", "Location: /echo?from=redirect\r\n", "text/plain", b""),
        "/missing" => respond(&mut s, "404 Not Found", "", "application/json", br#"{"error":"nope"}"#),
        "/boom" => respond(&mut s, "500 Internal Server Error", "", "text/plain", b"boom"),
        "/slow" => {
            std::thread::sleep(Duration::from_millis(1500));
            respond(&mut s, "200 OK", "", "text/plain", b"late");
        }
        "/latin1" => respond(&mut s, "200 OK", "", "text/plain; charset=iso-8859-1", &[b'n', 0xE9]),
        "/login" => respond(
            &mut s,
            "200 OK",
            "X-Session: sess-1\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\n",
            "application/json",
            br#"{"token":"tok-123","user":{"id":5}}"#,
        ),
        _ => {
            let echo = serde_json::json!({
                "method": method,
                "path": path,
                "headers": headers,
                "body": String::from_utf8_lossy(&body),
            });
            respond(&mut s, "200 OK", "X-Echo: 1\r\n", "application/json; charset=utf-8", echo.to_string().as_bytes());
        }
    }
}

fn run(base: &str, text: &str) -> Response {
    let text = text.replace("BASE", base);
    let req = resolve_text(&text, 0, &Environment::default()).unwrap();
    execute(&req, &ExecOptions::default()).unwrap()
}

fn echo(resp: &Response) -> serde_json::Value {
    serde_json::from_slice(&resp.body).unwrap()
}

#[test]
fn live_get_and_post_json() {
    let base = start_server();
    let r = run(&base, "GET BASE/echo?x=1\nX-Hello: world\n");
    assert_eq!(r.status, 200);
    assert_eq!(r.reason, "OK");
    assert_eq!(r.http_version, "HTTP/1.1");
    assert!(r.is_json());
    assert_eq!(r.header("x-echo"), Some("1"));
    assert_eq!(r.content_type.as_deref(), Some("application/json; charset=utf-8"));
    assert_eq!(r.size, r.body.len());
    assert!(r.final_url.ends_with("/echo?x=1"));
    let e = echo(&r);
    assert_eq!(e["method"], "GET");
    assert_eq!(e["path"], "/echo?x=1");
    assert_eq!(e["headers"]["x-hello"], "world");
    assert!(r.pretty().contains("\n  \"method\": \"GET\""));

    let r = run(&base, "POST BASE/items\nContent-Type: application/json\n\n{\"a\": [1, 2]}\n");
    let e = echo(&r);
    assert_eq!(e["method"], "POST");
    assert_eq!(e["body"], "{\"a\": [1, 2]}");
    assert_eq!(e["headers"]["content-type"], "application/json");
}

#[test]
fn live_custom_method_and_error_statuses() {
    let base = start_server();
    let r = run(&base, "PURGE BASE/cache\n");
    assert_eq!(echo(&r)["method"], "PURGE");
    let r = run(&base, "PROPFIND BASE/dav\nDepth: 1\n\n<propfind/>\n");
    assert_eq!(echo(&r)["method"], "PROPFIND");
    assert_eq!(echo(&r)["body"], "<propfind/>");

    let r = run(&base, "GET BASE/missing\n");
    assert_eq!(r.status, 404);
    assert_eq!(r.reason, "Not Found");
    assert!(!r.is_success());
    assert_eq!(r.body_text(), r#"{"error":"nope"}"#);
    let r = run(&base, "DELETE BASE/boom\n");
    assert_eq!(r.status, 500);
    assert_eq!(r.body_text(), "boom");
}

#[test]
fn live_redirects() {
    let base = start_server();
    let r = run(&base, "GET BASE/redirect\n");
    assert_eq!(r.status, 200);
    assert!(r.final_url.ends_with("/echo?from=redirect"), "{}", r.final_url);
    assert_eq!(echo(&r)["path"], "/echo?from=redirect");

    let r = run(&base, "# @no-redirect\nGET BASE/redirect\n");
    assert_eq!(r.status, 302);
    assert_eq!(r.header("location"), Some("/echo?from=redirect"));

    let req = resolve_text(&format!("GET {base}/redirect"), 0, &Environment::default()).unwrap();
    let opts = ExecOptions { follow_redirects: false, ..Default::default() };
    assert_eq!(execute(&req, &opts).unwrap().status, 302);
}

#[test]
fn live_timeout_and_cancel() {
    let base = start_server();
    let req = resolve_text(&format!("# @timeout 300 ms\nGET {base}/slow"), 0, &Environment::default()).unwrap();
    assert_eq!(execute(&req, &ExecOptions::default()).unwrap_err(), HttpError::Timeout);

    let req = resolve_text(&format!("GET {base}/slow"), 0, &Environment::default()).unwrap();
    let opts = ExecOptions { timeout: Some(Duration::from_millis(300)), ..Default::default() };
    assert_eq!(execute(&req, &opts).unwrap_err(), HttpError::Timeout);

    // Cancel before start.
    let opts = ExecOptions::default();
    opts.cancel.cancel();
    assert_eq!(execute(&req, &opts).unwrap_err(), HttpError::Cancelled);

    // Spawned request: poll, then cancel releases the caller immediately.
    let running = spawn(req.clone(), ExecOptions::default());
    assert!(running.try_result().is_none());
    running.cancel();
    assert!(running.is_cancelled());
    assert_eq!(running.try_result().unwrap().unwrap_err(), HttpError::Cancelled);

    // Spawned request that completes.
    let ok = resolve_text(&format!("GET {base}/echo"), 0, &Environment::default()).unwrap();
    let running = spawn(ok, ExecOptions::default());
    assert_eq!(running.wait().unwrap().status, 200);
}

#[test]
fn live_transport_errors() {
    // Bind then drop to get a port nothing listens on.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let req = resolve_text(&format!("GET http://127.0.0.1:{port}/"), 0, &Environment::default()).unwrap();
    assert!(matches!(execute(&req, &ExecOptions::default()), Err(HttpError::Transport(_))));
    let bad = ResolvedRequest { method: "GET".into(), url: "ftp://x/y".into(), ..Default::default() };
    assert!(matches!(execute(&bad, &ExecOptions::default()), Err(HttpError::InvalidRequest(_))));
}

#[test]
fn live_charset_and_repeated_headers() {
    let base = start_server();
    let r = run(&base, "GET BASE/latin1\n");
    assert_eq!(r.body_text(), "né");
    let r = run(&base, "GET BASE/login\n");
    let cookies: Vec<_> = r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")).collect();
    assert_eq!(cookies.len(), 2);
}

#[test]
fn live_chained_requests_end_to_end() {
    let base = start_server();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(ENV_FILE), format!(r#"{{"local": {{"base": "{base}"}}}}"#)).unwrap();
    let text = "\
### login
POST {{base}}/login
Content-Type: application/json

{\"user\": \"{{$dotenv USER_NAME}}\"}

### me
# @name me
GET {{base}}/echo/users/{{login.response.body.$.user.id}}
Authorization: Bearer {{login.response.body.$.token}}
X-Session: {{login.response.headers.X-Session}}
";
    std::fs::write(dir.path().join(".env"), "USER_NAME=ann\n").unwrap();
    let path = dir.path().join("api.http");
    std::fs::write(&path, text).unwrap();
    let file = parse_file(&path).unwrap();
    assert_eq!(environments(dir.path(), &path), vec!["local"]);
    let env = load_environment(dir.path(), Some(&path), Some("local")).unwrap();
    let mut store = ResponseStore::new();

    // Running `me` first fails: no login response yet.
    let (me_idx, _) = file.request_at_line(8).unwrap();
    assert!(resolve(&file, me_idx, &env, &store).is_err());

    let (login_idx, login) = file.request_at_line(2).unwrap();
    let req = resolve(&file, login_idx, &env, &store).unwrap();
    assert_eq!(body_str(&req), "{\"user\": \"ann\"}");
    let resp = execute(&req, &ExecOptions::default()).unwrap();
    store.insert(login.name.clone().unwrap(), resp);

    let req = resolve(&file, me_idx, &env, &store).unwrap();
    let resp = execute(&req, &ExecOptions::default()).unwrap();
    let e = echo(&resp);
    assert_eq!(e["path"], "/echo/users/5");
    assert_eq!(e["headers"]["authorization"], "Bearer tok-123");
    assert_eq!(e["headers"]["x-session"], "sess-1");

    let saved = save_response(&resp, "me", &responses_dir(dir.path())).unwrap();
    assert!(saved.starts_with(dir.path().join(".ez/http/responses")));
}
