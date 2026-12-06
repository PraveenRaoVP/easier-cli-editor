//! Embeds every file under `templates/` into the binary as a static table.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Relative path (`/`-separated), absolute path, executable bit.
type FileEntry = (String, PathBuf, bool);

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("templates");
    println!("cargo:rerun-if-changed=templates");

    let mut templates: Vec<(String, Vec<FileEntry>)> = Vec::new();
    let mut ids: Vec<PathBuf> =
        fs::read_dir(&root).expect("templates/ directory").map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    ids.sort();
    for dir in ids {
        let id = dir.file_name().unwrap().to_string_lossy().into_owned();
        let mut files = Vec::new();
        walk(&dir, &dir, &mut files);
        files.sort();
        templates.push((id, files));
    }

    let mut out = String::from("pub(crate) static BUILTIN: &[EmbeddedTemplate] = &[\n");
    for (id, files) in &templates {
        writeln!(out, "    EmbeddedTemplate {{ id: {id:?}, files: &[").unwrap();
        for (rel, abs, exec) in files {
            println!("cargo:rerun-if-changed={}", abs.display());
            writeln!(
                out,
                "        EmbeddedFile {{ path: {rel:?}, data: include_bytes!({:?}), executable: {exec} }},",
                abs.display().to_string()
            )
            .unwrap();
        }
        out.push_str("    ] },\n");
    }
    out.push_str("];\n");
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("builtin.rs");
    fs::write(dest, out).unwrap();
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<FileEntry>) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let ft = entry.file_type().unwrap();
        if ft.is_dir() {
            walk(base, &path, out);
        } else if ft.is_file() {
            let rel = path.strip_prefix(base).unwrap();
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>();
            out.push((rel.join("/"), path.clone(), is_executable(&entry)));
        }
    }
}

#[cfg(unix)]
fn is_executable(entry: &fs::DirEntry) -> bool {
    use std::os::unix::fs::PermissionsExt;
    entry.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_: &fs::DirEntry) -> bool {
    false
}
