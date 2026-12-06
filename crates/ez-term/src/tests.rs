use super::*;

use std::sync::atomic::AtomicUsize;

const TIMEOUT: Duration = Duration::from_secs(5);

fn opts(command: Option<&str>, rows: u16, cols: u16) -> SpawnOptions {
    SpawnOptions {
        shell: Some("/bin/sh".into()),
        command: command.map(String::from),
        cwd: std::env::temp_dir(),
        env: vec![("PS1".into(), "$ ".into())],
        rows,
        cols,
        scrollback: 1000,
        ..SpawnOptions::default()
    }
}

fn noop() -> Notify {
    Arc::new(|_| {})
}

fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < TIMEOUT {
        if cond() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    cond()
}

fn wait_exit(t: &Terminal) -> Option<i32> {
    wait_until(|| t.exit_code().is_some());
    t.exit_code()
}

#[test]
fn terminal_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Terminal>();
}

#[test]
fn command_output_and_exit() {
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let notify: Notify = Arc::new(move |id| {
        assert_eq!(id, 7);
        c.fetch_add(1, Ordering::SeqCst);
    });
    let t = Terminal::spawn(7, opts(Some(r#"printf "hello\nworld\n""#), 24, 80), notify).unwrap();
    assert_eq!(t.id(), 7);
    assert_eq!(wait_exit(&t), Some(0));
    assert!(!t.is_alive());
    let lines = t.text_lines();
    assert!(lines.iter().any(|l| l == "hello"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "world"), "{lines:?}");
    let hits = t.search("WOR");
    assert_eq!(hits.len(), 1);
    assert_eq!(lines[hits[0].0], "world");
    assert_eq!(hits[0].1, 0);
    assert!(count.load(Ordering::SeqCst) >= 1);
    // Default title for a command terminal is the command line.
    assert!(t.title().contains("printf"));
}

#[test]
fn exit_code_nonzero() {
    let t = Terminal::spawn(1, opts(Some("exit 3"), 24, 80), noop()).unwrap();
    assert_eq!(wait_exit(&t), Some(3));
}

#[test]
fn interactive_shell_and_resize() {
    let mut t = Terminal::spawn(2, opts(None, 24, 80), noop()).unwrap();
    assert!(t.is_alive());
    assert_eq!(t.title(), "sh");
    t.write(b"echo $((6*7))\r");
    assert!(wait_until(|| t.with_screen(|s| s.contents().contains("42"))), "{:?}", t.with_screen(|s| s.contents()));
    t.resize(10, 40);
    let (r, c) = t.with_screen(|s| s.size());
    assert_eq!((r.get(), c.get()), (10, 40));
    // The pty itself is resized: the shell sees the new size.
    t.write(b"stty size\r");
    assert!(wait_until(|| t.with_screen(|s| s.contents().contains("10 40"))));
    t.send_key(ez_core::Key::ctrl('d'));
    assert!(wait_exit(&t).is_some());
}

#[test]
fn osc_title() {
    let t = Terminal::spawn(3, opts(Some(r#"printf '\033]0;my title\007'; printf done"#), 24, 80), noop()).unwrap();
    wait_exit(&t);
    assert_eq!(t.title(), "my title");
    let mut o = opts(Some("true"), 24, 80);
    o.title = Some("Build".into());
    let t = Terminal::spawn(4, o, noop()).unwrap();
    assert_eq!(t.title(), "Build");
}

#[test]
fn scrollback_lines_and_offset() {
    let mut t = Terminal::spawn(
        5,
        opts(Some(r#"i=1; while [ $i -le 200 ]; do echo "line $i"; i=$((i+1)); done"#), 10, 40),
        noop(),
    )
    .unwrap();
    assert_eq!(wait_exit(&t), Some(0));
    let lines = t.text_lines();
    assert_eq!(lines.first().map(String::as_str), Some("line 1"), "{lines:?}");
    assert_eq!(lines.last().map(String::as_str), Some("line 200"));
    let expected: Vec<String> = (1..=200).map(|i| format!("line {i}")).collect();
    assert_eq!(lines, expected);

    assert_eq!(t.scroll_offset(), 0);
    t.scroll_by(-5);
    assert_eq!(t.scroll_offset(), 5);
    // Reading text does not disturb the view.
    assert_eq!(t.text_lines().len(), 200);
    assert_eq!(t.scroll_offset(), 5);
    t.scroll_by(2);
    assert_eq!(t.scroll_offset(), 3);
    t.scroll_by(-100_000);
    let max = t.with_screen(|s| s.scrollback_len());
    assert!(max >= 190);
    assert_eq!(t.scroll_offset(), max);
    t.scroll_by(100_000);
    assert_eq!(t.scroll_offset(), 0);
    t.scroll_by(-7);
    t.scroll_to_bottom();
    assert_eq!(t.scroll_offset(), 0);

    let hits = t.search("LINE 20");
    // "line 20" and "line 200"
    assert_eq!(hits.len(), 2);
}

#[test]
fn dsr_cursor_position_reply() {
    // Put the tty in non-canonical mode, query the cursor position and read
    // the 6-byte reply ("ESC[1;1R"), showing ESC as 'E'. `time 50` bounds
    // the read at 5s if no reply arrives.
    let cmd = r#"stty -echo -icanon min 0 time 50; printf '\033[6n'; r=$(dd bs=1 count=6 2>/dev/null | tr '\033' E); echo "got:$r""#;
    let t = Terminal::spawn(6, opts(Some(cmd), 24, 80), noop()).unwrap();
    wait_exit(&t);
    let lines = t.text_lines();
    assert!(lines.iter().any(|l| l.contains("got:E[1;1R")), "{lines:?}");
}

#[test]
fn reply_generator() {
    let size = (nz(24), nz(80));
    assert_eq!(csi_reply(None, &[&[6]], 'n', (4, 9), size), Some(b"\x1b[5;10R".to_vec()));
    // Pending-wrap column is clamped to the last column.
    assert_eq!(csi_reply(None, &[&[6]], 'n', (0, 80), size), Some(b"\x1b[1;80R".to_vec()));
    assert_eq!(csi_reply(None, &[&[5]], 'n', (0, 0), size), Some(b"\x1b[0n".to_vec()));
    assert_eq!(csi_reply(None, &[], 'c', (0, 0), size), Some(b"\x1b[?1;2c".to_vec()));
    assert_eq!(csi_reply(None, &[&[0]], 'c', (0, 0), size), Some(b"\x1b[?1;2c".to_vec()));
    assert!(csi_reply(Some(b'>'), &[], 'c', (0, 0), size).is_some());
    assert_eq!(csi_reply(None, &[&[1]], 'x', (0, 0), size), None);

    // Through the parser callbacks.
    let mut p = Parser::new_with_callbacks(nz(24), nz(80), 0, Callbacks::default());
    p.process(b"ab\x1b[6n\x1b[c");
    assert_eq!(p.callbacks().replies, b"\x1b[1;3R\x1b[?1;2c");
}

#[test]
fn paste_and_mouse_modes() {
    let mut t = Terminal::spawn(8, opts(Some(r#"printf '\033[?2004h\033[?1000h'; sleep 2"#), 24, 80), noop()).unwrap();
    assert!(wait_until(|| t.with_screen(|s| s.bracketed_paste())));
    assert!(t.wants_mouse());
    t.paste("x"); // must not panic or block
    t.kill();
    assert!(wait_exit(&t).is_some());
}

#[test]
fn search_is_case_insensitive_by_char() {
    let lines = vec!["Ünicode ünI".to_string(), "abcabc".to_string()];
    assert_eq!(search_lines(&lines, "ÜNI"), vec![(0, 0), (0, 8)]);
    assert_eq!(search_lines(&lines, "abc"), vec![(1, 0), (1, 3)]);
    assert!(search_lines(&lines, "").is_empty());
}

#[test]
fn shells() {
    let sh = default_shell();
    assert!(!sh.is_empty());
    let shells = available_shells();
    assert!(shells.iter().any(|(n, _)| n == "sh"), "{shells:?}");
}

#[test]
fn cwd_reports_shell_dir() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = opts(None, 24, 80);
    o.cwd = dir.path().to_path_buf();
    let t = Terminal::spawn(9, o, noop()).unwrap();
    let canon = dir.path().canonicalize().unwrap();
    assert!(wait_until(|| t.cwd() == canon || t.cwd() == dir.path()));
}
