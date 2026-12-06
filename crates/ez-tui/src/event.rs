//! Events delivered to the UI thread.
//!
//! Terminal input, language servers, PTYs and background jobs all feed one
//! channel, so the main loop sleeps until something happens and never polls.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use ratatui::crossterm::event::Event;

use crate::app::App;

/// Work to finish on the UI thread with the result of a background job.
pub type Apply = Box<dyn FnOnce(&mut App) + Send>;

pub enum AppEvent {
    Input(Event),
    Lsp(ez_lsp::LspEvent),
    /// Some terminal produced output or exited (coalesced).
    Term,
    /// The syntax worker finished highlighting something (coalesced).
    Syntax,
    Apply(Apply),
}

/// Handle for posting events from any thread.
#[derive(Clone)]
pub struct EventTx {
    tx: Sender<AppEvent>,
    term_pending: Arc<AtomicBool>,
    syntax_pending: Arc<AtomicBool>,
}

impl EventTx {
    pub fn new(tx: Sender<AppEvent>) -> Self {
        EventTx { tx, term_pending: Arc::new(AtomicBool::new(false)), syntax_pending: Arc::new(AtomicBool::new(false)) }
    }

    pub fn send(&self, ev: AppEvent) {
        let _ = self.tx.send(ev);
    }

    /// Run `f` on the UI thread.
    pub fn apply(&self, f: impl FnOnce(&mut App) + Send + 'static) {
        self.send(AppEvent::Apply(Box::new(f)));
    }

    /// Run `work` on a background thread, then `done` with its result on
    /// the UI thread.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        let tx = self.clone();
        std::thread::spawn(move || {
            let result = work();
            tx.apply(move |app| done(app, result));
        });
    }

    /// Notifier for terminals: at most one pending wake-up at a time, so a
    /// flood of output costs one redraw per frame.
    pub fn term_notifier(&self) -> ez_term::Notify {
        let tx = self.tx.clone();
        let pending = self.term_pending.clone();
        Arc::new(move |_id| {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = tx.send(AppEvent::Term);
            }
        })
    }

    /// Called by the UI when it handles [`AppEvent::Term`].
    pub fn term_handled(&self) {
        self.term_pending.store(false, Ordering::Release);
    }

    /// Notifier for the syntax worker, coalesced like [`Self::term_notifier`].
    pub fn syntax_notifier(&self) -> impl Fn() + Send + Sync + 'static {
        let tx = self.tx.clone();
        let pending = self.syntax_pending.clone();
        move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = tx.send(AppEvent::Syntax);
            }
        }
    }

    /// Called by the UI when it handles [`AppEvent::Syntax`].
    pub fn syntax_handled(&self) {
        self.syntax_pending.store(false, Ordering::Release);
    }

    pub fn lsp_sink(&self) -> ez_lsp::EventSink {
        let tx = self.tx.clone();
        Arc::new(move |ev| {
            let _ = tx.send(AppEvent::Lsp(ev));
        })
    }
}
