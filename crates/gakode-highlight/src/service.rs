use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

use syntect::parsing::{ParseState, ScopeStack, SyntaxReference};

use crate::syntax::{self, Run};

const DOC_BYTE_LIMIT: usize = 256 * 1024;
const DOC_LINE_LIMIT: usize = 5_000;
const LINE_BYTE_LIMIT: usize = 2_048;
const LINE_LIMIT_SECS: u64 = 30;
const REDRAW_THROTTLE_MS: u64 = 50;
const SWEEP_INTERVAL: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Resolution {
    Fence(String),
    Path(String),
}

struct Progress {
    runs: Arc<Vec<Arc<[Run]>>>,
    complete: usize,
    state: Option<(ParseState, ScopeStack)>,
    poisoned: bool,
}

struct Doc {
    resolution: Resolution,
    text: String,
    lines: Vec<(usize, usize)>,
    progress: Mutex<Progress>,
}

impl fmt::Debug for Doc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Doc")
            .field("resolution", &self.resolution)
            .field("lines", &self.lines.len())
            .finish()
    }
}

impl Doc {
    fn fresh(resolution: Resolution, text: String, lines: Vec<(usize, usize)>) -> Doc {
        Doc {
            resolution,
            text,
            lines,
            progress: Mutex::new(Progress {
                runs: Arc::new(Vec::new()),
                complete: 0,
                state: None,
                poisoned: false,
            }),
        }
    }

    fn grown(resolution: Resolution, text: String, lines: Vec<(usize, usize)>, from: &Doc) -> Doc {
        let source = from.progress.lock().unwrap();
        let runs = source.runs.clone();
        let complete = source.complete;
        let state = source.state.clone();
        let poisoned = source.poisoned;
        drop(source);
        Doc {
            resolution,
            text,
            lines,
            progress: Mutex::new(Progress {
                runs,
                complete,
                state,
                poisoned,
            }),
        }
    }

    fn shrunk(resolution: Resolution, text: String, lines: Vec<(usize, usize)>, from: &Doc) -> Doc {
        let source = from.progress.lock().unwrap();
        let runs = source.runs.clone();
        let poisoned = source.poisoned;
        drop(source);
        Doc {
            resolution,
            text,
            lines,
            progress: Mutex::new(Progress {
                runs,
                complete: 0,
                state: None,
                poisoned,
            }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Code(Arc<Doc>);

impl Code {
    pub fn line(&self, index: usize) -> CodeLine {
        CodeLine {
            doc: self.0.clone(),
            line: index,
        }
    }

    pub(crate) fn for_path(path: &str, text: &str) -> Option<Code> {
        if path.is_empty() || text.is_empty() {
            return None;
        }
        let (body, lines) = prepare_text(text)?;
        acquire(
            Resolution::Path(path.to_string()),
            body,
            lines,
            false,
            Priority::Back,
        )
    }
}

#[derive(Clone)]
pub struct CodeLine {
    doc: Arc<Doc>,
    line: usize,
}

impl PartialEq for CodeLine {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.doc, &other.doc) && self.line == other.line
    }
}

impl fmt::Debug for CodeLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CodeLine").field(&self.line).finish()
    }
}

impl CodeLine {
    pub(crate) fn runs(&self) -> Arc<[Run]> {
        let guard = self.doc.progress.lock().unwrap();
        guard
            .runs
            .get(self.line)
            .cloned()
            .unwrap_or_else(|| Arc::from([]))
    }
}

/// `text` is sanitized; lines split on '\n'; one trailing '\n' is ignored.
pub fn code(info: &str, text: &str) -> Option<Code> {
    if info.is_empty() || text.is_empty() {
        return None;
    }
    let (body, lines) = prepare_text(text)?;
    acquire(
        Resolution::Fence(info.to_string()),
        body,
        lines,
        true,
        Priority::Front,
    )
}

fn prepare_text(text: &str) -> Option<(String, Vec<(usize, usize)>)> {
    let sanitized = gakode_core::sanitize(text);
    let trimmed = sanitized.strip_suffix('\n').unwrap_or(&sanitized);
    if trimmed.is_empty() || trimmed.len() > DOC_BYTE_LIMIT {
        return None;
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (i, b) in trimmed.bytes().enumerate() {
        if b == b'\n' {
            ranges.push((start, i));
            start = i + 1;
        }
    }
    ranges.push((start, trimmed.len()));
    if ranges.len() > DOC_LINE_LIMIT {
        return None;
    }
    Some((trimmed.to_string(), ranges))
}

#[derive(Clone, Copy)]
enum Priority {
    Front,
    Back,
}

type Bucket = Vec<Weak<Doc>>;

struct Registry {
    exact: HashMap<u64, Bucket>,
    by_resolution: HashMap<Resolution, Bucket>,
    inserts_since_sweep: usize,
}

impl Registry {
    fn new() -> Registry {
        Registry {
            exact: HashMap::new(),
            by_resolution: HashMap::new(),
            inserts_since_sweep: 0,
        }
    }
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::new()))
}

fn prune(bucket: &mut Bucket) {
    bucket.retain(|w| w.strong_count() > 0);
}

fn hash_key(resolution: &Resolution, text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    resolution.hash(&mut hasher);
    text.hash(&mut hasher);
    hasher.finish()
}

fn exact_lookup(reg: &mut Registry, resolution: &Resolution, text: &str) -> Option<Arc<Doc>> {
    let key = hash_key(resolution, text);
    let bucket = reg.exact.get_mut(&key)?;
    prune(bucket);
    let found = bucket
        .iter()
        .filter_map(Weak::upgrade)
        .find(|doc| doc.resolution == *resolution && doc.text.as_str() == text);
    if bucket.is_empty() {
        reg.exact.remove(&key);
    }
    found
}

/// Sweeps the whole registry every [`SWEEP_INTERVAL`] insertions instead of on
/// every call, so dead entries from resolutions that are never looked up again
/// (for example one-off diff hunks) do not grow the registry without bound.
fn maybe_sweep(reg: &mut Registry) {
    reg.inserts_since_sweep += 1;
    if reg.inserts_since_sweep < SWEEP_INTERVAL {
        return;
    }
    reg.inserts_since_sweep = 0;
    reg.exact.retain(|_, bucket| {
        prune(bucket);
        !bucket.is_empty()
    });
    reg.by_resolution.retain(|_, bucket| {
        prune(bucket);
        !bucket.is_empty()
    });
}

fn insert_exact(reg: &mut Registry, resolution: &Resolution, text: &str, arc: &Arc<Doc>) {
    let key = hash_key(resolution, text);
    let bucket = reg.exact.entry(key).or_default();
    prune(bucket);
    bucket.push(Arc::downgrade(arc));
    maybe_sweep(reg);
}

fn insert_by_resolution(reg: &mut Registry, resolution: &Resolution, arc: &Arc<Doc>) {
    let bucket = reg.by_resolution.entry(resolution.clone()).or_default();
    prune(bucket);
    bucket.push(Arc::downgrade(arc));
}

/// Scans live documents sharing `resolution` for a growth or shrink source, picking
/// the one with the longest text in common with `body`. `true` means `body` grows
/// from the returned document; `false` means it shrinks from it.
fn growth_candidate(
    reg: &mut Registry,
    resolution: &Resolution,
    body: &str,
) -> Option<(Arc<Doc>, bool)> {
    let bucket = reg.by_resolution.get_mut(resolution)?;
    prune(bucket);
    let mut best: Option<(Arc<Doc>, bool, usize)> = None;
    for weak in bucket.iter() {
        let Some(doc) = weak.upgrade() else { continue };
        let candidate = if body.starts_with(doc.text.as_str()) {
            Some((true, doc.text.len()))
        } else if doc.text.starts_with(body) {
            Some((false, body.len()))
        } else {
            None
        };
        let Some((grow, common)) = candidate else {
            continue;
        };
        if best.as_ref().is_none_or(|(_, _, len)| common > *len) {
            best = Some((doc, grow, common));
        }
    }
    if bucket.is_empty() {
        reg.by_resolution.remove(resolution);
    }
    best.map(|(doc, grow, _)| (doc, grow))
}

fn acquire(
    resolution: Resolution,
    body: String,
    lines: Vec<(usize, usize)>,
    allow_growth: bool,
    priority: Priority,
) -> Option<Code> {
    {
        let mut reg = registry().lock().unwrap();
        if let Some(doc) = exact_lookup(&mut reg, &resolution, &body) {
            return Some(Code(doc));
        }
    }

    if engine().lock().unwrap().off {
        return None;
    }

    if allow_growth {
        let found = {
            let mut reg = registry().lock().unwrap();
            growth_candidate(&mut reg, &resolution, &body)
        };
        if let Some((from, grow)) = found {
            let arc = if grow {
                Arc::new(Doc::grown(resolution.clone(), body, lines, &from))
            } else {
                Arc::new(Doc::shrunk(resolution.clone(), body, lines, &from))
            };
            {
                let mut reg = registry().lock().unwrap();
                insert_exact(&mut reg, &resolution, &arc.text, &arc);
                insert_by_resolution(&mut reg, &resolution, &arc);
            }
            if !enqueue(Arc::downgrade(&arc), priority) {
                return None;
            }
            return Some(Code(arc));
        }
    }

    let arc = Arc::new(Doc::fresh(resolution.clone(), body, lines));
    {
        let mut reg = registry().lock().unwrap();
        insert_exact(&mut reg, &resolution, &arc.text, &arc);
        if allow_growth {
            insert_by_resolution(&mut reg, &resolution, &arc);
        }
    }
    if !enqueue(Arc::downgrade(&arc), priority) {
        return None;
    }
    Some(Code(arc))
}

struct Engine {
    queue: VecDeque<Weak<Doc>>,
    busy: bool,
    off: bool,
    failures: u32,
    banned: HashSet<String>,
    supervisor_started: bool,
    generation: u64,
    current_syntax: Option<String>,
    heartbeat: Instant,
    last_redraw: Option<Instant>,
    redraw_pending: bool,
}

impl Engine {
    fn new() -> Engine {
        Engine {
            queue: VecDeque::new(),
            busy: false,
            off: false,
            failures: 0,
            banned: HashSet::new(),
            supervisor_started: false,
            generation: 0,
            current_syntax: None,
            heartbeat: Instant::now(),
            last_redraw: None,
            redraw_pending: false,
        }
    }
}

fn engine() -> &'static Mutex<Engine> {
    static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();
    ENGINE.get_or_init(|| Mutex::new(Engine::new()))
}

fn cv() -> &'static Condvar {
    static CV: OnceLock<Condvar> = OnceLock::new();
    CV.get_or_init(Condvar::new)
}

fn line_limit() -> Duration {
    #[cfg(feature = "testing")]
    if let Some(d) = *test_support::LINE_LIMIT_OVERRIDE.lock().unwrap() {
        return d;
    }
    Duration::from_secs(LINE_LIMIT_SECS)
}

#[cfg(feature = "testing")]
static REDRAW_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Requests a UI redraw. Under the `testing` feature this also counts calls, since
/// a test cannot otherwise observe whether a real request was issued (see
/// `test_support::redraw_calls`); both builds still make the real call.
fn redraw() {
    #[cfg(feature = "testing")]
    {
        REDRAW_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    gakode_tui::request_redraw();
}

/// Clears the pending-redraw flag and returns whether one was actually pending.
/// Does not request the redraw itself; pair with dropping the lock first, via
/// `flush_redraw` or by repeating that sequence inline.
fn take_pending_redraw(guard: &mut Engine) -> bool {
    if guard.redraw_pending {
        guard.redraw_pending = false;
        guard.last_redraw = Some(Instant::now());
        true
    } else {
        false
    }
}

/// Consumes the lock and only requests the redraw, if one was pending, after
/// releasing it. Taking the guard by value (instead of `&mut Engine`) makes it
/// impossible to flush the flag without also requesting the redraw.
fn flush_redraw(mut guard: MutexGuard<'_, Engine>) {
    let should = take_pending_redraw(&mut guard);
    drop(guard);
    if should {
        redraw();
    }
}

/// Turns the service off and wakes every `settle()` waiter. Also clears the queue,
/// since nothing will ever drain it again, and always redraws after releasing the
/// lock, whether or not a throttled redraw happened to be pending: this is the last
/// chance to show whatever finished before the second failure. Takes the lock by
/// value for the same reason as `flush_redraw`.
fn turn_off(mut guard: MutexGuard<'_, Engine>) {
    guard.off = true;
    guard.queue.clear();
    guard.busy = false;
    take_pending_redraw(&mut guard);
    cv().notify_all();
    drop(guard);
    redraw();
}

/// Pushes `weak` and, on the first call, spawns the supervisor thread. Returns
/// `false` (after turning the service off) if that spawn fails or the service was
/// already off.
fn enqueue(weak: Weak<Doc>, priority: Priority) -> bool {
    let mut guard = engine().lock().unwrap();
    if guard.off {
        return false;
    }
    match priority {
        Priority::Front => guard.queue.push_front(weak),
        Priority::Back => guard.queue.push_back(weak),
    }
    let need_start = !guard.supervisor_started;
    guard.supervisor_started = true;
    cv().notify_all();
    drop(guard);

    if !need_start {
        return true;
    }
    if thread::Builder::new()
        .name("gakode-highlight-supervisor".to_string())
        .spawn(supervisor_loop)
        .is_ok()
    {
        return true;
    }
    turn_off(engine().lock().unwrap());
    false
}

fn supervisor_loop() {
    loop {
        let mut guard = engine().lock().unwrap();
        loop {
            if guard.off {
                return;
            }
            if !guard.queue.is_empty() {
                break;
            }
            guard.busy = false;
            cv().notify_all();
            guard = cv().wait(guard).unwrap();
        }
        guard.busy = true;
        guard.current_syntax = None;
        guard.heartbeat = Instant::now();
        let generation = guard.generation;
        drop(guard);

        let handle = match thread::Builder::new()
            .name("gakode-highlight-worker".to_string())
            .spawn(move || worker_run(generation))
        {
            Ok(h) => h,
            Err(_) => {
                turn_off(engine().lock().unwrap());
                return;
            }
        };

        let mut failed = false;
        loop {
            thread::sleep(Duration::from_millis(20));
            if handle.is_finished() {
                if handle.join().is_err() {
                    failed = true;
                }
                break;
            }
            let age = engine().lock().unwrap().heartbeat.elapsed();
            if age > line_limit() {
                failed = true;
                break;
            }
        }

        let mut guard = engine().lock().unwrap();
        if failed {
            if let Some(name) = guard.current_syntax.take() {
                guard.banned.insert(name);
            }
            guard.failures += 1;
            guard.busy = false;
            // Bump the generation under the same lock that records the failure, so
            // an abandoned worker that wakes up later is stale immediately: there is
            // no window where `busy` is already false (letting settle() return) but
            // the old generation would still let it act.
            guard.generation = guard.generation.wrapping_add(1);
            if guard.failures >= 2 {
                turn_off(guard);
                return;
            }
            cv().notify_all();
            // Redraw now regardless of the throttle, so whatever lines finished
            // before this worker was abandoned become visible.
            guard.last_redraw = Some(Instant::now());
            guard.redraw_pending = false;
            drop(guard);
            redraw();
            continue;
        }
        guard.busy = false;
        cv().notify_all();
    }
}

fn worker_run(generation: u64) {
    loop {
        let weak = {
            let mut guard = engine().lock().unwrap();
            if guard.off || guard.generation != generation {
                return;
            }
            match guard.queue.pop_front() {
                Some(w) => w,
                None => {
                    flush_redraw(guard);
                    return;
                }
            }
        };
        let Some(doc) = weak.upgrade() else { continue };
        if Arc::strong_count(&doc) <= 1 {
            continue;
        }

        #[cfg(feature = "testing")]
        {
            let work = test_support::INJECTED_WORK.lock().unwrap().clone();
            if let Some(work) = work {
                work();
                return;
            }
        }

        process_doc(&doc, generation);
    }
}

fn resolve(resolution: &Resolution) -> Option<&'static SyntaxReference> {
    match resolution {
        Resolution::Fence(s) => syntax::resolve_fence(s),
        Resolution::Path(s) => syntax::resolve_path(s),
    }
}

fn is_banned(name: &str) -> bool {
    engine().lock().unwrap().banned.contains(name)
}

fn finish_without_highlight(doc: &Doc) {
    let mut guard = doc.progress.lock().unwrap();
    guard.complete = doc.lines.len();
}

/// Returns whether `generation` is still the one the supervisor is watching, and if
/// so records that this worker is about to work on `syntax_name` and refreshes the
/// heartbeat, all under one lock so a stale worker cannot act on either check.
fn begin_iteration(generation: u64, syntax_name: &str) -> bool {
    let mut guard = engine().lock().unwrap();
    if guard.off || guard.generation != generation {
        return false;
    }
    guard.current_syntax = Some(syntax_name.to_string());
    guard.heartbeat = Instant::now();
    true
}

fn generation_is_current(generation: u64) -> bool {
    let guard = engine().lock().unwrap();
    !guard.off && guard.generation == generation
}

fn maybe_redraw() {
    let mut guard = engine().lock().unwrap();
    let due = guard
        .last_redraw
        .is_none_or(|t| t.elapsed() >= Duration::from_millis(REDRAW_THROTTLE_MS));
    if due {
        guard.last_redraw = Some(Instant::now());
        guard.redraw_pending = false;
        drop(guard);
        redraw();
    } else {
        guard.redraw_pending = true;
    }
}

enum LineResult {
    Plain(Vec<Run>),
    Parsed(Vec<Run>, ParseState, ScopeStack),
    Errored,
}

fn parse_one_line(
    reference: &SyntaxReference,
    base_state: &ParseState,
    base_stack: &ScopeStack,
    raw_line: &str,
) -> LineResult {
    if raw_line.len() > LINE_BYTE_LIMIT {
        return LineResult::Plain(Vec::new());
    }
    let mut state = base_state.clone();
    let mut stack = base_stack.clone();
    match syntax::parse_line(&mut state, &mut stack, reference, raw_line) {
        Some(runs) => LineResult::Parsed(runs, state, stack),
        None => LineResult::Errored,
    }
}

fn store_run(slot: &mut Vec<Arc<[Run]>>, index: usize, runs: Vec<Run>) {
    let arc_runs: Arc<[Run]> = runs.into();
    if index < slot.len() {
        slot[index] = arc_runs;
    } else {
        slot.push(arc_runs);
    }
}

/// Commits the outcome of parsing one line: runs, `complete` and `state` are always
/// updated together under a single lock, so no reader ever observes `complete`
/// pointing past a line whose `state` has not been written yet.
fn commit_line(
    doc: &Doc,
    total: usize,
    start_line: usize,
    is_last: bool,
    base_state: &ParseState,
    base_stack: &ScopeStack,
    result: LineResult,
) {
    let mut guard = doc.progress.lock().unwrap();
    match result {
        LineResult::Errored => {
            let slot = Arc::make_mut(&mut guard.runs);
            store_run(slot, start_line, Vec::new());
            guard.complete = total;
            guard.poisoned = true;
        }
        LineResult::Plain(runs) => {
            let slot = Arc::make_mut(&mut guard.runs);
            store_run(slot, start_line, runs);
            if !is_last {
                guard.complete = start_line + 1;
                guard.state = Some((base_state.clone(), base_stack.clone()));
            }
        }
        LineResult::Parsed(runs, state, stack) => {
            let slot = Arc::make_mut(&mut guard.runs);
            store_run(slot, start_line, runs);
            if !is_last {
                guard.complete = start_line + 1;
                guard.state = Some((state, stack));
            }
        }
    }
}

fn process_doc(doc: &Arc<Doc>, generation: u64) {
    if !generation_is_current(generation) {
        return;
    }
    let Some(reference) = resolve(&doc.resolution) else {
        finish_without_highlight(doc);
        maybe_redraw();
        return;
    };
    if is_banned(&reference.name) {
        finish_without_highlight(doc);
        maybe_redraw();
        return;
    }

    let total = doc.lines.len();
    loop {
        if !begin_iteration(generation, &reference.name) {
            return;
        }
        if Arc::strong_count(doc) <= 1 {
            return;
        }

        let snapshot = {
            let guard = doc.progress.lock().unwrap();
            if guard.poisoned || guard.complete >= total {
                None
            } else {
                let state = guard
                    .state
                    .clone()
                    .unwrap_or_else(|| syntax::new_state(reference));
                Some((guard.complete, state))
            }
        };
        let Some((start_line, (base_state, base_stack))) = snapshot else {
            return;
        };

        let is_last = start_line + 1 == total;
        let (s, e) = doc.lines[start_line];
        let raw_line = &doc.text[s..e];
        let result = parse_one_line(reference, &base_state, &base_stack, raw_line);
        let errored = matches!(result, LineResult::Errored);

        if !generation_is_current(generation) {
            return;
        }
        commit_line(
            doc,
            total,
            start_line,
            is_last,
            &base_state,
            &base_stack,
            result,
        );

        if is_last || errored {
            heartbeat(generation);
            maybe_redraw();
            return;
        }
        heartbeat(generation);
    }
}

fn heartbeat(generation: u64) {
    let mut guard = engine().lock().unwrap();
    if guard.generation == generation {
        guard.heartbeat = Instant::now();
    }
}

/// Waits for the background queue to settle, for tests only.
#[cfg(any(test, feature = "testing"))]
pub fn settle() {
    let start = Instant::now();
    let mut guard = engine().lock().unwrap();
    loop {
        if guard.off {
            return;
        }
        if guard.queue.is_empty() && !guard.busy {
            return;
        }
        if start.elapsed() > Duration::from_secs(120) {
            panic!("gakode_highlight::settle timed out after 120s");
        }
        let (g, _) = cv().wait_timeout(guard, Duration::from_millis(50)).unwrap();
        guard = g;
    }
}

#[cfg(feature = "testing")]
pub mod test_support {
    use super::{Arc, Doc, Duration, Mutex, Priority, Resolution};

    pub(super) static LINE_LIMIT_OVERRIDE: Mutex<Option<Duration>> = Mutex::new(None);
    #[allow(clippy::type_complexity)]
    pub(super) static INJECTED_WORK: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
    static KEEPALIVE: Mutex<Vec<Arc<Doc>>> = Mutex::new(Vec::new());

    pub fn set_line_limit(duration: Duration) {
        *LINE_LIMIT_OVERRIDE.lock().unwrap() = Some(duration);
    }

    pub fn set_injected_work(work: impl Fn() + Send + Sync + 'static) {
        *INJECTED_WORK.lock().unwrap() = Some(Arc::new(work));
    }

    pub fn clear_injected_work() {
        *INJECTED_WORK.lock().unwrap() = None;
    }

    pub fn push_dummy_work() {
        let doc = Arc::new(Doc::fresh(
            Resolution::Path(format!("dummy-{}", KEEPALIVE.lock().unwrap().len())),
            "x".to_string(),
            vec![(0, 1)],
        ));
        super::enqueue(Arc::downgrade(&doc), Priority::Back);
        KEEPALIVE.lock().unwrap().push(doc);
    }

    /// Pushes a throwaway doc directly onto the queue without calling `enqueue`, so
    /// no supervisor/worker is started or woken by this call alone. For isolated,
    /// single-process tests of the supervisor/worker machinery itself.
    pub fn queue_push_dummy_silently() {
        let doc = Arc::new(Doc::fresh(
            Resolution::Path(format!("silent-dummy-{}", KEEPALIVE.lock().unwrap().len())),
            "x".to_string(),
            vec![(0, 1)],
        ));
        super::engine()
            .lock()
            .unwrap()
            .queue
            .push_back(Arc::downgrade(&doc));
        KEEPALIVE.lock().unwrap().push(doc);
    }

    pub fn queue_len() -> usize {
        super::engine().lock().unwrap().queue.len()
    }

    /// Runs the real worker loop with an explicit generation, for testing. A stale
    /// generation must return immediately without touching the queue.
    pub fn run_worker_with_generation(generation: u64) {
        super::worker_run(generation);
    }

    /// Count of redraw requests since the process started.
    pub fn redraw_calls() -> usize {
        super::REDRAW_CALLS.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const REQUIRED_LANGUAGES: &[(&str, &str)] = &[
        ("rust", "// c\nfn main() {}"),
        ("nix", "# c\n{ x = 1; }"),
        ("scala", "// c\nclass A"),
        ("java", "// c\nclass A {}"),
        ("haskell", "-- c\nmain = pure ()"),
        ("ts", "// c\nconst x = 1;"),
        ("tsx", "// c\nconst x = 1;"),
        ("js", "// c\nconst x = 1;"),
        ("vue", "<!-- c -->\n<template></template>"),
        ("python", "# c\nx = 1"),
        ("el", ";; c\n(f 1)"),
        ("sql", "-- c\nSELECT 1;"),
        ("sh", "# c\necho 1"),
        ("json", "{\n  \"a\": \"hello\"\n}"),
        ("yaml", "# c\na: 1"),
        ("toml", "# c\na = 1"),
        ("md", "<!-- c -->\n# h"),
    ];

    fn direct_parse(lang: &str, text: &str) {
        let reference = syntax::resolve_fence(lang)
            .unwrap_or_else(|| panic!("{lang} did not resolve to a bundled syntax"));
        let (mut state, mut stack) = syntax::new_state(reference);
        for line in text.split('\n') {
            let _ = syntax::parse_line(&mut state, &mut stack, reference, line);
        }
    }

    fn any_line_has_class(code: &Code, line_count: usize, wanted: &[crate::syntax::Class]) -> bool {
        (0..line_count).any(|i| {
            code.line(i)
                .runs()
                .iter()
                .any(|r| wanted.contains(&r.class))
        })
    }

    #[test]
    fn highlight_engine_proof_inputs_terminate() {
        let js_inputs: &[&str] = &[
            "{ type: \"a\" }\n/** x */",
            "x /*",
            "x = 1 /* c */",
            "var a = 1 /* c",
        ];
        let scala_inputs: &[&str] = &[
            "class A @+",
            "trait T @+",
            "type T = A @+",
            "class name @> x",
        ];

        let mut cases: Vec<(&str, String)> = Vec::new();
        for host in ["js", "html", "vue", "svelte", "php", "markdown"] {
            for input in js_inputs {
                cases.push((host, (*input).to_string()));
            }
        }
        for input in scala_inputs {
            cases.push(("scala", (*input).to_string()));
        }
        for input in scala_inputs {
            cases.push(("markdown", format!("# heading\n\n```scala\n{input}\n```\n")));
        }
        cases.push(("java", "/** <script> x /* */".to_string()));
        for (lang, text) in REQUIRED_LANGUAGES {
            cases.push((lang, (*text).to_string()));
        }

        for (lang, text) in cases {
            let (tx, rx) = mpsc::channel();
            let lang_owned = lang.to_string();
            thread::spawn(move || {
                direct_parse(&lang_owned, &text);
                let _ = tx.send(());
            });
            rx.recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("proof input hung: {lang}"));
        }
    }

    #[test]
    fn highlight_engine_all_required_languages_have_comment_or_string_class() {
        for (lang, text) in REQUIRED_LANGUAGES {
            let c = code(lang, text).unwrap_or_else(|| panic!("no handle for {lang}"));
            settle();
            assert!(
                any_line_has_class(
                    &c,
                    text.lines().count(),
                    &[crate::syntax::Class::Comment, crate::syntax::Class::String]
                ),
                "no comment/string class run for {lang}"
            );
        }
    }

    #[test]
    fn highlight_engine_unknown_and_empty_fence_stay_plain() {
        assert!(code("", "x").is_none());
        assert!(code("rust", "").is_none());
        let c = code("not-a-real-language", "plain text here").unwrap();
        settle();
        assert!(c.line(0).runs().is_empty());
    }

    #[test]
    fn highlight_engine_document_limits() {
        let huge_lines = "a\n".repeat(DOC_LINE_LIMIT + 1);
        assert!(code("limit-test-a", &huge_lines).is_none());
        let huge_bytes = "a".repeat(DOC_BYTE_LIMIT + 1);
        assert!(code("limit-test-b", &huge_bytes).is_none());
    }

    #[test]
    fn highlight_engine_line_limit_stays_plain() {
        let long_line = format!("// {}", "a".repeat(LINE_BYTE_LIMIT + 10));
        let text = format!("{long_line}\nshort");
        let c = code("rust", &text).unwrap();
        settle();
        assert!(c.line(0).runs().is_empty());
    }

    #[test]
    fn highlight_engine_utf8_and_tab_boundaries_are_valid() {
        let text = "// caf\u{e9}\tend";
        let c = code("rust", text).unwrap();
        settle();
        for run in c.line(0).runs().iter() {
            assert!(text.get(run.start..run.end).is_some());
        }
    }

    #[test]
    fn highlight_engine_growth_resumes_from_completed_lines() {
        let first = code("rust", "// growth marker one\nfn a() {}").unwrap();
        settle();
        assert!(!first.line(0).runs().is_empty());
        let first_complete = first.0.progress.lock().unwrap().complete;
        assert!(
            first_complete > 0,
            "line 0 must have completed before growing"
        );

        let grown = code("rust", "// growth marker one\nfn a() {}\nfn b() {}").unwrap();
        let grown_complete_on_creation = grown.0.progress.lock().unwrap().complete;
        assert!(
            grown_complete_on_creation >= first_complete,
            "growth must inherit `complete`, not restart from 0 \
             (first={first_complete}, grown={grown_complete_on_creation})"
        );

        settle();
        assert!(!grown.line(0).runs().is_empty());
        assert!(!grown.line(2).runs().is_empty());
    }

    #[test]
    fn highlight_engine_shrink_keeps_provisional_runs_then_settles() {
        let long = code("rust", "// shrink marker one\nfn a() {}\nfn b() {}").unwrap();
        settle();
        assert!(!long.line(1).runs().is_empty());
        let shrunk = code("rust", "// shrink marker one\nfn a() {}").unwrap();
        assert!(
            !shrunk.line(1).runs().is_empty(),
            "shrunk doc should start with the inherited provisional runs"
        );
        settle();
        assert!(!shrunk.line(1).runs().is_empty());
    }

    #[test]
    fn highlight_engine_growth_keeps_open_block_comment_on_later_lines() {
        let first = code("rust", "/* comment marker open\nstill inside comment one").unwrap();
        settle();
        assert!(
            any_line_has_class(&first, 2, &[crate::syntax::Class::Comment]),
            "the starting document must already show the open comment on line 1"
        );
        let first_complete = first.0.progress.lock().unwrap().complete;
        assert!(
            first_complete > 0,
            "line 0 must have completed before growing"
        );

        let grown = code(
            "rust",
            "/* comment marker open\nstill inside comment one\nand still inside comment two",
        )
        .unwrap();
        settle();
        for line in 1..3 {
            let runs = grown.line(line).runs();
            assert!(
                !runs.is_empty()
                    && runs
                        .iter()
                        .all(|r| r.class == crate::syntax::Class::Comment),
                "line {line} must stay entirely inside the open block comment after growth"
            );
        }
        drop(first);
    }

    #[test]
    fn highlight_engine_doc_grown_copies_complete_and_state_together() {
        let doc = Arc::new(Doc::fresh(
            Resolution::Path("grown-consistency-test".to_string()),
            "a\nb\nc".to_string(),
            vec![(0, 1), (2, 3), (4, 5)],
        ));
        {
            let mut guard = doc.progress.lock().unwrap();
            guard.complete = 2;
            guard.state = Some(syntax::new_state(syntax::resolve_fence("rust").unwrap()));
        }
        let grown = Doc::grown(
            Resolution::Path("grown-consistency-test".to_string()),
            "a\nb\nc\nd".to_string(),
            vec![(0, 1), (2, 3), (4, 5), (6, 7)],
            &doc,
        );
        let guard = grown.progress.lock().unwrap();
        assert_eq!(guard.complete, 2);
        assert!(
            guard.state.is_some(),
            "complete > 0 must never be paired with a missing state"
        );
    }

    #[test]
    fn highlight_engine_parse_error_poisons_the_rest_of_the_document() {
        let doc = Arc::new(Doc::fresh(
            Resolution::Path("parse-error-test".to_string()),
            "line0\nline1\nline2".to_string(),
            vec![(0, 5), (6, 11), (12, 17)],
        ));
        let reference = syntax::resolve_fence("rust").unwrap();
        let (state, stack) = syntax::new_state(reference);
        commit_line(
            &doc,
            3,
            0,
            false,
            &state,
            &stack,
            LineResult::Plain(Vec::new()),
        );
        {
            let guard = doc.progress.lock().unwrap();
            assert_eq!(guard.complete, 1);
            assert!(!guard.poisoned);
        }

        commit_line(&doc, 3, 1, false, &state, &stack, LineResult::Errored);
        {
            let guard = doc.progress.lock().unwrap();
            assert!(guard.poisoned, "a parse error must poison the document");
            assert_eq!(
                guard.complete, 3,
                "a parse error must mark every later line plain immediately"
            );
            assert!(guard.runs.get(1).is_none_or(|r| r.is_empty()));
        }

        let grown = Doc::grown(
            Resolution::Path("parse-error-test".to_string()),
            "line0\nline1\nline2\nline3".to_string(),
            vec![(0, 5), (6, 11), (12, 17), (18, 23)],
            &doc,
        );
        assert!(
            grown.progress.lock().unwrap().poisoned,
            "growth from a poisoned document must stay poisoned"
        );
    }

    // The throttled-redraw and stale-worker-generation regression tests live in
    // tests/engine_redraw.rs and tests/engine_stale_worker.rs: they inspect/mutate
    // the global engine (redraw counts, the raw queue, generations), which a
    // concurrently running test anywhere else in this crate's test binaries
    // (including diff.rs's and render.rs's own `settle()`-based tests) could
    // otherwise corrupt or be corrupted by. Running them in their own process is
    // the only isolation that also covers those other files, which this crate
    // does not own and cannot add a shared lock to.

    #[test]
    fn highlight_engine_registry_stays_bounded_after_many_drops() {
        let before = registry().lock().unwrap().exact.len();
        for i in 0..(SWEEP_INTERVAL * 2) {
            let text = format!("// registry bound marker {i}\nfn a() {{}}");
            let doc = Code::for_path(&format!("registry-bound-test-{i}.rs"), &text);
            drop(doc);
        }
        let _ = Code::for_path("registry-bound-test-final.rs", "// final\nfn z() {}");
        let after = registry().lock().unwrap().exact.len();
        assert!(
            after < before + SWEEP_INTERVAL,
            "registry should sweep dead entries instead of growing without bound: before={before} after={after}"
        );
    }
}
