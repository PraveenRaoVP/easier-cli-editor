//! Integration test against a real clangd. Skipped when clangd is not on PATH.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ez_lsp::{LspEvent, LspManager, LspResult, PositionEncoding, RequestId, Severity, command_exists, default_servers};
use ropey::Rope;

const SOURCE: &str = "int add_numbers(int a, int b) {\n    return a + b;\n}\n\nint main(void) {\n    int x = add_numbers(1, 2);\n    undeclared_thing = 5;\n    int y = add_n\n    return x;\n}\n";

fn wait_for<T>(
    rx: &mpsc::Receiver<LspEvent>,
    timeout: Duration,
    mut f: impl FnMut(&LspEvent) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + timeout;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(ev) => {
                if let LspEvent::Log { .. } = ev {
                    continue;
                }
                if let Some(v) = f(&ev) {
                    return Some(v);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

fn response(rx: &mpsc::Receiver<LspEvent>, want: RequestId) -> LspResult {
    wait_for(rx, Duration::from_secs(20), |ev| match ev {
        LspEvent::Response { id, result, .. } if *id == want => Some(result.clone()),
        _ => None,
    })
    .expect("response timed out")
}

#[test]
fn clangd_end_to_end() {
    if !command_exists("clangd") {
        eprintln!("clangd not found on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("main.c");
    std::fs::write(&file, SOURCE).unwrap();

    let (tx, rx) = mpsc::channel();
    let sink: ez_lsp::EventSink = Arc::new(move |ev| {
        let _ = tx.send(ev);
    });
    let servers: Vec<_> = default_servers().into_iter().filter(|s| s.name == "clangd").collect();
    assert_eq!(servers.len(), 1, "clangd should be selected by default_servers()");
    let mut mgr = LspManager::new(root.clone(), servers, sink);
    assert!(mgr.supports("c"));
    assert!(!mgr.supports("java"));

    mgr.did_open(&file, "c", 1, SOURCE);
    assert_eq!(mgr.status()[0].0, "clangd");

    let encoding = wait_for(&rx, Duration::from_secs(20), |ev| match ev {
        LspEvent::ServerStarted { encoding, .. } => Some(*encoding),
        LspEvent::ServerExited { message, .. } => panic!("clangd exited: {message}"),
        _ => None,
    })
    .expect("server did not start");
    assert_eq!(mgr.encoding_for(&file), encoding);
    assert_ne!(encoding, PositionEncoding::Utf8);

    let errors = wait_for(&rx, Duration::from_secs(20), |ev| match ev {
        LspEvent::Diagnostics { path, diagnostics } if *path == file => {
            let errs: Vec<_> = diagnostics.iter().filter(|d| d.severity == Severity::Error).cloned().collect();
            (!errs.is_empty()).then_some(errs)
        }
        _ => None,
    })
    .expect("no error diagnostics");
    assert!(errors.iter().any(|d| d.message.contains("undeclared_thing")), "{errors:?}");

    let rope = Rope::from_str(SOURCE);
    let line5 = rope.line_to_char(5);
    let call = line5 + rope.line(5).to_string().find("add_numbers").unwrap() + 2;

    // Definition at the call site points at line 0.
    let id = mgr.definition(&file, &rope, call).expect("definition request");
    match response(&rx, id) {
        LspResult::Locations(locs) => {
            assert!(!locs.is_empty(), "no locations");
            assert_eq!(locs[0].path, file);
            assert_eq!(locs[0].range.start.line, 0);
        }
        other => panic!("unexpected {other:?}"),
    }

    // Completion after "add_n".
    let line7 = rope.line_to_char(7);
    let after_prefix = line7 + rope.line(7).to_string().find("add_n").unwrap() + "add_n".len();
    let id = mgr.completion(&file, &rope, after_prefix).expect("completion request");
    match response(&rx, id) {
        LspResult::Completion(items) => {
            assert!(
                items.iter().any(|i| i.label.contains("add_numbers") && i.insert_text.starts_with("add_numbers")),
                "{:?}",
                items.iter().map(|i| &i.label).collect::<Vec<_>>()
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    // Hover on the call.
    let id = mgr.hover(&file, &rope, call).expect("hover request");
    match response(&rx, id) {
        LspResult::Hover(h) => assert!(h.is_some_and(|s| s.contains("add_numbers"))),
        other => panic!("unexpected {other:?}"),
    }

    // A change round-trips (the error goes away once the line is fixed).
    let fixed = SOURCE.replace("    undeclared_thing = 5;\n", "").replace("int y = add_n\n", "int y = 0;\n");
    mgr.did_change(&file, 2, &fixed);
    let cleared = wait_for(&rx, Duration::from_secs(20), |ev| match ev {
        LspEvent::Diagnostics { path, diagnostics } if *path == file => {
            diagnostics.iter().all(|d| d.severity != Severity::Error).then_some(())
        }
        _ => None,
    });
    assert!(cleared.is_some(), "errors not cleared after didChange");

    let start = Instant::now();
    mgr.shutdown_all();
    let took = start.elapsed();
    assert!(took < Duration::from_millis(1500), "shutdown took {took:?}");
    assert!(mgr.status().is_empty());
    // Requests after shutdown return None.
    assert!(mgr.hover(&file, &rope, call).is_none());
}

#[test]
fn missing_server_reports_once() {
    let (tx, rx) = mpsc::channel();
    let sink: ez_lsp::EventSink = Arc::new(move |ev| {
        let _ = tx.send(ev);
    });
    let cfg = ez_lsp::ServerConfig {
        name: "nope".into(),
        language_ids: vec!["python".into()],
        command: "ez-definitely-not-installed-ls".into(),
        args: vec![],
        root_markers: vec![".git".into()],
        initialization_options: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = LspManager::new(dir.path().to_path_buf(), vec![cfg], sink);
    let file = dir.path().join("a.py");
    mgr.did_open(&file, "python", 1, "x = 1\n");
    mgr.did_open(&file, "python", 2, "x = 2\n");
    let msgs: Vec<_> = rx
        .try_iter()
        .filter_map(|ev| match ev {
            LspEvent::ServerExited { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].contains("not found") && msgs[0].contains("python"), "{msgs:?}");
    assert!(mgr.hover(&file, &Rope::from_str("x"), 0).is_none());
    assert!(mgr.status()[0].2.starts_with("exited: "));
}
