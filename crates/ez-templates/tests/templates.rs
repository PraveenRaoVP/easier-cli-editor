use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ez_templates::{Answers, Catalog, GitStatus, Template, TemplateSource, VarKind, generate};

fn answers(pairs: &[(&str, &str)]) -> Answers {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn builtin(id: &str) -> Template {
    Catalog::builtin().load(id).unwrap()
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn tool(name: &str) -> bool {
    Command::new(name).arg("--version").output().is_ok_and(|o| o.status.success())
}

const BUILTINS: &[&str] = &[
    "angular",
    "cmake",
    "docker-compose",
    "fastapi",
    "github-actions",
    "laravel",
    "nextjs",
    "react-vite",
    "rust-cli",
    "spring-boot",
];

/// Generate `id` with `ans` into a fresh temp dir and check the output.
fn generate_checked(id: &str, ans: &Answers) -> (tempfile::TempDir, PathBuf) {
    let t = builtin(id);
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("proj");
    let plan = t.plan(ans, &dest).unwrap_or_else(|e| panic!("{id} {ans:?}: {e:#}"));
    assert!(!plan.files.is_empty());
    let report = generate(&plan, false).unwrap_or_else(|e| panic!("{id}: {e:#}"));
    assert_eq!(report.files.len(), plan.files.len());
    check_output(&t, &report.dest, &plan.answers);
    (tmp, report.dest)
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.file_name().is_some_and(|n| n == ".git") {
            continue;
        }
        if p.is_dir() {
            files_under(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn check_output(t: &Template, dest: &Path, ans: &Answers) {
    let mut names: Vec<String> = t.variables().iter().map(|v| v.name.clone()).collect();
    names.extend(ez_templates::BUILTIN_VARIABLES.iter().map(|s| s.to_string()));
    let mut files = Vec::new();
    files_under(dest, &mut files);
    for f in &files {
        let rel = f.strip_prefix(dest).unwrap().to_string_lossy().into_owned();
        assert!(!rel.contains("{{") && !rel.ends_with(".tmpl"), "{}: bad path {rel}", t.id());
        let text = fs::read_to_string(f).unwrap();
        for n in &names {
            for pat in [format!("{{{{{n}}}}}"), format!("{{{{{n}|")] {
                assert!(!text.contains(&pat), "{}: leftover {pat} in {rel} ({ans:?})", t.id());
            }
        }
        for tag in ["{{#if", "{{/if}}", "{{else", "{{!--"] {
            assert!(!text.contains(tag), "{}: leftover {tag} in {rel}", t.id());
        }
        let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("");
        let name = f.file_name().unwrap().to_str().unwrap();
        if ext == "json" {
            serde_json::from_str::<serde_json::Value>(&text).unwrap_or_else(|e| panic!("{}: {rel}: {e}", t.id()));
        }
        if ext == "toml" {
            text.parse::<toml::Table>().unwrap_or_else(|e| panic!("{}: {rel}: {e}", t.id()));
        }
        if name == "tasks.toml" {
            let tasks = ez_tasks::load_config(dest).unwrap_or_else(|e| panic!("{}: {e:#}", t.id()));
            assert!(!tasks.is_empty());
        }
    }
    assert!(dest.join("README.md").is_file() || dest.join("README.compose.md").is_file() || t.id() == "github-actions");
}

#[test]
fn builtins_are_listed_without_errors() {
    let (list, errors) = Catalog::builtin().scan();
    assert!(errors.is_empty(), "{errors:?}");
    let mut ids: Vec<&str> = list.iter().map(|t| t.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, BUILTINS);
    assert!(list.iter().all(|t| t.source == TemplateSource::Builtin && !t.name.is_empty()));
}

#[test]
fn every_builtin_generates_with_defaults() {
    for id in BUILTINS {
        generate_checked(id, &Answers::new());
    }
}

#[test]
fn every_choice_and_bool_generates() {
    for id in BUILTINS {
        let t = builtin(id);
        for v in t.variables() {
            let values: Vec<String> = match v.kind {
                VarKind::Bool => vec!["true".into(), "false".into()],
                VarKind::Choice => v.choices.clone(),
                VarKind::String => continue,
            };
            for value in values {
                generate_checked(id, &answers(&[(&v.name, &value)]));
            }
        }
    }
}

#[test]
fn infra_all_off_still_generates() {
    let ans = answers(&[("build_app", "no"), ("use_postgres", "no"), ("use_redis", "no")]);
    let (_tmp, dest) = generate_checked("docker-compose", &ans);
    let compose = fs::read_to_string(dest.join("compose.yaml")).unwrap();
    assert!(compose.contains("services: {}"), "{compose}");
    assert!(!dest.join(".env.example").exists());
}

#[test]
fn compose_with_everything() {
    let ans = answers(&[("use_redis", "yes"), ("app_port", "3000")]);
    let (_tmp, dest) = generate_checked("docker-compose", &ans);
    let compose = fs::read_to_string(dest.join("compose.yaml")).unwrap();
    assert!(compose.contains("\"3000:3000\""));
    assert!(compose.contains("  postgres:\n    image: postgres:17"));
    assert!(compose.contains("      redis:\n        condition: service_started"));
    assert!(compose.contains("volumes:\n  postgres-data:\n  redis-data:\n"));
}

#[test]
fn spring_boot_paths_and_conditional_build_files() {
    let ans = answers(&[("group_id", "com.acme"), ("project_name", "shop-api")]);
    let t = builtin("spring-boot");
    let resolved = t.resolve_defaults(&ans).unwrap();
    assert_eq!(resolved["package"], "com.acme.shop_api");

    let (_tmp, dest) = generate_checked("spring-boot", &ans);
    let app = fs::read_to_string(dest.join("src/main/java/com/acme/shop_api/Application.java")).unwrap();
    assert!(app.starts_with("package com.acme.shop_api;\n"));
    assert!(dest.join("src/test/java/com/acme/shop_api/HelloControllerTests.java").is_file());
    assert!(dest.join("pom.xml").is_file());
    assert!(!dest.join("build.gradle").exists());

    let ans = answers(&[("build_tool", "gradle"), ("package", "org.example.app"), ("java_version", "17")]);
    let (_tmp, dest) = generate_checked("spring-boot", &ans);
    assert!(!dest.join("pom.xml").exists());
    let gradle = fs::read_to_string(dest.join("build.gradle")).unwrap();
    assert!(gradle.contains("JavaLanguageVersion.of(17)"));
    assert!(dest.join("src/main/java/org/example/app/HelloController.java").is_file());
    let tasks = fs::read_to_string(dest.join(".ez/tasks.toml")).unwrap();
    assert!(tasks.starts_with("[tasks.run]\ncommand = \"gradle bootRun\""), "{tasks}");
}

#[test]
fn react_vite_typescript_toggle() {
    let (_tmp, dest) = generate_checked("react-vite", &Answers::new());
    assert!(dest.join("src/App.tsx").is_file() && dest.join("tsconfig.json").is_file());
    assert!(!dest.join("src/App.jsx").exists() && !dest.join("vite.config.js").exists());
    let app = fs::read_to_string(dest.join("src/App.tsx")).unwrap();
    assert!(app.contains("style={{ maxWidth: '40rem'") && app.contains("style={{marginTop: '1rem'}}"));
    assert!(app.contains("<h1>react-app</h1>"));

    let (_tmp, dest) = generate_checked("react-vite", &answers(&[("typescript", "false")]));
    assert!(dest.join("src/App.jsx").is_file() && dest.join("vite.config.js").is_file());
    assert!(!dest.join("tsconfig.json").exists() && !dest.join("src/main.tsx").exists());
    let html = fs::read_to_string(dest.join("index.html")).unwrap();
    assert!(html.contains("src=\"/src/main.jsx\""));
    let pkg: serde_json::Value = serde_json::from_str(&fs::read_to_string(dest.join("package.json")).unwrap()).unwrap();
    assert_eq!(pkg["scripts"]["build"], "vite build");
    assert!(pkg["devDependencies"].get("typescript").is_none());
}

#[test]
fn angular_interpolation_survives() {
    let (_tmp, dest) = generate_checked("angular", &answers(&[("project_name", "shop")]));
    let html = fs::read_to_string(dest.join("src/app/app.html")).unwrap();
    assert!(html.starts_with("<main>"), "comment removed: {html}");
    assert!(html.contains("{{ title() }}"));
    assert!(html.contains("{{ count() }}"));
    assert!(html.contains("Built with {{framework}}."));
    let ts = fs::read_to_string(dest.join("src/app/app.ts")).unwrap();
    assert!(ts.contains("signal('shop')"));
}

#[test]
fn github_actions_expressions_survive() {
    let (_tmp, dest) = generate_checked("github-actions", &answers(&[("language", "node")]));
    let ci = fs::read_to_string(dest.join(".github/workflows/ci.yml")).unwrap();
    assert!(ci.contains("group: ${{ github.workflow }}-${{ github.ref }}"));
    assert!(ci.contains("node-version: \"22\""));
    assert!(!ci.contains("cargo"));
}

#[test]
fn post_create_steps_are_filtered_and_substituted() {
    let t = builtin("laravel");
    let tmp = tempfile::tempdir().unwrap();
    let plan = t.plan(&Answers::new(), tmp.path()).unwrap();
    assert_eq!(plan.post_create.len(), 1);
    assert!(plan.post_create[0].command.starts_with("composer create-project"));
    let plan = t.plan(&answers(&[("database", "pgsql")]), tmp.path()).unwrap();
    assert_eq!(plan.post_create.len(), 2);
    assert_eq!(plan.post_create[1].description, "Use pgsql in .env");
    assert!(plan.post_create[1].command.contains("DB_CONNECTION=pgsql"));

    let plan = builtin("spring-boot").plan(&answers(&[("build_tool", "gradle")]), tmp.path()).unwrap();
    assert_eq!(plan.post_create.len(), 1);
    assert_eq!(plan.post_create[0].command, "gradle wrapper");
}

#[test]
fn validation_reports_each_variable() {
    let t = builtin("spring-boot");
    let errs =
        t.validate(&answers(&[("project_name", "Bad Name"), ("java_version", "8"), ("group_id", "")])).unwrap_err();
    let vars: Vec<&str> = errs.iter().map(|(v, _)| v.as_str()).collect();
    assert_eq!(vars, ["project_name", "group_id", "package", "java_version"]);
    assert!(errs[0].1.contains("lowercase letters"));
    assert!(t.plan(&answers(&[("project_name", "Bad Name")]), Path::new("/nonexistent")).is_err());
    assert!(t.validate(&Answers::new()).is_ok());
}

#[test]
fn variables_ask_if() {
    let t = builtin("cmake");
    let c = t.resolve_defaults(&answers(&[("language", "c")])).unwrap();
    let asked: Vec<&str> = t.variables().iter().filter(|v| v.applies(&c)).map(|v| v.name.as_str()).collect();
    assert_eq!(asked, ["project_name", "language", "c_standard"]);
}

#[test]
fn bools_are_normalized() {
    let t = builtin("fastapi");
    let a = t.resolve_defaults(&answers(&[("use_docker", "Yes")])).unwrap();
    assert_eq!(a["use_docker"], "true");
    assert!(t.validate(&answers(&[("use_docker", "maybe")])).is_err());
    let (_tmp, dest) = generate_checked("fastapi", &answers(&[("use_docker", "y")]));
    assert!(dest.join("Dockerfile").is_file());
    let (_tmp, dest) = generate_checked("fastapi", &Answers::new());
    assert!(!dest.join("Dockerfile").exists() && !dest.join(".dockerignore").exists());
}

// ---------------------------------------------------------------------------------------------
// User templates

fn user_template(root: &Path, id: &str, manifest: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = root.join(id);
    write(&dir.join("template.toml"), manifest);
    for (p, text) in files {
        write(&dir.join("files").join(p), text);
    }
    dir
}

const SIMPLE: &str = r#"
name = "Simple"
[[variable]]
name = "name"
default = "demo"
"#;

#[test]
fn user_and_workspace_templates_override_builtins() {
    let tmp = tempfile::tempdir().unwrap();
    let user = tmp.path().join("user");
    let ws = tmp.path().join("ws");
    user_template(&user, "rust-cli", "name = \"My Rust\"\n", &[("a.txt", "user")]);
    user_template(&user, "mine", SIMPLE, &[("x.txt", "{{name}}")]);
    user_template(&ws, "mine", "name = \"Workspace mine\"\n", &[("y.txt", "ws")]);
    user_template(&user, "broken", "name = 1\n", &[]);
    let cat = Catalog { user_dir: Some(user.clone()), workspace_dir: Some(ws.clone()) };
    let (list, errors) = cat.scan();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("broken"));
    let rust = list.iter().find(|t| t.id == "rust-cli").unwrap();
    assert_eq!(rust.name, "My Rust");
    assert_eq!(rust.source, TemplateSource::User(user.join("rust-cli")));
    let mine = list.iter().find(|t| t.id == "mine").unwrap();
    assert_eq!(mine.source, TemplateSource::Workspace(ws.join("mine")));
    assert_eq!(list.iter().filter(|t| t.id == "mine").count(), 1);

    let t = cat.load("mine").unwrap();
    assert_eq!(t.info().name, "Workspace mine");
    let plan = t.plan(&Answers::new(), &tmp.path().join("out")).unwrap();
    assert_eq!(plan.files[0].rel_path, Path::new("y.txt"));
    assert!(cat.load("cmake").is_ok());
    assert!(cat.load("nope").is_err());
}

#[test]
fn unknown_variables_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = user_template(tmp.path(), "t", SIMPLE, &[("a.txt", "{{name}} {{nmae}} {{other|upper}}")]);
    let t = Template::load_dir(&dir).unwrap();
    let err = t.plan(&Answers::new(), &tmp.path().join("out")).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("unknown variable(s): nmae, other"), "{msg}");
    assert!(msg.contains("a.txt"), "{msg}");
}

#[test]
fn manifest_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let bad = [
        "name = \"x\"\n[[variable]]\nname = \"a b\"\n",
        "name = \"x\"\n[[variable]]\nname = \"year\"\n",
        "name = \"x\"\n[[variable]]\nname = \"a\"\nkind = \"choice\"\n",
        "name = \"x\"\n[[variable]]\nname = \"a\"\nchoices = [\"p\"]\ndefault = \"q\"\n",
        "name = \"x\"\n[[variable]]\nname = \"a\"\nvalidate = \"(\"\n",
        "name = \"x\"\nunknown_key = 1\n",
        "name = \"x\"\nplaceholder = \"<<\"\n",
    ];
    for (i, m) in bad.iter().enumerate() {
        let dir = user_template(tmp.path(), &format!("t{i}"), m, &[]);
        assert!(Template::load_dir(&dir).is_err(), "{m}");
    }
}

#[test]
fn paths_cannot_escape_dest() {
    let tmp = tempfile::tempdir().unwrap();
    let manifest = "name = \"x\"\n[[variable]]\nname = \"dir\"\ndefault = \"ok\"\n";
    let dir = user_template(tmp.path(), "t", manifest, &[("{{dir|path}}/f.txt", "hi")]);
    let t = Template::load_dir(&dir).unwrap();
    let out = tmp.path().join("out");
    assert!(t.plan(&Answers::new(), &out).is_ok());
    for evil in ["..", "a...b", "/etc", "a/../../b"] {
        let err = t.plan(&answers(&[("dir", evil)]), &out);
        assert!(err.is_err(), "{evil} accepted");
    }
    // Path filter: dots become directories.
    let plan = t.plan(&answers(&[("dir", "a.b.c")]), &out).unwrap();
    assert_eq!(plan.files[0].rel_path, Path::new("a/b/c/f.txt"));
}

#[test]
fn conditions_on_directories_and_custom_delimiters() {
    let tmp = tempfile::tempdir().unwrap();
    let manifest = r#"
name = "x"
placeholder = "[[ ]]"
[[variable]]
name = "docker"
kind = "bool"
[[variable]]
name = "db"
choices = ["postgres", "mysql"]
[[when]]
path_glob = "docker"
condition = "docker"
[[when]]
path_glob = "sql/*.sql"
if = 'db == "postgres"'
"#;
    let dir = user_template(
        tmp.path(),
        "t",
        manifest,
        &[
            ("docker/Dockerfile", "FROM x"),
            ("docker/nested/a", "a"),
            ("sql/init.sql", "--"),
            ("main.hbs", "{{title}} [[db|upper]] {{#if x}}"),
        ],
    );
    let t = Template::load_dir(&dir).unwrap();
    let out = tmp.path().join("out");
    let rels = |a: &Answers| -> Vec<String> {
        t.plan(a, &out).unwrap().files.iter().map(|f| f.rel_path.to_string_lossy().into_owned()).collect()
    };
    assert_eq!(rels(&Answers::new()), ["main.hbs", "sql/init.sql"]);
    assert_eq!(
        rels(&answers(&[("docker", "true"), ("db", "mysql")])),
        ["docker/Dockerfile", "docker/nested/a", "main.hbs"]
    );
    let plan = t.plan(&Answers::new(), &out).unwrap();
    assert_eq!(plan.files[0].contents, b"{{title}} POSTGRES {{#if x}}");
}

#[test]
fn binary_and_verbatim_files_are_copied_as_is_and_scripts_are_executable() {
    let tmp = tempfile::tempdir().unwrap();
    let manifest = "name = \"x\"\nverbatim = [\"raw/**\"]\nexecutable = [\"bin/*\"]\n[[variable]]\nname = \"n\"\ndefault = \"v\"\n";
    let dir = user_template(
        tmp.path(),
        "t",
        manifest,
        &[
            ("raw/keep.txt", "{{n}} {{#if"),
            ("run.sh", "#!/bin/sh\necho {{n}}\n"),
            ("bin/tool", "x"),
            ("plain", "{{n}}"),
        ],
    );
    write(&dir.join("files/logo.png"), "{{n}}");
    fs::write(dir.join("files/data.bin"), b"\0\x01{{n}}\xff").unwrap();
    let t = Template::load_dir(&dir).unwrap();
    let plan = t.plan(&Answers::new(), &tmp.path().join("out")).unwrap();
    let get = |p: &str| plan.files.iter().find(|f| f.rel_path == Path::new(p)).unwrap();
    assert_eq!(get("data.bin").contents, b"\0\x01{{n}}\xff");
    assert!(get("data.bin").verbatim);
    assert_eq!(get("logo.png").contents, b"{{n}}");
    assert_eq!(get("raw/keep.txt").contents, b"{{n}} {{#if");
    assert_eq!(get("plain").contents, b"v");
    assert!(get("run.sh").executable && get("bin/tool").executable && !get("plain").executable);

    let report = generate(&plan, false).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &str| fs::metadata(report.dest.join(p)).unwrap().permissions().mode();
        assert_ne!(mode("run.sh") & 0o100, 0);
        assert_eq!(mode("plain") & 0o111, 0);
    }
    assert_eq!(fs::read(report.dest.join("data.bin")).unwrap(), b"\0\x01{{n}}\xff");
}

#[test]
fn dest_must_be_empty_unless_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("proj");
    write(&dest.join("README.md"), "mine");
    write(&dest.join("keep.txt"), "keep");
    let t = builtin("docker-compose");
    let ans = answers(&[("use_postgres", "false")]);
    let plan = t.plan(&ans, &dest).unwrap();
    assert!(plan.dest_not_empty);
    assert_eq!(plan.conflicts().count(), 0);
    assert!(generate(&plan, false).is_err());
    let report = generate(&plan, true).unwrap();
    assert_eq!(report.git, GitStatus::Disabled);
    assert!(dest.join("compose.yaml").is_file());
    assert_eq!(fs::read_to_string(dest.join("keep.txt")).unwrap(), "keep");

    // Regenerating flags conflicts and overwrites only with permission.
    let plan = t.plan(&ans, &dest).unwrap();
    assert!(plan.conflicts().any(|f| f.rel_path == Path::new("compose.yaml")));
    assert!(generate(&plan, false).is_err());
    assert!(generate(&plan, true).is_ok());

    // A file where the destination should be.
    let file_dest = tmp.path().join("file");
    write(&file_dest, "x");
    let plan = t.plan(&ans, &file_dest).unwrap();
    assert!(generate(&plan, true).is_err());
}

#[cfg(unix)]
#[test]
fn symlinks_inside_dest_are_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let dest = tmp.path().join("proj");
    fs::create_dir(&dest).unwrap();
    std::os::unix::fs::symlink(&outside, dest.join(".ez")).unwrap();
    let plan = builtin("docker-compose").plan(&Answers::new(), &dest).unwrap();
    assert!(generate(&plan, true).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn git_init_and_add() {
    if !tool("git") {
        return;
    }
    let (_tmp, dest) = generate_checked("rust-cli", &Answers::new());
    // generate_checked does not report git status; check the repository directly.
    let inside_outer = Command::new("git")
        .arg("-C")
        .arg(dest.parent().unwrap())
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .unwrap()
        .status
        .success();
    if inside_outer {
        assert!(!dest.join(".git").exists());
        return;
    }
    assert!(dest.join(".git").is_dir());
    let out = Command::new("git").arg("-C").arg(&dest).args(["ls-files", "--cached"]).output().unwrap();
    let files = String::from_utf8_lossy(&out.stdout);
    assert!(files.lines().any(|l| l == "src/main.rs"), "{files}");
    assert!(files.lines().any(|l| l == ".ez/tasks.toml"), "{files}");

    // Generating a second project inside the first one does not nest repositories.
    let plan = builtin("cmake").plan(&Answers::new(), &dest.join("native")).unwrap();
    let report = generate(&plan, false).unwrap();
    assert_eq!(report.git, GitStatus::InsideRepository);
}

// ---------------------------------------------------------------------------------------------
// Building generated projects with real tools (skipped when the tool is missing)

#[test]
fn rust_cli_builds_and_tests() {
    if !tool("cargo") {
        return;
    }
    let (tmp, dest) = generate_checked("rust-cli", &answers(&[("project_name", "greeter")]));
    let target = tmp.path().join("target");
    let run = |args: &[&str]| {
        let out =
            Command::new("cargo").args(args).current_dir(&dest).env("CARGO_TARGET_DIR", &target).output().unwrap();
        assert!(out.status.success(), "cargo {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(&["test", "--offline", "-q"]);
    assert_eq!(run(&["run", "--offline", "-q", "--", "ez"]), "Hello, ez!\n");
}

fn cmake_build(language: &str) {
    let (_tmp, dest) = generate_checked("cmake", &answers(&[("language", language), ("project_name", "hello-ez")]));
    let run = |cmd: &str, args: &[&str]| {
        let out = Command::new(cmd).args(args).current_dir(&dest).output().unwrap();
        assert!(
            out.status.success(),
            "{cmd} {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run("cmake", &["-B", "build"]);
    run("cmake", &["--build", "build"]);
    run("ctest", &["--test-dir", "build", "--output-on-failure"]);
    assert_eq!(run("./build/hello-ez", &["you"]), "Hello, you!\n");
}

#[test]
fn cmake_c_builds_and_tests() {
    if tool("cmake") && tool("ctest") {
        cmake_build("c");
    }
}

#[test]
fn cmake_cpp_builds_and_tests() {
    if tool("cmake") && tool("ctest") {
        cmake_build("cpp");
    }
}

#[test]
fn fastapi_python_files_parse() {
    if !tool("python3") {
        return;
    }
    let (_tmp, dest) = generate_checked("fastapi", &answers(&[("use_docker", "true")]));
    for f in ["app/main.py", "app/__init__.py", "tests/test_main.py"] {
        let out = Command::new("python3")
            .args(["-I", "-c", "import ast, sys; ast.parse(open(sys.argv[1]).read(), sys.argv[1])"])
            .arg(dest.join(f))
            .output()
            .unwrap();
        assert!(out.status.success(), "{f}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

/// Needs network access (uv downloads FastAPI and pytest); run with `--ignored`.
#[test]
#[ignore]
fn fastapi_uv_tests_pass() {
    if !tool("uv") {
        return;
    }
    let (_tmp, dest) = generate_checked("fastapi", &Answers::new());
    let out = Command::new("uv").args(["run", "pytest", "-q"]).current_dir(&dest).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// Needs network access for `npm install`; run with `--ignored`.
#[test]
#[ignore]
fn npm_templates_build() {
    if !tool("npm") {
        return;
    }
    for (id, ans) in [
        ("react-vite", answers(&[])),
        ("react-vite", answers(&[("typescript", "false")])),
        ("nextjs", answers(&[])),
        ("angular", answers(&[])),
    ] {
        let (_tmp, dest) = generate_checked(id, &ans);
        for args in [&["install", "--no-audit", "--no-fund"][..], &["run", "build"][..]] {
            let out = Command::new("npm").args(args).current_dir(&dest).output().unwrap();
            assert!(
                out.status.success(),
                "{id} npm {args:?}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// Needs Maven or Gradle and network access; run with `--ignored`.
#[test]
#[ignore]
fn spring_boot_builds() {
    if tool("mvn") {
        let (_tmp, dest) = generate_checked("spring-boot", &Answers::new());
        let out = Command::new("mvn").args(["-B", "-q", "test"]).current_dir(&dest).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
    if tool("gradle") {
        let (_tmp, dest) = generate_checked("spring-boot", &answers(&[("build_tool", "gradle")]));
        let out = Command::new("gradle").args(["-q", "test"]).current_dir(&dest).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}
