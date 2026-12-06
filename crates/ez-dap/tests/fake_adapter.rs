//! Session logic against a scripted adapter over TCP: configuration order, line conversion, reverse requests,
//! `breakpoint` events and a step whose `stopped` event overtakes its response.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use ez_dap::{
    Breakpoint, Connection, DapEvent, DapResult, DapSession, EventSink, FrameParser, RequestType, SessionStatus,
    StartOptions, encode_frame,
};
use serde_json::{Value, json};

struct Peer {
    stream: TcpStream,
    parser: FrameParser,
    seq: i64,
}

impl Peer {
    fn recv(&mut self) -> Value {
        let mut buf = [0u8; 4096];
        loop {
            if let Some(f) = self.parser.next_frame().unwrap() {
                return serde_json::from_slice(&f).unwrap();
            }
            let n = self.stream.read(&mut buf).unwrap();
            assert!(n > 0, "client closed the connection");
            self.parser.push(&buf[..n]);
        }
    }

    /// Next request, asserting its command.
    fn expect(&mut self, command: &str) -> Value {
        let m = self.recv();
        assert_eq!(m["type"], "request", "{m}");
        assert_eq!(m["command"], command, "{m}");
        m
    }

    fn send(&mut self, mut v: Value) {
        self.seq += 1;
        v["seq"] = json!(self.seq);
        self.stream.write_all(&encode_frame(&v)).unwrap();
    }

    fn respond(&mut self, req: &Value, body: Value) {
        let command = req["command"].clone();
        self.send(
            json!({ "type": "response", "request_seq": req["seq"], "success": true, "command": command, "body": body }),
        );
    }

    fn event(&mut self, event: &str, body: Value) {
        self.send(json!({ "type": "event", "event": event, "body": body }));
    }
}

fn script(listener: TcpListener) {
    let (stream, _) = listener.accept().unwrap();
    let mut p = Peer { stream, parser: FrameParser::new(), seq: 0 };

    let init = p.expect("initialize");
    assert_eq!(init["arguments"]["clientID"], "ez");
    assert_eq!(init["arguments"]["linesStartAt1"], true);
    assert_eq!(init["arguments"]["pathFormat"], "path");
    assert_eq!(init["arguments"]["supportsRunInTerminalRequest"], true);
    p.respond(
        &init,
        json!({ "supportsConfigurationDoneRequest": true, "supportsFunctionBreakpoints": true,
                "exceptionBreakpointFilters": [{ "filter": "uncaught", "label": "Uncaught", "default": true }] }),
    );
    // debugpy style: `initialized` only after launch, and launch answered after configurationDone.
    let launch = p.expect("launch");
    assert_eq!(launch["arguments"]["program"], "/x/a.out");
    p.event("initialized", json!({}));

    let sb = p.expect("setBreakpoints");
    assert_eq!(sb["arguments"]["source"]["path"], "/x/a.c");
    assert_eq!(sb["arguments"]["breakpoints"], json!([{ "line": 5, "condition": "i > 2" }]));
    let se = p.expect("setExceptionBreakpoints");
    assert_eq!(se["arguments"]["filters"], json!([]), "no exception filters by default");
    // Answer out of order; configurationDone must wait for both.
    p.respond(&se, json!({}));
    p.respond(&sb, json!({ "breakpoints": [{ "id": 1, "verified": true, "line": 6 }] }));
    let cd = p.expect("configurationDone");
    p.respond(&cd, json!({}));
    p.respond(&launch, json!({}));

    // Reverse request: runInTerminal.
    p.send(json!({ "type": "request", "command": "runInTerminal",
                   "arguments": { "kind": "integrated", "cwd": "/x", "args": ["/x/a.out", "-v"], "env": { "A": "1", "B": null } } }));
    let r = p.recv();
    assert_eq!(
        (r["type"].as_str(), r["command"].as_str(), r["success"].as_bool()),
        (Some("response"), Some("runInTerminal"), Some(true))
    );
    assert_eq!(r["body"]["processId"], 4242);

    p.event(
        "breakpoint",
        json!({ "reason": "changed", "breakpoint": { "id": 1, "verified": false, "message": "moved", "line": 7 } }),
    );
    p.event("output", json!({ "category": "stdout", "output": "hello\n" }));
    p.event("output", json!({ "category": "telemetry", "output": "ignored" }));
    p.event(
        "stopped",
        json!({ "reason": "breakpoint", "threadId": 1, "allThreadsStopped": true, "hitBreakpointIds": [1] }),
    );
    let th = p.expect("threads");
    p.respond(&th, json!({ "threads": [{ "id": 1, "name": "main" }, { "id": 2, "name": "worker" }] }));
    let st = p.expect("stackTrace");
    assert_eq!(st["arguments"]["threadId"], 1);
    p.respond(
        &st,
        json!({ "stackFrames": [
            { "id": 10, "name": "f", "line": 7, "column": 3, "source": { "path": "/x/a.c" } },
            { "id": 11, "name": "gen", "line": 1, "column": 1, "source": { "name": "<gen>", "sourceReference": 9 } }
        ], "totalFrames": 2 }),
    );

    // Step whose `stopped` event arrives before the response: the session must stay stopped.
    let next = p.expect("next");
    p.event("stopped", json!({ "reason": "step", "threadId": 1 }));
    p.respond(&next, json!({}));
    let th = p.expect("threads");
    p.respond(&th, json!({ "threads": [{ "id": 1, "name": "main" }] }));
    let st = p.expect("stackTrace");
    p.respond(
        &st,
        json!({ "stackFrames": [{ "id": 12, "name": "f", "line": 8, "column": 1, "source": { "path": "/x/a.c" } }] }),
    );

    // Source request for a frame without a path.
    let src = p.expect("source");
    assert_eq!(src["arguments"]["sourceReference"], 9);
    p.respond(&src, json!({ "content": "generated", "mimeType": "text/plain" }));

    // Unknown reverse requests are refused by the session itself.
    p.send(json!({ "type": "request", "command": "bogus", "arguments": {} }));
    let r = p.recv();
    assert_eq!(r["success"], false);

    // Reverse request the client declines.
    p.send(json!({ "type": "request", "command": "startDebugging", "arguments": { "request": "attach", "configuration": { "x": 1 } } }));
    let r = p.recv();
    assert_eq!((r["command"].as_str(), r["success"].as_bool()), (Some("startDebugging"), Some(false)));
    assert_eq!(r["message"], "not supported");

    let cont = p.expect("continue");
    p.respond(&cont, json!({ "allThreadsContinued": true }));
    p.event("exited", json!({ "exitCode": 3 }));
    p.event("terminated", json!({}));
    let d = p.expect("disconnect");
    p.respond(&d, json!({}));
    // The client closes the connection after `disconnect`.
    let mut buf = [0u8; 16];
    p.stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(p.stream.read(&mut buf).unwrap(), 0);
}

fn next_matching<T>(rx: &Receiver<DapEvent>, what: &str, mut f: impl FnMut(&DapEvent) -> Option<T>) -> T {
    loop {
        let e = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("timeout waiting for {what}"));
        if let Some(t) = f(&e) {
            return t;
        }
    }
}

#[test]
fn scripted_session() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let adapter = std::thread::spawn(move || script(listener));

    let (tx, rx) = channel();
    let tx = std::sync::Mutex::new(tx);
    let sink: EventSink = Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    let mut opts = StartOptions::new(
        "fake",
        Connection::Tcp { host: "127.0.0.1".into(), port },
        RequestType::Launch,
        json!({ "program": "/x/a.out" }),
    );
    let path = PathBuf::from("/x/a.c");
    opts.breakpoints.insert(path.clone(), vec![Breakpoint { condition: Some("i > 2".into()), ..Breakpoint::new(4) }]);
    let s = DapSession::start(opts, sink).unwrap();

    next_matching(&rx, "configured", |e| matches!(e, DapEvent::Configured { .. }).then_some(()));
    s.with_state(|st| {
        let bp = &st.breakpoints[Path::new("/x/a.c")][0];
        assert!(bp.verified);
        assert_eq!(bp.line, 5, "adapter moved the breakpoint to protocol line 6");
        assert_eq!(bp.id, Some(1));
        assert_eq!(st.capabilities.exception_filters[0].filter, "uncaught");
    });

    let (seq, req) = next_matching(&rx, "runInTerminal", |e| match e {
        DapEvent::RunInTerminal { request_seq, request, .. } => Some((*request_seq, request.clone())),
        _ => None,
    });
    assert_eq!(req.args, ["/x/a.out", "-v"]);
    assert!(req.env.contains(&("B".to_string(), None)));
    s.reply_run_in_terminal(seq, Ok(Some(4242)));

    next_matching(&rx, "stack", |e| matches!(e, DapEvent::StackChanged { thread_id: 1, .. }).then_some(()));
    s.with_state(|st| {
        let bp = &st.breakpoints[&path][0];
        assert!(!bp.verified);
        assert_eq!(bp.message.as_deref(), Some("moved"));
        assert_eq!(bp.line, 6);
        assert_eq!(st.status, SessionStatus::Stopped);
        assert_eq!(st.stop_reason.as_deref(), Some("breakpoint"));
        assert_eq!(st.threads.len(), 2);
        let frames = &st.stacks[&1];
        assert_eq!((frames[0].line, frames[0].column), (6, 2));
        assert_eq!(frames[1].source_ref, Some(9));
        assert_eq!(st.total_frames[&1], 2);
        assert_eq!(st.output.len(), 1, "telemetry is dropped");
        assert_eq!(st.output[0].text, "hello\n");
    });

    let next = s.next(1);
    next_matching(&rx, "next response", |e| match e {
        DapEvent::Response { id, result: DapResult::Ack, .. } if Some(*id) == next => Some(()),
        _ => None,
    });
    next_matching(&rx, "stack after step", |e| matches!(e, DapEvent::StackChanged { thread_id: 1, .. }).then_some(()));
    s.with_state(|st| {
        assert_eq!(st.status, SessionStatus::Stopped, "stale next response must not resume");
        assert_eq!(st.stop_reason.as_deref(), Some("step"));
        assert_eq!(st.stacks[&1][0].line, 7);
    });

    let src = s.source(9, None);
    let content = next_matching(&rx, "source", |e| match e {
        DapEvent::Response { id, result: DapResult::Source { content, .. }, .. } if Some(*id) == src => {
            Some(content.clone())
        }
        _ => None,
    });
    assert_eq!(content, "generated");

    let (seq, request, configuration) = next_matching(&rx, "startDebugging", |e| match e {
        DapEvent::StartDebugging { request_seq, request, configuration, .. } => {
            Some((*request_seq, *request, configuration.clone()))
        }
        _ => None,
    });
    assert_eq!(request, RequestType::Attach);
    assert_eq!(configuration, json!({ "x": 1 }));
    s.reply_start_debugging(seq, Err("not supported".into()));

    s.continue_thread(1);
    next_matching(&rx, "continued", |e| matches!(e, DapEvent::Continued { .. }).then_some(()));
    let code = next_matching(&rx, "exited", |e| match e {
        DapEvent::Exited { exit_code, .. } => Some(*exit_code),
        _ => None,
    });
    assert_eq!(code, 3);
    next_matching(&rx, "adapter exit", |e| matches!(e, DapEvent::AdapterExited { .. }).then_some(()));
    adapter.join().unwrap();
    assert_eq!(s.status(), SessionStatus::Ended);
    assert!(s.continue_thread(1).is_none());
    // Breakpoints can still be edited; they are stored for the next session.
    assert!(s.set_breakpoints(&path, vec![Breakpoint::new(1)]).is_none());
    assert_eq!(s.with_state(|st| st.breakpoints[&path][0].line), 1);
}

#[test]
fn connection_refused_is_reported() {
    let (tx, rx) = channel();
    let tx = std::sync::Mutex::new(tx);
    let sink: EventSink = Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    // A spawned "adapter" that exits immediately: connecting stops retrying once it is gone.
    let conn = Connection::SpawnTcp { command: "true".into(), args: vec!["${port}".into()], host: "127.0.0.1".into() };
    let s = DapSession::start(StartOptions::new("x", conn, RequestType::Launch, json!({})), sink).unwrap();
    let msg = next_matching(&rx, "error", |e| match e {
        DapEvent::Error { message, .. } => Some(message.clone()),
        _ => None,
    });
    assert!(msg.contains("could not connect"), "{msg}");
    next_matching(&rx, "exit", |e| matches!(e, DapEvent::AdapterExited { .. }).then_some(()));
    assert!(s.is_ended());
}
