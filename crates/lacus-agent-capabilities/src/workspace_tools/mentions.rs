//! The files an `@` mention offers in a Session's workspace, for the
//! `session.files.search` method: the index and ranking of the TUI's mention
//! picker (`crates/lacus-cli/src/ui/composer/mentions.rs`), so both clients offer
//! the same files in the same order. Only paths under the workspace root are
//! offered; a query that names a path outside it finds nothing.

use ignore::{WalkBuilder, WalkState};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 50;
const MAX_DEPTH: usize = 8;
const MAX_ENTRIES: usize = 50_000;
const WALK_BUDGET: Duration = Duration::from_secs(2);
/// A walked index is reused this long before the workspace is walked again.
const INDEX_TTL: Duration = Duration::from_secs(30);
/// How many workspace indexes stay cached; the least recently used is dropped.
const MAX_CACHED_WORKSPACES: usize = 16;

/// Directories never walked, wherever they are.
const SKIPPED: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "dist",
    "build",
    "out",
    "target",
    "vendor",
    "venv",
    ".venv",
    "__pycache__",
    "coverage",
    ".next",
    ".turbo",
    ".cache",
    "DerivedData",
    "Pods",
    "Library",
    ".Trash",
];

#[derive(Debug)]
struct Entry {
    /// Relative to the root, `/`-separated.
    rel: String,
    /// `rel` lowercased once, as every query compares it.
    lower: String,
    dir: bool,
    depth: usize,
}

/// One file or directory the query finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Relative to the workspace root, `/`-separated, with no trailing `/` on a directory.
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub dir: bool,
}

struct Cached {
    built: Instant,
    at: Instant,
    entries: Arc<Vec<Entry>>,
}

/// One walk thread's local entries, appended to the shared list once when the
/// thread finishes.
struct Collector<'a> {
    shared: &'a Mutex<Vec<Entry>>,
    local: Vec<Entry>,
}
impl Drop for Collector<'_> {
    fn drop(&mut self) {
        if self.local.is_empty() {
            return;
        }
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        shared.append(&mut self.local);
    }
}

#[derive(Default)]
struct Walked {
    entries: HashMap<PathBuf, Cached>,
    building: HashSet<PathBuf>,
}

/// Clears a root's `building` marker when its walk finishes or unwinds, so a
/// panic in one walk cannot leave waiters blocked forever.
struct BuildGuard {
    state: Arc<(Mutex<Walked>, Condvar)>,
    root: PathBuf,
    done: bool,
}

impl BuildGuard {
    fn new(state: Arc<(Mutex<Walked>, Condvar)>, root: &Path) -> Self {
        Self {
            state,
            root: root.to_path_buf(),
            done: false,
        }
    }

    fn finish(mut self, entries: Arc<Vec<Entry>>) {
        let (lock, ready) = &*self.state;
        let mut walked = lock.lock().unwrap_or_else(|error| error.into_inner());
        if !walked.entries.contains_key(&self.root) {
            while walked.entries.len() >= MAX_CACHED_WORKSPACES {
                let Some(oldest) = walked
                    .entries
                    .iter()
                    .min_by_key(|(_, cached)| cached.at)
                    .map(|(root, _)| root.clone())
                else {
                    break;
                };
                walked.entries.remove(&oldest);
            }
        }
        let now = Instant::now();
        walked.entries.insert(
            self.root.clone(),
            Cached {
                built: now,
                at: now,
                entries,
            },
        );
        self.done = true;
        walked.building.remove(&self.root);
        drop(walked);
        ready.notify_all();
    }
}

impl Drop for BuildGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let (lock, ready) = &*self.state;
        let mut walked = lock.lock().unwrap_or_else(|error| error.into_inner());
        walked.building.remove(&self.root);
        drop(walked);
        ready.notify_all();
    }
}

/// The walked indexes of the workspace roots, each reused for [`INDEX_TTL`].
pub struct MentionIndex {
    state: Arc<(Mutex<Walked>, Condvar)>,
}

impl Default for MentionIndex {
    fn default() -> Self {
        Self {
            state: Arc::new((Mutex::new(Walked::default()), Condvar::new())),
        }
    }
}

impl MentionIndex {
    fn entries(&self, root: &Path) -> Arc<Vec<Entry>> {
        let (lock, ready) = &*self.state;
        loop {
            let mut walked = lock.lock().unwrap();
            if let Some(cached) = walked.entries.get_mut(root) {
                let entries = cached.entries.clone();
                let fresh = cached.built.elapsed() < INDEX_TTL;
                cached.at = Instant::now();
                if fresh {
                    return entries;
                }
                if walked.building.insert(root.to_path_buf()) {
                    let state = self.state.clone();
                    let root = root.to_path_buf();
                    std::thread::spawn(move || {
                        let guard = BuildGuard::new(state, &root);
                        let entries = Arc::new(walk(&guard.root));
                        guard.finish(entries);
                    });
                }
                return entries;
            }
            if walked.building.insert(root.to_path_buf()) {
                drop(walked);
                let guard = BuildGuard::new(self.state.clone(), root);
                let entries = Arc::new(walk(root));
                guard.finish(entries.clone());
                return entries;
            }
            while walked.building.contains(root) && !walked.entries.contains_key(root) {
                walked = ready
                    .wait(walked)
                    .unwrap_or_else(|error| error.into_inner());
            }
            if let Some(cached) = walked.entries.get_mut(root) {
                cached.at = Instant::now();
                return cached.entries.clone();
            }
        }
    }

    /// The best `limit` matches of `query` under `root`, best first.
    pub fn search(&self, root: &Path, query: &str, limit: usize) -> Vec<Candidate> {
        if query.starts_with('~')
            || query.starts_with('/')
            || query.split('/').any(|part| part == "..")
        {
            return Vec::new();
        }
        if limit == 0 {
            return Vec::new();
        }
        let (prefix, name) = match query.rfind('/') {
            Some(at) => query.split_at(at + 1),
            None => ("", query),
        };
        let (prefix, name) = (prefix.to_lowercase(), name.to_lowercase());
        let hidden = name.starts_with('.');
        let entries = self.entries(root);
        let mut ranked: Vec<(i64, &Entry)> = Vec::new();
        for entry in entries.iter() {
            let Some(rest) = entry.lower.strip_prefix(prefix.as_str()) else {
                continue;
            };
            if rest.is_empty() || (!hidden && (rest.starts_with('.') || rest.contains("/."))) {
                continue;
            }
            let base = rest.rsplit('/').next().unwrap_or(rest);
            let score = match (score(&name, base), score(&name, rest)) {
                (Some(base), Some(path)) => (base + 50).max(path),
                (Some(base), None) => base + 50,
                (None, Some(path)) => path,
                (None, None) => continue,
            };
            ranked.push((score, entry));
        }
        fn rank_order(left: &(i64, &Entry), right: &(i64, &Entry)) -> std::cmp::Ordering {
            let ((a, x), (b, y)) = (left, right);
            b.cmp(a)
                .then_with(|| x.depth.cmp(&y.depth))
                .then_with(|| y.dir.cmp(&x.dir))
                .then_with(|| x.rel.cmp(&y.rel))
        }
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, rank_order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(rank_order);
        ranked
            .into_iter()
            .map(|(_, entry)| Candidate {
                relative_path: entry.rel.clone(),
                absolute_path: root.join(&entry.rel),
                dir: entry.dir,
            })
            .collect()
    }
}

/// Walks `root` breadth first, honouring ignore files, within the depth,
/// entry and time budget.
fn walk(root: &Path) -> Vec<Entry> {
    let started = Instant::now();
    let mut builder = WalkBuilder::new(root);
    builder
        .max_depth(Some(MAX_DEPTH))
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .parents(true)
        .follow_links(false)
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| SKIPPED.contains(&name))
        });
    let threads = std::thread::available_parallelism()
        .map(|count| count.get().min(8))
        .unwrap_or(4);
    builder.threads(threads);
    let entries = Mutex::new(Vec::new());
    let count = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    builder.build_parallel().run(|| {
        let mut collector = Collector {
            shared: &entries,
            local: Vec::new(),
        };
        let stopped = &stopped;
        let count = &count;
        let started = &started;
        let mut processed = 0usize;
        Box::new(move |entry| {
            processed += 1;
            if processed.is_multiple_of(256) && started.elapsed() >= WALK_BUDGET {
                stopped.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            if stopped.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            let Ok(rel) = entry.path().strip_prefix(root) else {
                return WalkState::Continue;
            };
            let Some(rel) = rel.to_str() else {
                return WalkState::Continue;
            };
            let rel = rel.replace(std::path::MAIN_SEPARATOR, "/");
            let entry = Entry {
                lower: rel.to_lowercase(),
                rel,
                dir: entry.file_type().is_some_and(|kind| kind.is_dir()),
                depth: entry.depth(),
            };
            if count.fetch_add(1, Ordering::Relaxed) >= MAX_ENTRIES {
                stopped.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            collector.local.push(entry);
            WalkState::Continue
        })
    });
    let mut entries = entries.into_inner().unwrap();
    entries.sort_by(|left, right| left.rel.cmp(&right.rel));
    entries
}

/// How well `query` matches `candidate`, both lowercased: an exact match, a
/// prefix, a substring, then the letters in order with few gaps. `None` for
/// no match; an empty query matches everything equally.
fn score(query: &str, candidate: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    if candidate == query {
        return Some(2000);
    }
    if candidate.len() < query.len() {
        return None;
    }
    if let Some(rest) = candidate.strip_prefix(query) {
        return Some(1500 - rest.chars().count() as i64);
    }
    if let Some(at) = candidate.find(query) {
        return Some(1200 - candidate[..at].chars().count() as i64);
    }
    let mut wanted = query.chars();
    let mut next = wanted.next();
    let mut count = 0i64;
    let mut gaps = 0i64;
    let mut last: Option<i64> = None;
    for (at, ch) in candidate.chars().enumerate() {
        let Some(want) = next else { break };
        if ch == want {
            if let Some(last) = last {
                gaps += at as i64 - last - 1;
            }
            last = Some(at as i64);
            count += 1;
            next = wanted.next();
        }
    }
    if next.is_some() || gaps > (count * 2).max(4) {
        return None;
    }
    Some(800 - gaps)
}
