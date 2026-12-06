//! The background thread that parses and highlights documents.
//!
//! The UI thread only posts jobs (a cheap `Rope` clone plus a version) and
//! picks up results; all parsing and query work happens here. For each
//! document key the worker keeps the last tree and the rope it was parsed
//! from, so a new version is parsed incrementally: the changed region is the
//! span between the common prefix and the common suffix of the old and new
//! text, which needs no plumbing from the editor's transactions.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use ropey::Rope;
use tree_sitter::{InputEdit, Parser, Point, Tree};

use crate::highlight::{LangConfig, build_config, collect_errors, highlight};
use crate::{Span, SyntaxError};

pub(crate) type Notifier = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct Job {
    pub version: u64,
    pub lang: String,
    pub rope: Rope,
}

/// A finished job.
pub(crate) struct Done {
    pub version: u64,
    pub lang: String,
    pub spans: Vec<Span>,
    pub errors: Vec<SyntaxError>,
}

#[derive(Default)]
pub(crate) struct Queue {
    /// Latest job per key; posting again replaces a job not yet started.
    pub jobs: HashMap<u64, Job>,
    pub order: VecDeque<u64>,
    pub results: HashMap<u64, Done>,
    /// Fold ranges per key, with the version they were computed for. They
    /// are published after the highlights of the same version.
    pub folds: HashMap<u64, (u64, Vec<(usize, usize)>)>,
    /// Keys whose trees should be dropped.
    pub forget: HashSet<u64>,
    pub shutdown: bool,
}

#[derive(Default)]
pub(crate) struct Shared {
    pub queue: Mutex<Queue>,
    pub wake: Condvar,
    pub notifier: Mutex<Option<Notifier>>,
    pub configs: Mutex<HashMap<String, Option<Arc<LangConfig>>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    pub fn queue(&self) -> MutexGuard<'_, Queue> {
        lock(&self.queue)
    }

    /// The (lazily built) configuration for `lang`.
    pub fn config(&self, lang: &str) -> Option<Arc<LangConfig>> {
        if let Some(c) = lock(&self.configs).get(lang) {
            return c.clone();
        }
        // Build outside the lock; a duplicate build in a race is harmless.
        let built = build_config(lang).map(Arc::new);
        lock(&self.configs).entry(lang.to_string()).or_insert(built).clone()
    }

    pub fn submit(&self, key: u64, job: Job) {
        let mut q = self.queue();
        q.forget.remove(&key);
        if q.jobs.insert(key, job).is_none() {
            q.order.push_back(key);
        }
        drop(q);
        self.wake.notify_one();
    }

    pub fn forget(&self, key: u64) {
        let mut q = self.queue();
        q.jobs.remove(&key);
        q.results.remove(&key);
        q.folds.remove(&key);
        q.forget.insert(key);
        drop(q);
        self.wake.notify_one();
    }

    pub fn shutdown(&self) {
        self.queue().shutdown = true;
        self.wake.notify_all();
    }
}

struct Parsed {
    lang: String,
    tree: Tree,
    rope: Rope,
    spans: Vec<Span>,
    errors: Vec<SyntaxError>,
}

pub(crate) fn spawn(shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new().name("ez-syntax".into()).spawn(move || run(&shared));
    if let Err(e) = spawned {
        // Without a worker nothing gets highlighted, but editing still works.
        eprintln!("ez-syntax: cannot start worker thread: {e}");
    }
}

fn run(shared: &Shared) {
    let mut parsers: HashMap<String, Parser> = HashMap::new();
    let mut trees: HashMap<u64, Parsed> = HashMap::new();
    loop {
        let (key, job) = {
            let mut q = shared.queue();
            loop {
                if q.shutdown {
                    return;
                }
                for k in q.forget.drain() {
                    trees.remove(&k);
                }
                if let Some(key) = q.order.pop_front() {
                    if let Some(job) = q.jobs.remove(&key) {
                        break (key, job);
                    }
                    continue;
                }
                q = shared.wake.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let (version, rope) = (job.version, job.rope.clone());
        let (done, fold_input) = process(shared, &mut parsers, &mut trees, key, job);
        // Publish the highlights first: they are what the user is waiting for.
        let notify = {
            let mut q = shared.queue();
            if q.forget.contains(&key) {
                false
            } else {
                q.results.insert(key, done);
                true
            }
        };
        if notify && let Some(n) = lock(&shared.notifier).clone() {
            n();
        }
        // Then the fold ranges, unless a newer version is already queued.
        let Some((cfg, tree)) = fold_input else { continue };
        if shared.queue().jobs.contains_key(&key) {
            continue;
        }
        let folds = crate::fold::fold_ranges(&cfg.folds, &tree, &rope);
        let mut q = shared.queue();
        if !q.forget.contains(&key) {
            q.folds.insert(key, (version, folds));
        }
    }
}

/// Parse and highlight one job. Also returns what fold computation needs.
fn process(
    shared: &Shared,
    parsers: &mut HashMap<String, Parser>,
    trees: &mut HashMap<u64, Parsed>,
    key: u64,
    job: Job,
) -> (Done, Option<(Arc<LangConfig>, Tree)>) {
    let empty = |job: &Job| {
        (Done { version: job.version, lang: job.lang.clone(), spans: Vec::new(), errors: Vec::new() }, None)
    };
    let Some(cfg) = shared.config(&job.lang) else {
        trees.remove(&key);
        return empty(&job);
    };
    let parser = match parsers.entry(job.lang.clone()) {
        Entry::Occupied(e) => e.into_mut(),
        Entry::Vacant(v) => {
            let mut p = Parser::new();
            if p.set_language(&cfg.language).is_err() {
                trees.remove(&key);
                return empty(&job);
            }
            v.insert(p)
        }
    };
    let old = trees.remove(&key).filter(|p| p.lang == job.lang);
    let (tree, spans, errors) = match old {
        None => {
            let Some(tree) = parse(parser, &job.rope, None) else { return empty(&job) };
            let spans = highlight(&cfg, &tree, &job.rope, None);
            let errors = collect_errors(&tree, &job.rope);
            (tree, spans, errors)
        }
        Some(p) => match edit_for(&p.rope, &job.rope) {
            None => (p.tree, p.spans, p.errors),
            Some(edit) => {
                let mut old_tree = p.tree;
                old_tree.edit(&edit);
                let Some(tree) = parse(parser, &job.rope, Some(&old_tree)) else { return empty(&job) };
                let spans = rehighlight(&cfg, &old_tree, &tree, &p.rope, &job.rope, &edit, &p.spans);
                let errors = collect_errors(&tree, &job.rope);
                (tree, spans, errors)
            }
        },
    };
    trees.insert(
        key,
        Parsed {
            lang: job.lang.clone(),
            tree: tree.clone(),
            rope: job.rope,
            spans: spans.clone(),
            errors: errors.clone(),
        },
    );
    (Done { version: job.version, lang: job.lang, spans, errors }, Some((cfg, tree)))
}

/// Highlight only the part of the new text whose syntax may have changed
/// (the edit plus the tree's changed ranges, widened to whole lines) and
/// splice it into the previous spans.
fn rehighlight(
    cfg: &LangConfig,
    old_tree: &Tree,
    tree: &Tree,
    old: &Rope,
    new: &Rope,
    edit: &InputEdit,
    old_spans: &[Span],
) -> Vec<Span> {
    let len = new.len_bytes();
    let (mut lo, mut hi) = (edit.start_byte, edit.new_end_byte);
    for r in old_tree.changed_ranges(tree) {
        lo = lo.min(r.start_byte);
        hi = hi.max(r.end_byte);
    }
    // `lo` lies in the unchanged prefix and `hi` in the unchanged suffix, so
    // both map back to the old text.
    let lo = new.line_to_byte(new.byte_to_line(lo.min(len)));
    let hi = if hi >= len { len } else { new.line_to_byte(new.byte_to_line(hi) + 1) };
    let fresh = highlight(cfg, tree, new, Some(lo..hi));

    let lo_c = new.byte_to_char(lo);
    let hi_c = new.byte_to_char(hi);
    let hi_old = hi + edit.old_end_byte - edit.new_end_byte;
    let hi_old_c = old.byte_to_char(hi_old.min(old.len_bytes()));
    let mut spans = Vec::with_capacity(old_spans.len() + fresh.len());
    let before = old_spans.partition_point(|s| s.start < lo_c);
    spans.extend(old_spans[..before].iter().map(|s| Span { end: s.end.min(lo_c), ..*s }));
    spans.extend(fresh);
    let after = old_spans.partition_point(|s| s.end <= hi_old_c);
    spans.extend(old_spans[after..].iter().filter_map(|s| {
        let start = s.start.max(hi_old_c) - hi_old_c + hi_c;
        let end = s.end - hi_old_c + hi_c;
        (end > start).then_some(Span { start, end, highlight: s.highlight })
    }));
    crate::highlight::merge_adjacent(&mut spans);
    spans
}

/// Parse straight from the rope's chunks, without building a `String`.
pub(crate) fn parse(parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Option<Tree> {
    let len = rope.len_bytes();
    let mut read = |byte: usize, _: Point| -> &[u8] {
        if byte >= len {
            return &[];
        }
        let (chunk, start, _, _) = rope.chunk_at_byte(byte);
        &chunk.as_bytes()[byte - start..]
    };
    parser.parse_with_options(&mut read, old, None)
}

/// Byte length of the common prefix of two ropes.
fn common_prefix(a: &Rope, b: &Rope) -> usize {
    let (mut ia, mut ib) = (a.chunks(), b.chunks());
    let (mut ca, mut cb): (&[u8], &[u8]) = (&[], &[]);
    let mut n = 0;
    loop {
        if ca.is_empty() {
            match ia.next() {
                Some(c) => ca = c.as_bytes(),
                None => return n,
            }
            continue;
        }
        if cb.is_empty() {
            match ib.next() {
                Some(c) => cb = c.as_bytes(),
                None => return n,
            }
            continue;
        }
        let k = ca.len().min(cb.len());
        // Unchanged chunks are shared between rope clones: skip comparing them.
        let m = if ca.as_ptr() == cb.as_ptr() {
            k
        } else {
            ca[..k].iter().zip(&cb[..k]).position(|(x, y)| x != y).unwrap_or(k)
        };
        n += m;
        if m < k {
            return n;
        }
        ca = &ca[k..];
        cb = &cb[k..];
    }
}

/// Byte length of the common suffix of two ropes, at most `max`.
fn common_suffix(a: &Rope, b: &Rope, max: usize) -> usize {
    let (mut ia, _, _, _) = a.chunks_at_byte(a.len_bytes());
    let (mut ib, _, _, _) = b.chunks_at_byte(b.len_bytes());
    let (mut ca, mut cb): (&[u8], &[u8]) = (&[], &[]);
    let mut n = 0;
    while n < max {
        if ca.is_empty() {
            match ia.prev() {
                Some(c) => ca = c.as_bytes(),
                None => break,
            }
            continue;
        }
        if cb.is_empty() {
            match ib.prev() {
                Some(c) => cb = c.as_bytes(),
                None => break,
            }
            continue;
        }
        let k = ca.len().min(cb.len()).min(max - n);
        let (ta, tb) = (&ca[ca.len() - k..], &cb[cb.len() - k..]);
        let m = if ta.as_ptr() == tb.as_ptr() {
            k
        } else {
            ta.iter().rev().zip(tb.iter().rev()).position(|(x, y)| x != y).unwrap_or(k)
        };
        n += m;
        if m < k {
            break;
        }
        ca = &ca[..ca.len() - k];
        cb = &cb[..cb.len() - k];
    }
    n
}

/// Tree-sitter point (row, byte column) of a byte offset.
fn point(rope: &Rope, byte: usize) -> Point {
    let line = rope.byte_to_line(byte);
    Point::new(line, byte - rope.line_to_byte(line))
}

/// The edit that turns `old` into `new`, or `None` if they are equal.
pub(crate) fn edit_for(old: &Rope, new: &Rope) -> Option<InputEdit> {
    let (old_len, new_len) = (old.len_bytes(), new.len_bytes());
    let prefix = common_prefix(old, new);
    if prefix == old_len && prefix == new_len {
        return None;
    }
    // Snap to char boundaries (a UTF-8 boundary looks the same in both texts).
    let start = new.char_to_byte(new.byte_to_char(prefix));
    let suffix = common_suffix(old, new, old_len.min(new_len) - start);
    let mut new_end = new_len - suffix;
    let c = new.byte_to_char(new_end);
    if new.char_to_byte(c) < new_end {
        new_end = new.char_to_byte(c + 1);
    }
    let suffix = new_len - new_end;
    let old_end = old_len - suffix;
    Some(InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point(new, start),
        old_end_position: point(old, old_end),
        new_end_position: point(new, new_end),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_cover_the_change() {
        let a = Rope::from_str("fn main() { let x = 1; }");
        let b = Rope::from_str("fn main() { let xyz = 1; }");
        let e = edit_for(&a, &b).unwrap();
        assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (17, 17, 19));
        assert!(edit_for(&a, &a.clone()).is_none());
        // Repeated characters: the prefix wins, the suffix never overlaps it.
        let a = Rope::from_str("aaaa");
        let b = Rope::from_str("aa");
        let e = edit_for(&a, &b).unwrap();
        assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (2, 4, 2));
        // Multi-byte characters: é and è share their first byte.
        let a = Rope::from_str("xéy");
        let b = Rope::from_str("xèy");
        let e = edit_for(&a, &b).unwrap();
        assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (1, 3, 3));
        let a = Rope::from_str("ab\ncd");
        let b = Rope::from_str("ab\nXcd");
        let e = edit_for(&a, &b).unwrap();
        assert_eq!(e.start_position, Point::new(1, 0));
        assert_eq!(e.new_end_position, Point::new(1, 1));
    }

    #[test]
    fn prefix_and_suffix_across_chunks() {
        let base: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        let a = Rope::from_str(&base);
        let mut b = a.clone();
        let at = b.line_to_char(2500);
        b.insert(at, "inserted\n");
        let e = edit_for(&a, &b).unwrap();
        let start = a.line_to_byte(2500);
        assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (start, start, start + 9));
    }
}
