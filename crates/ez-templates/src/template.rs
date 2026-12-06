//! Manifest parsing, answers, and planning.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use globset::{Glob, GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use regex::Regex;
use serde::Deserialize;

use crate::render::{self, Delimiters, Vars};
use crate::{BUILTIN_VARIABLES, TemplateInfo, TemplateSource};

mod embedded {
    pub(crate) struct EmbeddedFile {
        pub path: &'static str,
        pub data: &'static [u8],
        pub executable: bool,
    }
    pub(crate) struct EmbeddedTemplate {
        pub id: &'static str,
        pub files: &'static [EmbeddedFile],
    }
    include!(concat!(env!("OUT_DIR"), "/builtin.rs"));
}

/// Answers to a template's variables, by variable name. Bools are `"true"` / `"false"`.
pub type Answers = BTreeMap<String, String>;

const MANIFEST: &str = "template.toml";
const FILES_DIR: &str = "files";
/// Suffix stripped from file names, so a template can ship e.g. `Cargo.toml.tmpl` without cargo
/// or other tools treating it as a real file.
const TMPL_SUFFIX: &str = ".tmpl";

const BINARY_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "ico", "webp", "bmp", "tiff", "avif", "jar", "war", "class", "zip", "gz", "tgz", "xz",
    "bz2", "7z", "zst", "woff", "woff2", "ttf", "otf", "eot", "pdf", "so", "dll", "dylib", "exe", "o", "a", "wasm",
    "mp3", "mp4", "ogg", "wav", "webm", "sqlite", "db",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default = "yes")]
    git_init: bool,
    /// Delimiters as `"OPEN CLOSE"`, e.g. `"[[ ]]"`.
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default, rename = "variable")]
    variables: Vec<VarSpec>,
    #[serde(default, rename = "when")]
    when: Vec<WhenSpec>,
    #[serde(default)]
    post_create: Vec<StepSpec>,
    #[serde(default)]
    executable: Vec<String>,
    #[serde(default)]
    verbatim: Vec<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VarSpec {
    name: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    default: Option<toml::Value>,
    #[serde(default)]
    choices: Vec<String>,
    #[serde(default, alias = "validation")]
    validate: Option<String>,
    #[serde(default)]
    help: Option<String>,
    #[serde(default)]
    optional: bool,
    #[serde(default, rename = "when", alias = "if")]
    ask_if: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WhenSpec {
    path_glob: String,
    #[serde(alias = "if")]
    condition: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StepSpec {
    description: String,
    command: String,
    #[serde(default, alias = "if", rename = "when")]
    condition: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    String,
    Bool,
    Choice,
}

/// A variable the wizard asks for.
#[derive(Debug, Clone)]
pub struct Variable {
    pub name: String,
    /// Prompt text; the name when the manifest gives none.
    pub prompt: String,
    pub kind: VarKind,
    /// Raw default; may contain placeholders referencing earlier variables. Bools are
    /// `"true"`/`"false"`. Use [`Template::resolve_defaults`] for the rendered value.
    pub default: Option<String>,
    pub choices: Vec<String>,
    /// Regex the whole value must match (strings only).
    pub validate: Option<String>,
    pub help: Option<String>,
    /// Strings: whether an empty value is accepted.
    pub optional: bool,
    /// Condition under which the variable is asked, e.g. `language == "cpp"`.
    pub ask_if: Option<String>,
    regex: Option<Regex>,
}

impl Variable {
    /// Whether the wizard should ask for this variable given the (resolved) answers so far.
    pub fn applies(&self, answers: &Answers) -> bool {
        match &self.ask_if {
            None => true,
            Some(c) => render::eval_condition(c, &with_builtins(answers)).unwrap_or(true),
        }
    }
}

/// A shell command to offer after generation (e.g. `npm install`), variables substituted. Run it
/// in the generated project directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostCreateStep {
    pub description: String,
    pub command: String,
}

#[derive(Debug, Clone)]
struct SourceFile {
    /// Path below `files/`, `/`-separated.
    path: String,
    data: Cow<'static, [u8]>,
    executable: bool,
}

/// A loaded template.
#[derive(Debug, Clone)]
pub struct Template {
    info: TemplateInfo,
    vars: Vec<Variable>,
    delims: Delimiters,
    git_init: bool,
    when: Vec<(GlobMatcher, String)>,
    steps: Vec<StepSpec>,
    executable: GlobSet,
    verbatim: GlobSet,
    files: Vec<SourceFile>,
}

/// One file the plan will create.
#[derive(Debug, Clone)]
pub struct PlannedFile {
    /// Path relative to the destination.
    pub rel_path: PathBuf,
    /// `dest.join(rel_path)`.
    pub path: PathBuf,
    pub contents: Vec<u8>,
    pub executable: bool,
    /// Copied verbatim (binary or listed in `verbatim`).
    pub verbatim: bool,
    /// Something already exists at `path`.
    pub conflict: bool,
}

/// Everything [`crate::generate`] will do, computed without touching the disk.
#[derive(Debug, Clone)]
pub struct Plan {
    pub template_id: String,
    pub dest: PathBuf,
    pub answers: Answers,
    pub files: Vec<PlannedFile>,
    pub post_create: Vec<PostCreateStep>,
    pub git_init: bool,
    /// The destination exists and contains something.
    pub dest_not_empty: bool,
}

impl Plan {
    pub fn conflicts(&self) -> impl Iterator<Item = &PlannedFile> {
        self.files.iter().filter(|f| f.conflict)
    }
}

pub(crate) fn builtin_ids() -> impl Iterator<Item = &'static str> {
    embedded::BUILTIN.iter().map(|t| t.id)
}

/// Subdirectories of `dir` that contain a `template.toml`, sorted.
pub(crate) fn template_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join(MANIFEST).is_file()).collect();
    v.sort();
    v
}

fn source_for(dir: &Path, user: bool) -> TemplateSource {
    if user { TemplateSource::User(dir.to_path_buf()) } else { TemplateSource::Workspace(dir.to_path_buf()) }
}

fn dir_id(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(crate) fn read_info(dir: &Path, user: bool) -> Result<TemplateInfo> {
    let text = fs::read_to_string(dir.join(MANIFEST)).with_context(|| format!("reading {MANIFEST}"))?;
    let m = parse_manifest(&text)?;
    Ok(info_of(&m, dir_id(dir), source_for(dir, user)))
}

fn parse_manifest(text: &str) -> Result<Manifest> {
    toml::from_str(text).map_err(|e| anyhow!("invalid {MANIFEST}: {e}"))
}

fn info_of(m: &Manifest, fallback_id: String, source: TemplateSource) -> TemplateInfo {
    TemplateInfo {
        id: m.id.clone().unwrap_or(fallback_id),
        name: m.name.clone(),
        description: m.description.clone(),
        language: m.language.clone(),
        category: m.category.clone(),
        tags: m.tags.clone(),
        source,
    }
}

fn glob(pattern: &str) -> Result<Glob> {
    GlobBuilder::new(pattern).literal_separator(true).build().with_context(|| format!("invalid glob {pattern:?}"))
}

fn glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(glob(p)?);
    }
    Ok(b.build()?)
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn normalize_bool(v: &str) -> Option<&'static str> {
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "y" | "on" | "1" => Some("true"),
        "false" | "no" | "n" | "off" | "0" | "" => Some("false"),
        _ => None,
    }
}

fn current_year() -> i64 {
    let secs =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    // Howard Hinnant's civil_from_days.
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(month <= 2)
}

fn with_builtins(answers: &Answers) -> Vars {
    let mut v = answers.clone();
    v.entry("year".into()).or_insert_with(|| current_year().to_string());
    v
}

/// Check that a template-relative path stays inside the destination.
fn safe_rel_path(p: &str) -> Result<PathBuf> {
    if p.is_empty() {
        bail!("empty path");
    }
    if p.starts_with('/') || p.contains('\\') || p.contains('\0') {
        bail!("path {p:?} must be relative and use '/'");
    }
    let mut out = PathBuf::new();
    for comp in p.split('/') {
        if comp.is_empty() || comp == "." || comp == ".." || comp.contains(':') && cfg!(windows) {
            bail!("path {p:?} has an empty, '.' or '..' component");
        }
        out.push(comp);
    }
    Ok(out)
}

fn is_binary(path: &str, data: &[u8]) -> bool {
    let ext = path.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase());
    if ext.is_some_and(|e| BINARY_EXTENSIONS.contains(&e.as_str())) {
        return true;
    }
    data[..data.len().min(8000)].contains(&0) || std::str::from_utf8(data).is_err()
}

impl Template {
    pub(crate) fn builtin(id: &str) -> Result<Template> {
        let t = embedded::BUILTIN.iter().find(|t| t.id == id).ok_or_else(|| anyhow!("unknown template {id:?}"))?;
        let manifest = t
            .files
            .iter()
            .find(|f| f.path == MANIFEST)
            .ok_or_else(|| anyhow!("built-in template {id} has no {MANIFEST}"))?;
        let text = std::str::from_utf8(manifest.data)?;
        let prefix = format!("{FILES_DIR}/");
        let files = t
            .files
            .iter()
            .filter_map(|f| {
                f.path.strip_prefix(&prefix).map(|p| SourceFile {
                    path: p.to_string(),
                    data: Cow::Borrowed(f.data),
                    executable: f.executable,
                })
            })
            .collect();
        Template::build(parse_manifest(text)?, id.to_string(), TemplateSource::Builtin, files)
            .with_context(|| format!("built-in template {id}"))
    }

    /// Load a template from a directory holding `template.toml` and `files/`.
    pub fn load_dir(dir: &Path) -> Result<Template> {
        Template::from_dir(dir, true)
    }

    pub(crate) fn from_dir(dir: &Path, user: bool) -> Result<Template> {
        let ctx = || format!("template {}", dir.display());
        let text =
            fs::read_to_string(dir.join(MANIFEST)).with_context(|| format!("reading {MANIFEST}")).with_context(ctx)?;
        let m = parse_manifest(&text).with_context(ctx)?;
        let mut files = Vec::new();
        let root = dir.join(FILES_DIR);
        if root.is_dir() {
            read_tree(&root, &root, &mut files).with_context(ctx)?;
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Template::build(m, dir_id(dir), source_for(dir, user), files).with_context(ctx)
    }

    fn build(m: Manifest, fallback_id: String, source: TemplateSource, files: Vec<SourceFile>) -> Result<Template> {
        let info = info_of(&m, fallback_id, source);
        if info.id.is_empty() || info.id.contains(['/', '\\']) || info.id.starts_with('.') {
            bail!("invalid template id {:?}", info.id);
        }
        let delims = match &m.placeholder {
            None => Delimiters::default(),
            Some(p) => {
                let parts: Vec<&str> = p.split_whitespace().collect();
                match parts.as_slice() {
                    [open, close] => Delimiters { open: open.to_string(), close: close.to_string() },
                    _ => bail!("placeholder must be \"OPEN CLOSE\", e.g. \"[[ ]]\", got {p:?}"),
                }
            }
        };
        let mut seen = HashSet::new();
        let mut vars = Vec::new();
        for v in m.variables {
            if !is_ident(&v.name) {
                bail!("variable name {:?} is not an identifier", v.name);
            }
            if BUILTIN_VARIABLES.contains(&v.name.as_str()) {
                bail!("variable {:?} is built in and cannot be redeclared", v.name);
            }
            if !seen.insert(v.name.clone()) {
                bail!("variable {:?} declared twice", v.name);
            }
            let kind = match v.kind.as_deref().unwrap_or(if v.choices.is_empty() { "string" } else { "choice" }) {
                "string" => VarKind::String,
                "bool" => VarKind::Bool,
                "choice" => VarKind::Choice,
                k => bail!("variable {:?}: unknown kind {k:?} (expected string, bool or choice)", v.name),
            };
            let default = match v.default {
                None => None,
                Some(toml::Value::String(s)) => Some(s),
                Some(toml::Value::Boolean(b)) => Some(b.to_string()),
                Some(toml::Value::Integer(i)) => Some(i.to_string()),
                Some(toml::Value::Float(f)) => Some(f.to_string()),
                Some(other) => bail!("variable {:?}: unsupported default {other}", v.name),
            };
            match kind {
                VarKind::Choice if v.choices.is_empty() => bail!("variable {:?}: choice needs choices", v.name),
                VarKind::Choice => {
                    if let Some(d) = &default
                        && !d.contains(delims.open.as_str())
                        && !v.choices.contains(d)
                    {
                        bail!("variable {:?}: default {d:?} is not one of the choices", v.name);
                    }
                }
                VarKind::Bool => {
                    if let Some(d) = &default
                        && normalize_bool(d).is_none()
                    {
                        bail!("variable {:?}: default {d:?} is not a bool", v.name);
                    }
                }
                VarKind::String => {}
            }
            let regex = match &v.validate {
                None => None,
                Some(r) => Some(
                    Regex::new(&format!("^(?:{r})$"))
                        .with_context(|| format!("variable {:?}: invalid validation regex", v.name))?,
                ),
            };
            vars.push(Variable {
                prompt: v.prompt.unwrap_or_else(|| v.name.clone()),
                name: v.name,
                kind,
                default,
                choices: v.choices,
                validate: v.validate,
                help: v.help,
                optional: v.optional,
                ask_if: v.ask_if,
                regex,
            });
        }
        let mut when = Vec::new();
        for w in m.when {
            when.push((glob(&w.path_glob)?.compile_matcher(), w.condition));
        }
        for f in &files {
            safe_rel_path(&f.path).with_context(|| format!("file {:?}", f.path))?;
        }
        Ok(Template {
            info,
            vars,
            delims,
            git_init: m.git_init,
            when,
            steps: m.post_create,
            executable: glob_set(&m.executable)?,
            verbatim: glob_set(&m.verbatim)?,
            files,
        })
    }

    pub fn info(&self) -> &TemplateInfo {
        &self.info
    }

    pub fn id(&self) -> &str {
        &self.info.id
    }

    pub fn variables(&self) -> &[Variable] {
        &self.vars
    }

    pub fn delimiters(&self) -> &Delimiters {
        &self.delims
    }

    /// Whether generation runs `git init` (manifest `git_init`, default true).
    pub fn git_init(&self) -> bool {
        self.git_init
    }

    /// Complete answers: every declared variable, in order. A variable present in `answers` keeps
    /// its value (bools normalized from yes/no/on/off/1/0); a missing one gets its default
    /// rendered against the variables before it, or `""` / `"false"` / the first choice.
    pub fn resolve_defaults(&self, answers: &Answers) -> Result<Answers> {
        let mut out = Answers::new();
        for v in &self.vars {
            let value = match answers.get(&v.name) {
                Some(a) => a.clone(),
                None => match &v.default {
                    Some(d) => render::render(d, &with_builtins(&out), &self.delims)
                        .with_context(|| format!("default of variable {:?}", v.name))?,
                    None => match v.kind {
                        VarKind::String => String::new(),
                        VarKind::Bool => "false".into(),
                        VarKind::Choice => v.choices[0].clone(),
                    },
                },
            };
            let value = match v.kind {
                VarKind::Bool => normalize_bool(&value).map(str::to_string).unwrap_or(value),
                _ => value,
            };
            out.insert(v.name.clone(), value);
        }
        Ok(out)
    }

    /// Validate answers (after [`Self::resolve_defaults`]). Variables whose `when` condition is
    /// false are not checked. Errors are `(variable, message)`.
    pub fn validate(&self, answers: &Answers) -> Result<(), Vec<(String, String)>> {
        let resolved = self.resolve_defaults(answers).map_err(|e| vec![(String::new(), format!("{e:#}"))])?;
        let mut errors = Vec::new();
        for v in &self.vars {
            if !v.applies(&resolved) {
                continue;
            }
            let value = &resolved[&v.name];
            match v.kind {
                VarKind::Bool if value != "true" && value != "false" => {
                    errors.push((v.name.clone(), format!("{value:?} is not yes/no")));
                }
                VarKind::Choice if !v.choices.contains(value) => {
                    errors.push((v.name.clone(), format!("must be one of: {}", v.choices.join(", "))));
                }
                VarKind::String if value.trim().is_empty() && !v.optional => {
                    errors.push((v.name.clone(), "must not be empty".into()));
                }
                VarKind::String if value.contains(['\n', '\r']) => {
                    errors.push((v.name.clone(), "must be a single line".into()));
                }
                VarKind::String if !value.is_empty() && v.regex.as_ref().is_some_and(|r| !r.is_match(value)) => {
                    let msg = match &v.help {
                        Some(h) => format!("invalid value {value:?}: {h}"),
                        None => format!("invalid value {value:?} (must match {})", v.validate.as_deref().unwrap_or("")),
                    };
                    errors.push((v.name.clone(), msg));
                }
                _ => {}
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(errors) }
    }

    /// Render the template for `answers` into an in-memory plan for `dest`. Fails on invalid
    /// answers, template errors (unknown variables, bad conditions) and unsafe paths.
    pub fn plan(&self, answers: &Answers, dest: &Path) -> Result<Plan> {
        if let Err(errs) = self.validate(answers) {
            let list: Vec<String> =
                errs.iter().map(|(v, m)| if v.is_empty() { m.clone() } else { format!("{v}: {m}") }).collect();
            bail!("invalid answers: {}", list.join("; "));
        }
        let answers = self.resolve_defaults(answers)?;
        let ctx = with_builtins(&answers);
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        for f in &self.files {
            if !self.included(&f.path, &ctx)? {
                continue;
            }
            let src_path = f.path.strip_suffix(TMPL_SUFFIX).filter(|p| !p.ends_with('/')).unwrap_or(&f.path);
            let rendered =
                render::render(src_path, &ctx, &self.delims).with_context(|| format!("path {:?}", f.path))?;
            let rel = safe_rel_path(&rendered).with_context(|| format!("file {:?}", f.path))?;
            if !seen.insert(rel.clone()) {
                bail!("two template files render to {}", rel.display());
            }
            let verbatim = is_binary(&f.path, &f.data) || self.verbatim.is_match(&f.path);
            let contents = if verbatim {
                f.data.to_vec()
            } else {
                let text = std::str::from_utf8(&f.data).expect("checked by is_binary");
                render::render(text, &ctx, &self.delims).with_context(|| format!("file {:?}", f.path))?.into_bytes()
            };
            let executable = f.executable || self.executable.is_match(&f.path) || contents.starts_with(b"#!");
            let path = dest.join(&rel);
            let conflict = fs::symlink_metadata(&path).is_ok();
            files.push(PlannedFile { rel_path: rel, path, contents, executable, verbatim, conflict });
        }
        let mut post_create = Vec::new();
        for s in &self.steps {
            if let Some(c) = &s.condition
                && !render::eval_condition(c, &ctx).with_context(|| format!("post_create {:?}", s.description))?
            {
                continue;
            }
            let command = render::render(&s.command, &ctx, &self.delims)
                .with_context(|| format!("post_create {:?}", s.description))?;
            let description = render::render(&s.description, &ctx, &self.delims)?;
            post_create.push(PostCreateStep { description, command });
        }
        let dest_not_empty = fs::read_dir(dest).is_ok_and(|mut rd| rd.next().is_some());
        Ok(Plan {
            template_id: self.info.id.clone(),
            dest: dest.to_path_buf(),
            answers,
            files,
            post_create,
            git_init: self.git_init,
            dest_not_empty,
        })
    }

    /// Whether every `[[when]]` rule matching the file (or one of its parent directories)
    /// holds.
    fn included(&self, path: &str, ctx: &Vars) -> Result<bool> {
        for (matcher, cond) in &self.when {
            let mut matched = matcher.is_match(path);
            let mut p = path;
            while !matched && let Some((parent, _)) = p.rsplit_once('/') {
                matched = matcher.is_match(parent);
                p = parent;
            }
            if matched && !render::eval_condition(cond, ctx).with_context(|| format!("[[when]] for {path:?}"))? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn read_tree(root: &Path, dir: &Path, out: &mut Vec<SourceFile>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            read_tree(root, &path, out)?;
            continue;
        }
        // Symlinks: follow to regular files only (never into directories, to avoid loops).
        let meta = fs::metadata(&path).with_context(|| format!("reading {}", path.display()))?;
        if !meta.is_file() {
            continue;
        }
        let rel = path.strip_prefix(root).expect("below root");
        let mut parts = Vec::new();
        for c in rel.components() {
            parts.push(c.as_os_str().to_str().ok_or_else(|| anyhow!("non-UTF-8 file name {}", path.display()))?);
        }
        out.push(SourceFile {
            path: parts.join("/"),
            data: Cow::Owned(fs::read(&path).with_context(|| format!("reading {}", path.display()))?),
            executable: is_executable(&meta),
        });
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}
