//! Connection definitions: `<workspace>/.ez/databases.toml` (shared, never
//! contains passwords) and `~/.config/ez/databases.toml` (personal).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

/// Database engine. Also used as the SQL dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbKind {
    Sqlite,
    #[serde(alias = "postgresql", alias = "pg")]
    Postgres,
    #[serde(alias = "mariadb")]
    MySql,
    #[serde(alias = "mongodb")]
    Mongo,
}

impl DbKind {
    pub fn label(self) -> &'static str {
        match self {
            DbKind::Sqlite => "SQLite",
            DbKind::Postgres => "PostgreSQL",
            DbKind::MySql => "MySQL",
            DbKind::Mongo => "MongoDB",
        }
    }

    pub fn default_port(self) -> Option<u16> {
        match self {
            DbKind::Sqlite => None,
            DbKind::Postgres => Some(5432),
            DbKind::MySql => Some(3306),
            DbKind::Mongo => Some(27017),
        }
    }

    /// Kind from a URL scheme (`postgres`, `postgresql`, `mysql`, `mariadb`, `sqlite`, `mongodb`, `mongodb+srv`).
    pub fn from_scheme(scheme: &str) -> Option<DbKind> {
        Some(match scheme.to_ascii_lowercase().as_str() {
            "postgres" | "postgresql" | "pg" => DbKind::Postgres,
            "mysql" | "mariadb" => DbKind::MySql,
            "sqlite" | "sqlite3" | "file" => DbKind::Sqlite,
            "mongodb" | "mongodb+srv" | "mongo" => DbKind::Mongo,
            _ => return None,
        })
    }
}

/// TLS policy, with libpq's meaning: `prefer`/`require` encrypt without
/// verifying the certificate, `verify-full` verifies it against the Mozilla roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
    #[serde(alias = "verify-ca")]
    VerifyFull,
}

impl SslMode {
    pub fn parse(s: &str) -> Option<SslMode> {
        Some(match s.to_ascii_lowercase().replace('_', "-").as_str() {
            "disable" | "disabled" | "false" | "0" | "allow" => SslMode::Disable,
            "prefer" | "preferred" => SslMode::Prefer,
            "require" | "required" | "true" | "1" => SslMode::Require,
            "verify-full" | "verify-ca" | "verify-identity" => SslMode::VerifyFull,
            _ => return None,
        })
    }
}

/// Where a connection definition came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    #[default]
    Workspace,
    User,
    /// `DATABASE_URL` (see [`from_env`]).
    Env,
}

/// How to obtain the password when the API is not given one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswordSource {
    /// `password_env = "VAR"`
    Env(String),
    /// `password_cmd = "pass show db"` (run with `sh -c`, first line of stdout)
    Command(String),
    /// Nothing configured: the URL, `PGPASSWORD`/`MYSQL_PWD`, `~/.pgpass`, or a prompt.
    Prompt,
}

/// One saved connection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConnectionConfig {
    pub name: String,
    pub kind: Option<DbKind>,
    /// Connection URL; explicit fields below override its parts.
    pub url: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub database: Option<String>,
    /// SQLite file; relative paths resolve against [`ConnectionConfig::base_dir`].
    pub path: Option<PathBuf>,
    pub sslmode: Option<SslMode>,
    pub password_env: Option<String>,
    pub password_cmd: Option<String>,
    /// The UI should refuse statements that are not read-only.
    pub read_only: bool,
    pub origin: Origin,
    /// Directory relative SQLite paths are resolved against (the workspace root).
    pub base_dir: Option<PathBuf>,
}

/// Fully resolved connection parameters.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Endpoint {
    pub kind: Option<DbKind>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// Password embedded in the URL, if any.
    pub password: Option<String>,
    pub database: Option<String>,
    /// SQLite file (or `:memory:`).
    pub path: Option<PathBuf>,
    pub sslmode: Option<SslMode>,
    /// Remaining URL query parameters.
    pub params: BTreeMap<String, String>,
    /// The original URL (MongoDB passes it to mongosh).
    pub url: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct RawConn {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<DbKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sslmode: Option<SslMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password_env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    read_only: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct DbFile {
    #[serde(default)]
    connection: Vec<RawConn>,
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b[i + 2].is_ascii_hexdigit()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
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

pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Parse a connection URL: `postgres://user:pw@host:5432/db?sslmode=require`,
/// `mysql://…`, `mongodb://…`, `sqlite:///abs/path.db`, `sqlite://rel.db`,
/// `sqlite:rel.db`, `sqlite::memory:`.
pub fn parse_url(url: &str) -> Result<Endpoint> {
    let url = url.trim();
    let (scheme, rest) = url.split_once(':').ok_or_else(|| anyhow!("not a URL: {url}"))?;
    let kind = DbKind::from_scheme(scheme).ok_or_else(|| anyhow!("unknown database URL scheme: {scheme}"))?;
    let mut ep = Endpoint { kind: Some(kind), url: Some(url.to_string()), ..Default::default() };
    let (body, query) = match rest.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (rest, None),
    };
    if let Some(q) = query {
        for pair in q.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            ep.params.insert(percent_decode(k), percent_decode(v));
        }
    }
    if kind == DbKind::Sqlite {
        let p = body.strip_prefix("//").unwrap_or(body);
        if p.is_empty() {
            bail!("sqlite URL without a path: {url}");
        }
        ep.path = Some(PathBuf::from(percent_decode(p)));
        return Ok(ep);
    }
    let body = body.strip_prefix("//").ok_or_else(|| anyhow!("expected {scheme}://…: {url}"))?;
    let (authority, path) = match body.find('/') {
        Some(i) => (&body[..i], &body[i + 1..]),
        None => (body, ""),
    };
    let hostport = match authority.rsplit_once('@') {
        Some((userinfo, hp)) => {
            let (u, p) = match userinfo.split_once(':') {
                Some((u, p)) => (u, Some(p)),
                None => (userinfo, None),
            };
            if !u.is_empty() {
                ep.user = Some(percent_decode(u));
            }
            ep.password = p.map(percent_decode);
            hp
        }
        None => authority,
    };
    if !hostport.is_empty() {
        if hostport.contains(',') {
            ep.host = Some(hostport.to_string());
        } else if let Some(v6) = hostport.strip_prefix('[') {
            let (h, after) = v6.split_once(']').ok_or_else(|| anyhow!("bad IPv6 host in {url}"))?;
            ep.host = Some(h.to_string());
            if let Some(p) = after.strip_prefix(':') {
                ep.port = Some(p.parse().with_context(|| format!("bad port in {url}"))?);
            }
        } else if let Some((h, p)) = hostport.rsplit_once(':') {
            ep.host = (!h.is_empty()).then(|| percent_decode(h));
            ep.port = Some(p.parse().with_context(|| format!("bad port in {url}"))?);
        } else {
            ep.host = Some(percent_decode(hostport));
        }
    }
    if !path.is_empty() {
        ep.database = Some(percent_decode(path));
    }
    // Well-known query parameters.
    for key in ["sslmode", "ssl-mode", "ssl_mode", "ssl", "tls"] {
        if let Some(v) = ep.params.remove(key) {
            ep.sslmode = Some(SslMode::parse(&v).ok_or_else(|| anyhow!("unknown sslmode {v:?}"))?);
        }
    }
    if kind != DbKind::Mongo {
        for key in ["host", "socket"] {
            if let Some(h) = ep.params.remove(key) {
                ep.host = Some(h);
            }
        }
        if let Some(u) = ep.params.remove("user") {
            ep.user = Some(u);
        }
        if let Some(p) = ep.params.remove("password") {
            ep.password = Some(p);
        }
        if let Some(d) = ep.params.remove("dbname") {
            ep.database = Some(d);
        }
        if let Some(p) = ep.params.remove("port") {
            ep.port = Some(p.parse().with_context(|| format!("bad port in {url}"))?);
        }
    }
    Ok(ep)
}

/// Remove the password from a URL (`scheme://user:pw@host` → `scheme://user@host`).
pub fn strip_url_password(url: &str) -> String {
    let Some(i) = url.find("://") else { return url.to_string() };
    let start = i + 3;
    let auth_end = url[start..].find(['/', '?']).map(|j| start + j).unwrap_or(url.len());
    let authority = &url[start..auth_end];
    let Some(at) = authority.rfind('@') else { return url.to_string() };
    let userinfo = &authority[..at];
    let Some(colon) = userinfo.find(':') else { return url.to_string() };
    format!("{}{}{}", &url[..start + colon], &authority[at..], &url[auth_end..])
}

impl ConnectionConfig {
    pub fn from_url(name: impl Into<String>, url: &str) -> Result<Self> {
        let ep = parse_url(url)?;
        Ok(ConnectionConfig { name: name.into(), kind: ep.kind, url: Some(url.to_string()), ..Default::default() })
    }

    /// The engine: explicit `kind`, else the URL scheme, else SQLite when `path` is set.
    pub fn db_kind(&self) -> Result<DbKind> {
        if let Some(k) = self.kind {
            return Ok(k);
        }
        if let Some(u) = &self.url {
            return parse_url(u)?.kind.ok_or_else(|| anyhow!("{}: unknown database kind", self.name));
        }
        if self.path.is_some() {
            return Ok(DbKind::Sqlite);
        }
        bail!("{}: set `kind` or `url`", self.name)
    }

    pub fn password_source(&self) -> PasswordSource {
        if let Some(v) = &self.password_env {
            PasswordSource::Env(v.clone())
        } else if let Some(c) = &self.password_cmd {
            PasswordSource::Command(c.clone())
        } else {
            PasswordSource::Prompt
        }
    }

    /// Merge the URL with the explicit fields (fields win).
    pub fn endpoint(&self) -> Result<Endpoint> {
        let mut ep = match &self.url {
            Some(u) => parse_url(u)?,
            None => Endpoint::default(),
        };
        ep.kind = Some(self.db_kind()?);
        if self.host.is_some() {
            ep.host = self.host.clone();
        }
        if self.port.is_some() {
            ep.port = self.port;
        }
        if self.user.is_some() {
            ep.user = self.user.clone();
        }
        if self.database.is_some() {
            ep.database = self.database.clone();
        }
        if self.path.is_some() {
            ep.path = self.path.clone();
        }
        if self.sslmode.is_some() {
            ep.sslmode = self.sslmode;
        }
        if let Some(p) = &ep.path
            && p.is_relative()
            && p.as_os_str() != ":memory:"
            && let Some(base) = &self.base_dir
        {
            ep.path = Some(base.join(p));
        }
        Ok(ep)
    }

    /// A short description for lists: `postgres app@localhost:5432/app_dev`.
    pub fn describe(&self) -> String {
        let Ok(ep) = self.endpoint() else { return self.name.clone() };
        let kind = ep.kind.map(|k| k.label()).unwrap_or("?");
        if let Some(p) = &ep.path {
            return format!("{kind} {}", p.display());
        }
        let mut s = format!("{kind} ");
        if let Some(u) = &ep.user {
            s.push_str(&format!("{u}@"));
        }
        s.push_str(ep.host.as_deref().unwrap_or("localhost"));
        if let Some(p) = ep.port {
            s.push_str(&format!(":{p}"));
        }
        if let Some(d) = &ep.database {
            s.push_str(&format!("/{d}"));
        }
        s
    }

    /// The password to use when the caller has none: URL password,
    /// `password_env`, `password_cmd`, then `PGPASSWORD`/`~/.pgpass` (Postgres)
    /// or `MYSQL_PWD` (MySQL). `Ok(None)` means "connect without one".
    pub fn resolve_password(&self) -> Result<Option<String>> {
        let ep = self.endpoint()?;
        if let Some(p) = ep.password.clone() {
            return Ok(Some(p));
        }
        match self.password_source() {
            PasswordSource::Env(var) => {
                return std::env::var(&var)
                    .map(Some)
                    .map_err(|_| anyhow!("environment variable {var} (password_env of {}) is not set", self.name));
            }
            PasswordSource::Command(cmd) => {
                let out = Command::new("sh")
                    .arg("-c")
                    .arg(&cmd)
                    .output()
                    .with_context(|| format!("running password_cmd of {}", self.name))?;
                if !out.status.success() {
                    bail!("password_cmd of {} failed: {}", self.name, String::from_utf8_lossy(&out.stderr).trim());
                }
                let s = String::from_utf8_lossy(&out.stdout);
                return Ok(Some(s.lines().next().unwrap_or("").to_string()));
            }
            PasswordSource::Prompt => {}
        }
        match ep.kind {
            Some(DbKind::Postgres) => {
                if let Ok(p) = std::env::var("PGPASSWORD") {
                    return Ok(Some(p));
                }
                Ok(pgpass_lookup(&ep))
            }
            Some(DbKind::MySql) => Ok(std::env::var("MYSQL_PWD").ok()),
            _ => Ok(None),
        }
    }

    fn from_raw(r: RawConn, origin: Origin, base_dir: Option<PathBuf>) -> Self {
        ConnectionConfig {
            name: r.name,
            kind: r.kind,
            url: r.url,
            host: r.host,
            port: r.port,
            user: r.user,
            database: r.database,
            path: r.path,
            sslmode: r.sslmode,
            password_env: r.password_env,
            password_cmd: r.password_cmd,
            read_only: r.read_only,
            origin,
            base_dir,
        }
    }

    fn to_raw(&self) -> RawConn {
        RawConn {
            name: self.name.clone(),
            kind: self.kind,
            url: self.url.as_deref().map(strip_url_password),
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            database: self.database.clone(),
            path: self.path.clone(),
            sslmode: self.sslmode,
            password_env: self.password_env.clone(),
            password_cmd: self.password_cmd.clone(),
            read_only: self.read_only,
        }
    }
}

/// Default Postgres user: `$PGUSER`, else the login name.
pub(crate) fn default_user() -> String {
    std::env::var("PGUSER").or_else(|_| std::env::var("USER")).unwrap_or_else(|_| "postgres".into())
}

fn pgpass_path() -> Option<PathBuf> {
    std::env::var_os("PGPASSFILE").map(PathBuf::from).or_else(|| dirs::home_dir().map(|h| h.join(".pgpass")))
}

/// Look up a password in `~/.pgpass` (or `$PGPASSFILE`) the way libpq does.
pub(crate) fn pgpass_lookup(ep: &Endpoint) -> Option<String> {
    let path = pgpass_path()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(&path).ok()?;
        if meta.permissions().mode() & 0o077 != 0 {
            return None; // libpq ignores group/world-readable files
        }
    }
    let text = fs::read_to_string(&path).ok()?;
    let host = ep.host.clone().unwrap_or_else(|| "localhost".into());
    let host = if host.starts_with('/') { "localhost".to_string() } else { host };
    let port = ep.port.unwrap_or(5432).to_string();
    let user = ep.user.clone().unwrap_or_else(default_user);
    let db = ep.database.clone().unwrap_or_else(|| user.clone());
    pgpass_match(&text, &host, &port, &db, &user)
}

pub(crate) fn pgpass_match(text: &str, host: &str, port: &str, db: &str, user: &str) -> Option<String> {
    for line in text.lines() {
        if line.trim_start().starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut fields = Vec::new();
        let mut cur = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                ':' if fields.len() < 4 => fields.push(std::mem::take(&mut cur)),
                c => cur.push(c),
            }
        }
        fields.push(cur);
        if fields.len() != 5 {
            continue;
        }
        let ok = |f: &str, v: &str| f == "*" || f == v;
        if ok(&fields[0], host) && ok(&fields[1], port) && ok(&fields[2], db) && ok(&fields[3], user) {
            return Some(fields[4].clone());
        }
    }
    None
}

/// `<root>/.ez/databases.toml`
pub fn workspace_db_path(root: &Path) -> PathBuf {
    root.join(".ez").join("databases.toml")
}

/// `~/.config/ez/databases.toml` (next to ez's `config.toml`).
pub fn user_db_path() -> Option<PathBuf> {
    ez_config::global_config_path().and_then(|p| p.parent().map(|d| d.join("databases.toml")))
}

/// Parse a databases.toml text.
pub fn parse_connections(text: &str, origin: Origin, base_dir: Option<&Path>) -> Result<Vec<ConnectionConfig>> {
    let file: DbFile = toml::from_str(text)?;
    let mut out = Vec::new();
    for r in file.connection {
        if r.name.trim().is_empty() {
            bail!("a [[connection]] has no name");
        }
        let c = ConnectionConfig::from_raw(r, origin, base_dir.map(Path::to_path_buf));
        c.db_kind()?;
        out.push(c);
    }
    Ok(out)
}

fn load_file(
    path: &Path,
    origin: Origin,
    base: Option<&Path>,
    out: &mut Vec<ConnectionConfig>,
    warn: &mut Vec<String>,
) {
    match fs::read_to_string(path) {
        Ok(text) => match parse_connections(&text, origin, base) {
            Ok(c) => out.extend(c),
            Err(e) => warn.push(format!("{}: {e}", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn.push(format!("{}: {e}", path.display())),
    }
}

/// Load user-level then workspace connections. A workspace entry replaces a
/// user entry of the same name. Problems are returned as warnings.
pub fn load_connections(workspace: Option<&Path>) -> (Vec<ConnectionConfig>, Vec<String>) {
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    if let Some(p) = user_db_path() {
        let base = workspace.map(Path::to_path_buf).or_else(|| p.parent().map(Path::to_path_buf));
        load_file(&p, Origin::User, base.as_deref(), &mut out, &mut warnings);
    }
    if let Some(root) = workspace {
        let mut ws = Vec::new();
        load_file(&workspace_db_path(root), Origin::Workspace, Some(root), &mut ws, &mut warnings);
        out.retain(|c| !ws.iter().any(|w| w.name == c.name));
        out.extend(ws);
    }
    (out, warnings)
}

/// A connection from `$DATABASE_URL`, if it is set to a supported URL.
pub fn from_env() -> Option<ConnectionConfig> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let mut c = ConnectionConfig::from_url("DATABASE_URL", &url).ok()?;
    c.origin = Origin::Env;
    c.base_dir = std::env::current_dir().ok();
    Some(c)
}

/// Render connections as databases.toml. Passwords embedded in URLs are removed.
pub fn render_connections(conns: &[ConnectionConfig]) -> Result<String> {
    let file = DbFile { connection: conns.iter().map(ConnectionConfig::to_raw).collect() };
    Ok(format!(
        "# ez database connections. Passwords are never stored here: use password_env,\n\
         # password_cmd, ~/.pgpass, or enter them when connecting.\n\n{}",
        toml::to_string_pretty(&file)?
    ))
}

/// Write connections to `path` (creating `.ez/` if needed). Passwords are removed.
pub fn save_connections(path: &Path, conns: &[ConnectionConfig]) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, render_connections(conns)?).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_postgres_urls() {
        let e = parse_url("postgres://app:s%40cret@db.local:6543/app_dev?sslmode=require&application_name=ez").unwrap();
        assert_eq!(e.kind, Some(DbKind::Postgres));
        assert_eq!(e.user.as_deref(), Some("app"));
        assert_eq!(e.password.as_deref(), Some("s@cret"));
        assert_eq!(e.host.as_deref(), Some("db.local"));
        assert_eq!(e.port, Some(6543));
        assert_eq!(e.database.as_deref(), Some("app_dev"));
        assert_eq!(e.sslmode, Some(SslMode::Require));
        assert_eq!(e.params.get("application_name").map(String::as_str), Some("ez"));

        let e = parse_url("postgresql://user@localhost/db").unwrap();
        assert_eq!((e.port, e.password.clone()), (None, None));
        let e = parse_url("postgres:///db?host=/var/run/postgresql").unwrap();
        assert_eq!(e.host.as_deref(), Some("/var/run/postgresql"));
        assert_eq!(e.database.as_deref(), Some("db"));
        let e = parse_url("postgres://[::1]:5433/x").unwrap();
        assert_eq!((e.host.as_deref(), e.port), (Some("::1"), Some(5433)));
    }

    #[test]
    fn parses_other_urls() {
        let e = parse_url("mysql://root:pw@127.0.0.1:3307/shop").unwrap();
        assert_eq!(e.kind, Some(DbKind::MySql));
        assert_eq!(e.port, Some(3307));
        assert_eq!(parse_url("mariadb://u@h/d").unwrap().kind, Some(DbKind::MySql));

        assert_eq!(parse_url("sqlite:///abs/path.db").unwrap().path, Some(PathBuf::from("/abs/path.db")));
        assert_eq!(parse_url("sqlite:relative.db").unwrap().path, Some(PathBuf::from("relative.db")));
        assert_eq!(parse_url("sqlite://relative.db").unwrap().path, Some(PathBuf::from("relative.db")));
        assert_eq!(parse_url("sqlite::memory:").unwrap().path, Some(PathBuf::from(":memory:")));
        assert_eq!(parse_url("sqlite:data.db?mode=ro").unwrap().params.get("mode").unwrap(), "ro");

        let e = parse_url("mongodb://u:p@h1:27017,h2:27018/app?replicaSet=rs0").unwrap();
        assert_eq!(e.kind, Some(DbKind::Mongo));
        assert_eq!(e.host.as_deref(), Some("h1:27017,h2:27018"));
        assert_eq!(e.database.as_deref(), Some("app"));
        assert_eq!(
            parse_url("mongodb+srv://cluster.example.net/").unwrap().host.as_deref(),
            Some("cluster.example.net")
        );

        assert!(parse_url("redis://x").is_err());
        assert!(parse_url("postgres://h:notaport/db").is_err());
    }

    #[test]
    fn strips_passwords() {
        assert_eq!(strip_url_password("postgres://u:pw@h:1/d?x=1"), "postgres://u@h:1/d?x=1");
        assert_eq!(strip_url_password("postgres://u@h/d"), "postgres://u@h/d");
        assert_eq!(strip_url_password("mysql://h/d"), "mysql://h/d");
    }

    #[test]
    fn config_file_roundtrip_without_passwords() {
        let text = r#"
[[connection]]
name = "app"
url = "postgres://app:leaked@localhost/app_dev"
password_env = "APP_PW"

[[connection]]
name = "local"
path = "data/dev.db"
read_only = true

[[connection]]
name = "shop"
kind = "mariadb"
host = "db"
user = "root"
database = "shop"
sslmode = "require"
"#;
        let root = Path::new("/ws");
        let conns = parse_connections(text, Origin::Workspace, Some(root)).unwrap();
        assert_eq!(conns.len(), 3);
        assert_eq!(conns[0].db_kind().unwrap(), DbKind::Postgres);
        assert_eq!(conns[0].password_source(), PasswordSource::Env("APP_PW".into()));
        assert_eq!(conns[1].db_kind().unwrap(), DbKind::Sqlite);
        assert!(conns[1].read_only);
        assert_eq!(conns[1].endpoint().unwrap().path, Some(PathBuf::from("/ws/data/dev.db")));
        assert_eq!(conns[2].db_kind().unwrap(), DbKind::MySql);
        assert_eq!(conns[2].endpoint().unwrap().sslmode, Some(SslMode::Require));
        assert_eq!(conns[2].describe(), "MySQL root@db/shop");

        let out = render_connections(&conns).unwrap();
        assert!(!out.contains("leaked"), "{out}");
        let back = parse_connections(&out, Origin::Workspace, Some(root)).unwrap();
        assert_eq!(back.len(), 3);
        assert_eq!(back[0].url.as_deref(), Some("postgres://app@localhost/app_dev"));
        assert!(parse_connections("[[connection]]\nname = \"x\"\n", Origin::User, None).is_err());
    }

    #[test]
    fn password_sources() {
        let mut c = ConnectionConfig::from_url("t", "postgres://u:inurl@h/d").unwrap();
        assert_eq!(c.resolve_password().unwrap().as_deref(), Some("inurl"));
        c.url = Some("mysql://u@h/d".into());
        c.kind = None;
        c.password_cmd = Some("printf 'from-cmd\\nsecond'".into());
        assert_eq!(c.resolve_password().unwrap().as_deref(), Some("from-cmd"));
        c.password_env = Some("EZ_DB_SURELY_UNSET_VAR".into());
        assert!(c.resolve_password().is_err());
        c.password_env = Some("PATH".into());
        assert!(c.resolve_password().unwrap().is_some());
    }

    #[test]
    fn pgpass_semantics() {
        let text = "# comment\nother:5432:*:*:nope\nlocalhost:5432:app:bob:pw\\:1\n*:*:*:*:fallback\n";
        assert_eq!(pgpass_match(text, "localhost", "5432", "app", "bob").as_deref(), Some("pw:1"));
        assert_eq!(pgpass_match(text, "localhost", "5432", "x", "bob").as_deref(), Some("fallback"));
        assert_eq!(pgpass_match("h:1:d:u:p", "h", "2", "d", "u"), None);
    }
}
