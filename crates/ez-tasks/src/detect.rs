//! Project type detection and standard tasks per ecosystem.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{Ecosystem, Task, TaskGroup, TaskSource};

/// Subdirectories never scanned for nested projects.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "dist",
    "out",
    "vendor",
    "venv",
    "env",
    "__pycache__",
    "bin",
    "obj",
    "storage",
    "bootstrap",
    "public",
];

/// Ecosystems whose root build already covers sub-modules: they are not
/// re-detected in subdirectories when the root has them too.
const AGGREGATING: &[Kind] = &[Kind::Maven, Kind::Gradle, Kind::Cargo];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Maven,
    Gradle,
    Python,
    Php,
    Node,
    CMake,
    Cargo,
    Make,
    Compose,
}

/// A task as produced by a detector, with names local to its ecosystem.
struct Spec {
    name: String,
    command: String,
    group: TaskGroup,
    deps: Vec<String>,
    description: Option<String>,
}

fn spec(name: impl Into<String>, command: impl Into<String>, group: TaskGroup) -> Spec {
    Spec { name: name.into(), command: command.into(), group, deps: Vec::new(), description: None }
}

impl Spec {
    fn deps(mut self, deps: &[&str]) -> Spec {
        self.deps = deps.iter().map(|d| d.to_string()).collect();
        self
    }

    fn desc(mut self, d: impl Into<String>) -> Spec {
        self.description = Some(d.into());
        self
    }
}

struct Found {
    kind: Kind,
    name: String,
    specs: Vec<Spec>,
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// Detect project types under `root` (the root itself and immediate
/// subdirectories one level deep) and return their standard tasks.
/// Subdirectory tasks get `cwd` = that subdir and names prefixed `"<subdir>: "`.
pub fn detect(root: &Path) -> (Vec<Ecosystem>, Vec<Task>) {
    let mut ecosystems = Vec::new();
    let mut tasks = Vec::new();

    let root_found = detect_dir(root);
    let root_kinds: HashSet<Kind> = root_found.iter().map(|f| f.kind).collect();
    emit(root, None, root_found, &mut ecosystems, &mut tasks);

    let mut subdirs: Vec<(String, PathBuf)> = fs::read_dir(root)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    (!name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str())).then(|| (name, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    subdirs.sort();
    for (name, dir) in subdirs {
        let found: Vec<Found> = detect_dir(&dir)
            .into_iter()
            .filter(|f| !(AGGREGATING.contains(&f.kind) && root_kinds.contains(&f.kind)))
            .collect();
        emit(&dir, Some(&name), found, &mut ecosystems, &mut tasks);
    }
    (ecosystems, tasks)
}

/// Turn detector output into tasks: resolve name clashes inside one directory
/// (later ecosystems get `"<ecosystem>: "` prefixes), then apply the subdir prefix.
fn emit(dir: &Path, sub: Option<&str>, found: Vec<Found>, ecosystems: &mut Vec<Ecosystem>, tasks: &mut Vec<Task>) {
    let mut taken: HashSet<String> = HashSet::new();
    let prefix = |n: &str| match sub {
        Some(s) => format!("{s}: {n}"),
        None => n.to_string(),
    };
    for f in found {
        ecosystems.push(Ecosystem { name: f.name.clone(), root: dir.to_path_buf() });
        let tag = f.name.split(' ').next().unwrap_or(&f.name).to_ascii_lowercase();
        let local: HashSet<&str> = f.specs.iter().map(|s| s.name.as_str()).collect();
        let rename = |n: &str| if taken.contains(n) { format!("{tag}: {n}") } else { n.to_string() };
        let finals: Vec<String> = f.specs.iter().map(|s| rename(&s.name)).collect();
        let resolve = |d: &str| match f.specs.iter().position(|s| s.name == d) {
            Some(i) => finals[i].clone(),
            None => d.to_string(),
        };
        let mut new_tasks = Vec::new();
        for (s, final_name) in f.specs.iter().zip(&finals) {
            new_tasks.push(Task {
                name: prefix(final_name),
                command: s.command.clone(),
                cwd: sub.map(PathBuf::from),
                env: Vec::new(),
                depends_on: s
                    .deps
                    .iter()
                    .map(|d| if local.contains(d.as_str()) { prefix(&resolve(d)) } else { d.clone() })
                    .collect(),
                group: s.group,
                source: TaskSource::Detected(f.name.clone()),
                description: s.description.clone(),
            });
        }
        taken.extend(finals);
        tasks.extend(new_tasks);
    }
}

fn detect_dir(dir: &Path) -> Vec<Found> {
    let detectors: [fn(&Path) -> Option<Found>; 9] = [maven, gradle, python, php, node, cmake, cargo, make, compose];
    detectors.iter().filter_map(|d| d(dir)).collect()
}

fn script_group(name: &str) -> TaskGroup {
    let lower = name.to_ascii_lowercase();
    let base = lower.split([':', '-']).next().unwrap_or(&lower);
    match base {
        "start" | "dev" | "serve" | "server" | "run" | "watch" | "preview" => TaskGroup::Run,
        "build" | "compile" | "all" | "dist" | "package" => TaskGroup::Build,
        "test" | "tests" | "e2e" | "check" | "coverage" | "spec" => TaskGroup::Test,
        "lint" | "eslint" | "clippy" | "analyse" | "analyze" | "stan" | "phpstan" => TaskGroup::Lint,
        "format" | "fmt" | "prettier" | "pint" => TaskGroup::Format,
        "clean" | "distclean" | "clobber" => TaskGroup::Clean,
        "deploy" | "release" | "publish" => TaskGroup::Deploy,
        _ => TaskGroup::Other,
    }
}

// ---------------------------------------------------------------- Maven

fn maven(dir: &Path) -> Option<Found> {
    let pom = read(&dir.join("pom.xml"))?;
    let mvn = if dir.join("mvnw").is_file() { "./mvnw" } else { "mvn" };
    let spring = pom.contains("spring-boot");
    let mut specs = vec![
        spec("clean", format!("{mvn} clean"), TaskGroup::Clean),
        spec("build", format!("{mvn} package -DskipTests"), TaskGroup::Build),
        spec("test", format!("{mvn} test"), TaskGroup::Test),
        spec("install", format!("{mvn} install"), TaskGroup::Build).desc("Install into the local Maven repository"),
    ];
    if spring {
        specs.push(spec("run", format!("{mvn} spring-boot:run"), TaskGroup::Run));
    }
    let name = if spring { "Maven (Spring Boot)" } else { "Maven" };
    Some(Found { kind: Kind::Maven, name: name.into(), specs })
}

// ---------------------------------------------------------------- Gradle

fn gradle(dir: &Path) -> Option<Found> {
    let build = read(&dir.join("build.gradle.kts")).or_else(|| read(&dir.join("build.gradle")))?;
    let gw = if dir.join("gradlew").is_file() { "./gradlew" } else { "gradle" };
    let spring = build.contains("org.springframework.boot");
    let application = build.lines().any(|l| {
        let l = l.trim();
        l == "application"
            || l == "`application`"
            || l.contains("id 'application'")
            || l.contains("id \"application\"")
            || l.contains("id(\"application\")")
            || l.contains("plugin: 'application'")
            || l.contains("plugin: \"application\"")
    });
    let mut specs = vec![
        spec("build", format!("{gw} build -x test"), TaskGroup::Build),
        spec("test", format!("{gw} test"), TaskGroup::Test),
        spec("clean", format!("{gw} clean"), TaskGroup::Clean),
    ];
    if spring {
        specs.push(spec("run", format!("{gw} bootRun"), TaskGroup::Run));
    } else if application {
        specs.push(spec("run", format!("{gw} run"), TaskGroup::Run));
    }
    let name = if spring { "Gradle (Spring Boot)" } else { "Gradle" };
    Some(Found { kind: Kind::Gradle, name: name.into(), specs })
}

// ---------------------------------------------------------------- Python

fn requirement_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("requirements") && n.ends_with(".txt"))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Find the module defining the FastAPI app, as a dotted module path.
fn fastapi_module(dir: &Path) -> String {
    let mut candidates: Vec<PathBuf> =
        ["main.py", "app/main.py", "app.py"].iter().map(|p| dir.join(p)).filter(|p| p.is_file()).collect();
    let mut src = Vec::new();
    collect_named(&dir.join("src"), "main.py", 4, &mut src);
    src.sort();
    candidates.extend(src);
    let chosen = candidates.iter().find(|p| read(p).is_some_and(|t| t.contains("FastAPI("))).or(candidates.first());
    let Some(path) = chosen else { return "main".into() };
    let rel = path.strip_prefix(dir).unwrap_or(path).with_extension("");
    rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join(".")
}

fn collect_named(dir: &Path, name: &str, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let fname = e.file_name();
        let fname = fname.to_string_lossy();
        if p.is_dir() {
            if depth > 0 && !fname.starts_with('.') && fname != "__pycache__" {
                collect_named(&p, name, depth - 1, out);
            }
        } else if fname == name {
            out.push(p);
        }
    }
}

fn python(dir: &Path) -> Option<Found> {
    let pyproject = read(&dir.join("pyproject.toml"));
    let reqs = requirement_files(dir);
    let has_manage = dir.join("manage.py").is_file();
    if pyproject.is_none()
        && reqs.is_empty()
        && !has_manage
        && !dir.join("setup.py").is_file()
        && !dir.join("Pipfile").is_file()
    {
        return None;
    }
    let mut deps = pyproject.clone().unwrap_or_default();
    for r in &reqs {
        deps.push('\n');
        deps.push_str(&read(r).unwrap_or_default());
    }
    deps.push_str(&read(&dir.join("Pipfile")).unwrap_or_default());
    let deps = deps.to_ascii_lowercase();
    let has = |name: &str| {
        deps.match_indices(name).any(|(i, _)| {
            let before = deps[..i].chars().next_back();
            let after = deps[i + name.len()..].chars().next();
            let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
            boundary(before) && boundary(after)
        })
    };

    let (run, install) = if dir.join("uv.lock").is_file() {
        ("uv run ", "uv sync".to_string())
    } else if dir.join("poetry.lock").is_file() {
        ("poetry run ", "poetry install".to_string())
    } else if let Some(r) = reqs.iter().find(|r| r.ends_with("requirements.txt")).or(reqs.first()) {
        ("", format!("pip install -r {}", r.file_name().unwrap_or_default().to_string_lossy()))
    } else {
        ("", "pip install -e .".to_string())
    };

    let fastapi = has("fastapi");
    let django = has_manage || has("django");
    let mut specs = Vec::new();
    if fastapi {
        specs.push(spec("run", format!("{run}uvicorn {}:app --reload", fastapi_module(dir)), TaskGroup::Run));
    } else if has_manage {
        specs.push(spec("run", format!("{run}python manage.py runserver"), TaskGroup::Run));
        specs.push(spec("migrate", format!("{run}python manage.py migrate"), TaskGroup::Other));
    }
    if has("pytest") || dir.join("tests").is_dir() || dir.join("pytest.ini").is_file() {
        specs.push(spec("test", format!("{run}pytest"), TaskGroup::Test));
    } else if has_manage {
        specs.push(spec("test", format!("{run}python manage.py test"), TaskGroup::Test));
    }
    let pyproject_l = pyproject.unwrap_or_default();
    let ruff = has("ruff")
        || dir.join("ruff.toml").is_file()
        || dir.join(".ruff.toml").is_file()
        || pyproject_l.contains("[tool.ruff");
    if ruff {
        specs.push(spec("lint", format!("{run}ruff check ."), TaskGroup::Lint));
        specs.push(spec("format", format!("{run}ruff format ."), TaskGroup::Format));
    } else if has("black") || pyproject_l.contains("[tool.black") {
        specs.push(spec("format", format!("{run}black ."), TaskGroup::Format));
    }
    specs.push(spec("install", install, TaskGroup::Other).desc("Install Python dependencies"));
    let name = if fastapi {
        "Python (FastAPI)"
    } else if django {
        "Python (Django)"
    } else {
        "Python"
    };
    Some(Found { kind: Kind::Python, name: name.into(), specs })
}

// ---------------------------------------------------------------- PHP / Laravel

fn json_object_keys(v: &serde_json::Value, key: &str) -> Vec<String> {
    v.get(key).and_then(|s| s.as_object()).map(|o| o.keys().cloned().collect()).unwrap_or_default()
}

fn php(dir: &Path) -> Option<Found> {
    let composer = read(&dir.join("composer.json"))?;
    let json: serde_json::Value = serde_json::from_str(&composer).unwrap_or(serde_json::Value::Null);
    let laravel = dir.join("artisan").is_file();
    let mut specs = Vec::new();
    if laravel {
        specs.push(spec("serve", "php artisan serve", TaskGroup::Run));
        specs.push(spec("migrate", "php artisan migrate", TaskGroup::Other));
        specs.push(spec("test", "php artisan test", TaskGroup::Test));
        specs.push(spec("tinker", "php artisan tinker", TaskGroup::Other));
        specs.push(spec("artisan route:list", "php artisan route:list", TaskGroup::Other));
    }
    specs.push(spec("composer install", "composer install", TaskGroup::Other));
    for script in json_object_keys(&json, "scripts") {
        if script.starts_with("pre-") || script.starts_with("post-") {
            continue;
        }
        specs.push(spec(format!("composer {script}"), format!("composer run-script {script}"), script_group(&script)));
    }
    let name = if laravel { "Laravel" } else { "Composer" };
    Some(Found { kind: Kind::Php, name: name.into(), specs })
}

// ---------------------------------------------------------------- Node

fn node(dir: &Path) -> Option<Found> {
    let text = read(&dir.join("package.json"))?;
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    let pm = if dir.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if dir.join("yarn.lock").is_file() {
        "yarn"
    } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
        "bun"
    } else {
        "npm"
    };
    let mut deps: HashSet<String> = json_object_keys(&json, "dependencies").into_iter().collect();
    deps.extend(json_object_keys(&json, "devDependencies"));
    let has = |d: &str| deps.contains(d);
    let label = if dir.join("angular.json").is_file() || has("@angular/core") {
        "Angular"
    } else if has("next") {
        "Next.js"
    } else if has("react") && has("vite") {
        "React (Vite)"
    } else if has("react") {
        "React"
    } else if has("vue") {
        "Vue"
    } else if has("svelte") {
        "Svelte"
    } else if has("vite") {
        "Vite"
    } else {
        "Node"
    };
    let scripts = json_object_keys(&json, "scripts");
    let script_set: HashSet<&str> = scripts.iter().map(String::as_str).collect();
    let mut specs = Vec::new();
    for s in &scripts {
        // npm runs pre/post hooks itself.
        let hook = ["pre", "post"].iter().any(|p| s.strip_prefix(p).is_some_and(|rest| script_set.contains(rest)));
        if hook {
            continue;
        }
        specs.push(spec(format!("npm: {s}"), format!("{pm} run {s}"), script_group(s)));
    }
    if !script_set.contains("install") {
        specs.push(spec("npm: install", format!("{pm} install"), TaskGroup::Other).desc("Install dependencies"));
    }
    Some(Found { kind: Kind::Node, name: format!("{label} ({pm})"), specs })
}

// ---------------------------------------------------------------- CMake

fn cmake(dir: &Path) -> Option<Found> {
    if !dir.join("CMakeLists.txt").is_file() {
        return None;
    }
    let specs = vec![
        spec("configure", "cmake -S . -B build -DCMAKE_BUILD_TYPE=Debug", TaskGroup::Build),
        spec("build", "cmake --build build", TaskGroup::Build).deps(&["configure"]),
        spec("test", "ctest --test-dir build", TaskGroup::Test).deps(&["build"]),
        spec("clean", "cmake --build build --target clean", TaskGroup::Clean),
    ];
    Some(Found { kind: Kind::CMake, name: "CMake".into(), specs })
}

// ---------------------------------------------------------------- Cargo

fn cargo(dir: &Path) -> Option<Found> {
    let manifest = read(&dir.join("Cargo.toml"))?;
    let mut specs = vec![
        spec("build", "cargo build", TaskGroup::Build),
        spec("check", "cargo check", TaskGroup::Build),
        spec("test", "cargo test", TaskGroup::Test),
        spec("clippy", "cargo clippy --all-targets", TaskGroup::Lint),
        spec("fmt", "cargo fmt", TaskGroup::Format),
        spec("clean", "cargo clean", TaskGroup::Clean),
    ];
    if dir.join("src/main.rs").is_file() || manifest.contains("[[bin]]") || manifest.contains("[workspace]") {
        specs.push(spec("run", "cargo run", TaskGroup::Run));
    }
    Some(Found { kind: Kind::Cargo, name: "Cargo".into(), specs })
}

// ---------------------------------------------------------------- Make

/// Targets of a Makefile, in file order, without special (`.PHONY`) or
/// pattern targets and variable assignments.
pub(crate) fn make_targets(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let end =
            line.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))).unwrap_or(line.len());
        if end == 0 || !line[end..].starts_with(':') {
            continue;
        }
        let rest = &line[end + 1..];
        if rest.starts_with('=') || rest.starts_with(":=") {
            continue;
        }
        let name = &line[..end];
        if name.starts_with('.') || out.iter().any(|t| t == name) {
            continue;
        }
        out.push(name.to_string());
    }
    out
}

fn make(dir: &Path) -> Option<Found> {
    let text = ["GNUmakefile", "Makefile", "makefile"].iter().find_map(|f| read(&dir.join(f)))?;
    let specs = make_targets(&text)
        .into_iter()
        .map(|t| spec(format!("make {t}"), format!("make {t}"), script_group(&t)))
        .collect();
    Some(Found { kind: Kind::Make, name: "Make".into(), specs })
}

// ---------------------------------------------------------------- Docker Compose

fn compose(dir: &Path) -> Option<Found> {
    let file = ["compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"]
        .iter()
        .find(|f| dir.join(f).is_file())?;
    let base =
        if file.starts_with("compose.") { "docker compose".to_string() } else { format!("docker compose -f {file}") };
    let specs = vec![
        spec("compose up", format!("{base} up -d"), TaskGroup::Run),
        spec("compose down", format!("{base} down"), TaskGroup::Other),
        spec("compose logs", format!("{base} logs -f"), TaskGroup::Other),
        spec("compose build", format!("{base} build"), TaskGroup::Build),
    ];
    Some(Found { kind: Kind::Compose, name: "Docker Compose".into(), specs })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, contents: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, contents).unwrap();
    }

    fn find<'a>(tasks: &'a [Task], name: &str) -> &'a Task {
        tasks
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no task {name:?} in {:?}", tasks.iter().map(|t| &t.name).collect::<Vec<_>>()))
    }

    fn cmd(tasks: &[Task], name: &str) -> String {
        find(tasks, name).command.clone()
    }

    #[test]
    fn maven_spring_boot_with_wrapper() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "pom.xml",
            "<project><parent><artifactId>spring-boot-starter-parent</artifactId></parent></project>",
        );
        write(d.path(), "mvnw", "#!/bin/sh\n");
        let (ecos, tasks) = detect(d.path());
        assert_eq!(ecos[0].name, "Maven (Spring Boot)");
        assert_eq!(ecos[0].root, d.path());
        assert_eq!(cmd(&tasks, "clean"), "./mvnw clean");
        assert_eq!(cmd(&tasks, "build"), "./mvnw package -DskipTests");
        assert_eq!(cmd(&tasks, "test"), "./mvnw test");
        assert_eq!(cmd(&tasks, "install"), "./mvnw install");
        assert_eq!(cmd(&tasks, "run"), "./mvnw spring-boot:run");
        assert_eq!(find(&tasks, "run").group, TaskGroup::Run);
        assert!(matches!(&find(&tasks, "run").source, TaskSource::Detected(n) if n.starts_with("Maven")));
        assert!(tasks.iter().all(|t| t.cwd.is_none()));

        let d = tempfile::tempdir().unwrap();
        write(d.path(), "pom.xml", "<project></project>");
        let (_, tasks) = detect(d.path());
        assert_eq!(cmd(&tasks, "build"), "mvn package -DskipTests");
        assert!(!tasks.iter().any(|t| t.name == "run"));
    }

    #[test]
    fn gradle_kts_boot_run_and_application() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "build.gradle.kts", "plugins {\n    id(\"org.springframework.boot\") version \"3.3.0\"\n}\n");
        write(d.path(), "gradlew", "");
        let (ecos, tasks) = detect(d.path());
        assert!(ecos[0].name.starts_with("Gradle"));
        assert_eq!(cmd(&tasks, "run"), "./gradlew bootRun");
        assert_eq!(cmd(&tasks, "test"), "./gradlew test");
        assert_eq!(cmd(&tasks, "clean"), "./gradlew clean");
        assert!(cmd(&tasks, "build").starts_with("./gradlew build"));

        let d = tempfile::tempdir().unwrap();
        write(d.path(), "build.gradle", "plugins {\n    id 'application'\n}\n");
        let (_, tasks) = detect(d.path());
        assert_eq!(cmd(&tasks, "run"), "gradle run");

        let d = tempfile::tempdir().unwrap();
        write(d.path(), "build.gradle", "plugins { id 'java' }\n");
        assert!(!detect(d.path()).1.iter().any(|t| t.name == "run"));
    }

    #[test]
    fn fastapi_with_uv() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "pyproject.toml",
            "[project]\ndependencies = [\"fastapi>=0.110\", \"uvicorn\"]\n[dependency-groups]\ndev = [\"pytest\", \"ruff\"]\n",
        );
        write(d.path(), "uv.lock", "");
        write(d.path(), "app/__init__.py", "");
        write(d.path(), "app/main.py", "from fastapi import FastAPI\napp = FastAPI()\n");
        let (ecos, tasks) = detect(d.path());
        assert_eq!(ecos[0].name, "Python (FastAPI)");
        assert_eq!(cmd(&tasks, "run"), "uv run uvicorn app.main:app --reload");
        assert_eq!(cmd(&tasks, "test"), "uv run pytest");
        assert_eq!(cmd(&tasks, "lint"), "uv run ruff check .");
        assert_eq!(cmd(&tasks, "format"), "uv run ruff format .");
        assert_eq!(cmd(&tasks, "install"), "uv sync");
    }

    #[test]
    fn fastapi_poetry_src_layout_and_black() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "requirements.txt", "FastAPI==0.1\nblack\n");
        write(d.path(), "poetry.lock", "");
        write(d.path(), "src/svc/main.py", "api = FastAPI(title='x')\n");
        let (_, tasks) = detect(d.path());
        assert_eq!(cmd(&tasks, "run"), "poetry run uvicorn src.svc.main:app --reload");
        assert_eq!(cmd(&tasks, "format"), "poetry run black .");
        assert!(!tasks.iter().any(|t| t.name == "test" || t.name == "lint"));
    }

    #[test]
    fn laravel() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "artisan", "#!/usr/bin/env php\n");
        write(
            d.path(),
            "composer.json",
            r#"{"require":{"laravel/framework":"^11"},"scripts":{"post-autoload-dump":["x"],"dev":["npx concurrently"],"test":"phpunit"}}"#,
        );
        let (ecos, tasks) = detect(d.path());
        assert_eq!(ecos[0].name, "Laravel");
        assert_eq!(cmd(&tasks, "serve"), "php artisan serve");
        assert_eq!(cmd(&tasks, "migrate"), "php artisan migrate");
        assert_eq!(cmd(&tasks, "test"), "php artisan test");
        assert_eq!(cmd(&tasks, "tinker"), "php artisan tinker");
        assert_eq!(cmd(&tasks, "artisan route:list"), "php artisan route:list");
        assert_eq!(cmd(&tasks, "composer dev"), "composer run-script dev");
        assert_eq!(find(&tasks, "composer dev").group, TaskGroup::Run);
        assert_eq!(find(&tasks, "composer test").group, TaskGroup::Test);
        assert!(!tasks.iter().any(|t| t.name.contains("post-autoload")));
    }

    #[test]
    fn angular_with_pnpm() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "angular.json", "{}");
        write(d.path(), "pnpm-lock.yaml", "");
        write(
            d.path(),
            "package.json",
            r#"{"scripts":{"ng":"ng","start":"ng serve","build":"ng build","test":"ng test","lint":"ng lint"},"dependencies":{"@angular/core":"^18"}}"#,
        );
        let (ecos, tasks) = detect(d.path());
        assert!(ecos[0].name.contains("Angular"), "{}", ecos[0].name);
        assert_eq!(cmd(&tasks, "npm: start"), "pnpm run start");
        assert_eq!(find(&tasks, "npm: start").group, TaskGroup::Run);
        assert_eq!(find(&tasks, "npm: build").group, TaskGroup::Build);
        assert_eq!(find(&tasks, "npm: test").group, TaskGroup::Test);
        assert_eq!(find(&tasks, "npm: lint").group, TaskGroup::Lint);
        assert_eq!(find(&tasks, "npm: ng").group, TaskGroup::Other);
        assert_eq!(cmd(&tasks, "npm: install"), "pnpm install");
    }

    #[test]
    fn react_vite_with_npm() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "package.json",
            r#"{"scripts":{"dev":"vite","build":"vite build","prebuild":"tsc","preview":"vite preview"},
               "dependencies":{"react":"^18"},"devDependencies":{"vite":"^5"}}"#,
        );
        let (ecos, tasks) = detect(d.path());
        assert!(ecos[0].name.contains("React (Vite)"), "{}", ecos[0].name);
        assert_eq!(cmd(&tasks, "npm: dev"), "npm run dev");
        assert_eq!(find(&tasks, "npm: dev").group, TaskGroup::Run);
        assert_eq!(cmd(&tasks, "npm: install"), "npm install");
        assert!(!tasks.iter().any(|t| t.name == "npm: prebuild"));
    }

    #[test]
    fn cmake_dependencies() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "CMakeLists.txt", "cmake_minimum_required(VERSION 3.20)\n");
        let (_, tasks) = detect(d.path());
        assert_eq!(cmd(&tasks, "configure"), "cmake -S . -B build -DCMAKE_BUILD_TYPE=Debug");
        assert_eq!(cmd(&tasks, "build"), "cmake --build build");
        assert_eq!(find(&tasks, "build").depends_on, vec!["configure"]);
        assert_eq!(cmd(&tasks, "test"), "ctest --test-dir build");
        assert_eq!(find(&tasks, "test").depends_on, vec!["build"]);
        assert_eq!(cmd(&tasks, "clean"), "cmake --build build --target clean");
        let order = crate::execution_order(&tasks, "test").unwrap();
        assert_eq!(order.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), vec!["configure", "build", "test"]);
    }

    #[test]
    fn makefile_targets() {
        let text = ".PHONY: all test\nCC := gcc\nX:=1\nall: build\nbuild: main.o\n\tgcc -o x\ntest:\n\t./x\n%.o: %.c\nmy-tool_2.0: \nall:\n.DEFAULT_GOAL := all\n";
        assert_eq!(make_targets(text), vec!["all", "build", "test", "my-tool_2.0"]);
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "Makefile", text);
        let (_, tasks) = detect(d.path());
        assert_eq!(cmd(&tasks, "make test"), "make test");
        assert_eq!(find(&tasks, "make test").group, TaskGroup::Test);
        assert_eq!(find(&tasks, "make build").group, TaskGroup::Build);
    }

    #[test]
    fn compose_and_cargo() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "docker-compose.yml", "services: {}\n");
        write(d.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
        write(d.path(), "src/main.rs", "fn main() {}\n");
        let (ecos, tasks) = detect(d.path());
        assert_eq!(ecos.len(), 2);
        assert_eq!(cmd(&tasks, "compose up"), "docker compose -f docker-compose.yml up -d");
        assert_eq!(cmd(&tasks, "compose logs"), "docker compose -f docker-compose.yml logs -f");
        assert_eq!(cmd(&tasks, "run"), "cargo run");
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "compose.yaml", "services: {}\n");
        assert_eq!(cmd(&detect(d.path()).1, "compose down"), "docker compose down");
    }

    #[test]
    fn monorepo_subdirs_and_name_clashes() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "compose.yaml", "services: {}\n");
        write(d.path(), "service-a/pom.xml", "<project>spring-boot</project>");
        write(d.path(), "service-a/mvnw", "");
        write(d.path(), "frontend/package.json", r#"{"scripts":{"start":"ng serve"}}"#);
        write(d.path(), "frontend/yarn.lock", "");
        write(d.path(), "node_modules/x/package.json", r#"{"scripts":{"start":"x"}}"#);
        write(d.path(), ".hidden/pom.xml", "<project/>");
        let (ecos, tasks) = detect(d.path());
        assert_eq!(ecos.len(), 3);
        let run = find(&tasks, "service-a: run");
        assert_eq!(run.command, "./mvnw spring-boot:run");
        assert_eq!(run.cwd.as_deref(), Some(Path::new("service-a")));
        let start = find(&tasks, "frontend: npm: start");
        assert_eq!(start.command, "yarn run start");
        assert_eq!(start.cwd.as_deref(), Some(Path::new("frontend")));
        assert!(tasks.iter().any(|t| t.name == "compose up" && t.cwd.is_none()));
        assert!(!tasks.iter().any(|t| t.name.starts_with("node_modules") || t.name.starts_with(".hidden")));

        // CMake and Cargo in one dir both want "build": the later one is prefixed,
        // and subdir dependencies are prefixed too.
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "native/CMakeLists.txt", "");
        write(d.path(), "native/Cargo.toml", "[package]\n");
        let (_, tasks) = detect(d.path());
        assert_eq!(find(&tasks, "native: build").command, "cmake --build build");
        assert_eq!(find(&tasks, "native: build").depends_on, vec!["native: configure"]);
        assert_eq!(find(&tasks, "native: cargo: build").command, "cargo build");
        let names: HashSet<_> = tasks.iter().map(|t| t.name.clone()).collect();
        assert_eq!(names.len(), tasks.len());
    }

    #[test]
    fn maven_multi_module_not_repeated() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "pom.xml", "<project/>");
        write(d.path(), "core/pom.xml", "<project/>");
        let (ecos, tasks) = detect(d.path());
        assert_eq!(ecos.len(), 1);
        assert!(!tasks.iter().any(|t| t.name.starts_with("core:")));
    }
}
