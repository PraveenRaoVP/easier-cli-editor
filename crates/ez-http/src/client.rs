//! Blocking HTTP execution on top of `ureq` (rustls, gzip, proxies from the environment).

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::{HttpError, ResolvedRequest, Response};

/// Shared flag to abandon a running request.
///
/// Limits: `ureq` is blocking, so the flag is checked before connecting, after the response head
/// arrives and between body chunks. DNS resolution, connecting and waiting for the first response
/// byte cannot be interrupted; they are bounded by the timeouts in [`ExecOptions`]. With
/// [`spawn`], the caller is released immediately on cancel and the worker thread exits on its own
/// once the blocking call returns.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// How to execute a request. Per-request directives (`# @no-redirect`, `# @timeout`) override
/// these.
#[derive(Debug, Clone)]
pub struct ExecOptions {
    /// Overall deadline (connect + send + receive). `None` = no limit.
    pub timeout: Option<Duration>,
    /// Connect timeout.
    pub connect_timeout: Option<Duration>,
    /// Follow 3xx redirects.
    pub follow_redirects: bool,
    /// Maximum redirects to follow when `follow_redirects` is on.
    pub max_redirects: u32,
    /// Bodies larger than this are truncated (bytes).
    pub max_body_bytes: usize,
    /// Use `HTTP(S)_PROXY` / `ALL_PROXY` from the environment.
    pub proxy_from_env: bool,
    /// Default `User-Agent` (a `User-Agent` header in the request wins).
    pub user_agent: String,
    pub cancel: CancelToken,
}

impl Default for ExecOptions {
    fn default() -> Self {
        ExecOptions {
            timeout: Some(Duration::from_secs(60)),
            connect_timeout: Some(Duration::from_secs(10)),
            follow_redirects: true,
            max_redirects: 10,
            max_body_bytes: 64 * 1024 * 1024,
            proxy_from_env: true,
            user_agent: concat!("ez-http/", env!("CARGO_PKG_VERSION")).to_string(),
            cancel: CancelToken::new(),
        }
    }
}

/// Send `req` and read the whole response, blocking the calling thread.
/// Any HTTP status (including 4xx/5xx) is `Ok`; only transport failures are errors.
pub fn execute(req: &ResolvedRequest, opts: &ExecOptions) -> Result<Response, HttpError> {
    let cancel = &opts.cancel;
    if cancel.is_cancelled() {
        return Err(HttpError::Cancelled);
    }
    let mut builder = ureq::AgentBuilder::new()
        .redirects(if opts.follow_redirects && !req.no_redirect { opts.max_redirects } else { 0 })
        .try_proxy_from_env(opts.proxy_from_env)
        .user_agent(&opts.user_agent);
    if let Some(t) = req.timeout.or(opts.timeout) {
        builder = builder.timeout(t);
    }
    if let Some(t) = req.connection_timeout.or(opts.connect_timeout) {
        builder = builder.timeout_connect(t);
    }
    let agent = builder.build();

    let mut request = agent.request(&req.method, &req.url);
    // ureq's `set` replaces, so merge repeated headers first.
    let mut merged: Vec<(String, String)> = Vec::new();
    for (k, v) in &req.headers {
        if let Some(existing) = merged.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
            let sep = if k.eq_ignore_ascii_case("cookie") { "; " } else { ", " };
            existing.1.push_str(sep);
            existing.1.push_str(v);
        } else {
            merged.push((k.clone(), v.clone()));
        }
    }
    for (k, v) in &merged {
        request = request.set(k, v);
    }

    let started = Instant::now();
    let result = if req.body.is_empty() { request.call() } else { request.send_bytes(&req.body) };
    let resp = match result {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(t)) => return Err(map_transport(&t)),
    };
    if cancel.is_cancelled() {
        return Err(HttpError::Cancelled);
    }

    let status = resp.status();
    let reason = resp.status_text().to_string();
    let http_version = resp.http_version().to_string();
    let final_url = resp.get_url().to_string();
    let mut headers = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for name in resp.headers_names() {
        if seen.contains(&name) {
            continue;
        }
        for v in resp.all(&name) {
            headers.push((name.clone(), v.to_string()));
        }
        seen.push(name);
    }
    let content_type = resp.header("content-type").map(str::to_string);

    let mut reader = resp.into_reader();
    let mut body = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                return Err(HttpError::Timeout);
            }
            Err(e) => return Err(HttpError::Transport(e.to_string())),
        };
        let room = opts.max_body_bytes.saturating_sub(body.len());
        body.extend_from_slice(&buf[..n.min(room)]);
        if n >= room {
            break;
        }
    }
    let elapsed = started.elapsed();
    Ok(Response { status, reason, http_version, headers, size: body.len(), body, elapsed, final_url, content_type })
}

fn map_transport(t: &ureq::Transport) -> HttpError {
    let msg = t.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        return HttpError::Timeout;
    }
    match t.kind() {
        ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme | ureq::ErrorKind::InvalidProxyUrl => {
            HttpError::InvalidRequest(msg)
        }
        _ => HttpError::Transport(msg),
    }
}

/// A request running on a worker thread (see [`spawn`]).
#[derive(Debug)]
pub struct RunningRequest {
    cancel: CancelToken,
    rx: Receiver<Result<Response, HttpError>>,
    started: Instant,
}

impl RunningRequest {
    /// Abandon the request. [`try_result`](Self::try_result) and [`wait`](Self::wait) then return
    /// `Err(Cancelled)` immediately; the worker thread finishes in the background.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Time since the request was spawned.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Non-blocking poll: `None` while still running.
    pub fn try_result(&self) -> Option<Result<Response, HttpError>> {
        if self.cancel.is_cancelled() {
            return Some(Err(HttpError::Cancelled));
        }
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(HttpError::Transport("worker thread died".into()))),
        }
    }

    /// Block until the request finishes (or was cancelled before this call).
    pub fn wait(self) -> Result<Response, HttpError> {
        if self.cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        self.rx.recv().unwrap_or_else(|_| Err(HttpError::Transport("worker thread died".into())))
    }
}

/// Run `req` on a new thread. Poll the handle from the UI loop; `opts.cancel` is shared with it.
pub fn spawn(req: ResolvedRequest, opts: ExecOptions) -> RunningRequest {
    let (tx, rx) = mpsc::channel();
    let cancel = opts.cancel.clone();
    std::thread::Builder::new()
        .name("ez-http".into())
        .spawn(move || {
            let _ = tx.send(execute(&req, &opts));
        })
        .ok();
    RunningRequest { cancel, rx, started: Instant::now() }
}
