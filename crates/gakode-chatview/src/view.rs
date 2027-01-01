use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;

use gakode_contracts::{
    AgentMode, AttentionBody, AttentionItem, ChatChange, ChatPush, ChatSnapshot, ChatState,
    ChatSummary, ClientRequest, ClientResponse, ClientResult, Decision, LiveEvent, LogBody,
    LogRecord, NewChat, NoticeLevel, Part, Push, QuestionOption, ServiceError, TermKind, TermOpen,
    ToolContent, ToolDisplay, ToolStatus,
};
use gakode_core::{
    AttentionId, CallId, ChatId, InputEvent, Key, KeyCode, Mods, MouseKind, ProjectId, TermId,
};
use gakode_highlight::{UnifiedRow, extend_tint, unified_line, unified_rows};
use gakode_tui::{
    Action, Capture, Cx, Handled, PickItem, Place, RenderCx, Theme, Then, View, ViewSpec,
};
use gakode_vim::{Access, Pos, TextBuffer, VimEvent, VimMode, graphemes};

use crate::attachment::{PendingImageState, Prepared, Raster, Source, prepare};
use crate::attention::{AttentionState, QuestionState};
use crate::keys::{ctrl_only, no_ctrl_alt_logo, no_mods};
use crate::paint;
use crate::prompt::Prompt;
use crate::transcript::{self, FoldId, ImageKey, LineKind, TLine};
use crate::wrap;

mod complete;
mod scroll;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Bracket(char),
    G,
}

struct RunningInfo {
    name: String,
    detail: String,
}

/// At most two image jobs (compose or thumbnail decode) run at once across every open
/// `ChatView`, via one process-wide semaphore. A thumbnail acquires on the UI side with
/// `try_acquire_owned` and skips this render pass if none is free; a compose job awaits one,
/// since an explicit attach must always finish.
fn image_job_semaphore() -> Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(2))).clone()
}

/// Held for a job's whole lifetime, including across its one `.await`, so a task aborted
/// mid-flight still releases its permit and wakes any waiting view exactly once, in that
/// order: the permit is dropped (released) first, then a redraw is requested. A redraw
/// requested before the permit is actually free would let another view's render find none
/// available and stay on its loading/fallback state.
struct PermitGuard(Option<OwnedSemaphorePermit>);

impl PermitGuard {
    fn new(permit: OwnedSemaphorePermit) -> Self {
        Self(Some(permit))
    }
}

impl Drop for PermitGuard {
    fn drop(&mut self) {
        drop(self.0.take());
        gakode_tui::request_redraw();
    }
}

/// At most this many decoded (or negative) rasters are kept per view, and at most this many
/// of the currently visible images are ever decoding or decoded at once; the rest show the
/// text fallback until something currently visible scrolls away.
const IMAGE_CACHE_CAP: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageJobKind {
    /// Identified by a staged-image id (see `ChatView::active_compose_id`), not a cache key:
    /// removing an image and attaching another must never let an in-flight result from the
    /// old one land in the new slot.
    Compose(u64),
    Thumbnail {
        key: ImageKey,
        generation: u64,
    },
}

struct ImageJobResult {
    kind: ImageJobKind,
    result: Result<Prepared, String>,
}

/// Tracks one in-flight `ChatSend` that included an image: unlike a text-only send, this
/// waits for a response before clearing anything, so a failure can be retried without
/// erasing the draft or the staged image, and a later edit survives if the draft no longer
/// matches `sent_text` verbatim. `image_id` is the staged image's id at send time, so an
/// accepted send only clears the chip if it is still that same image.
struct PendingSend {
    tag: u64,
    sent_text: String,
    image_id: Option<u64>,
}

pub struct ChatView {
    chat: ChatId,
    project: Option<ProjectId>,
    summary: Option<ChatSummary>,
    snapshot: Option<ChatSnapshot>,
    more_before: Option<u64>,
    live_text: String,
    live_reasoning: String,
    running: BTreeMap<CallId, RunningInfo>,
    expanded: HashSet<FoldId>,
    transcript: TextBuffer,
    tlines: Vec<TLine>,
    committed_line_count: usize,
    joined_text: String,
    committed_text_boundary: usize,
    /// Buffer (not `TLine`) lines of the committed text as of the last `rebuild_transcript`,
    /// since a reasoning, notice or compaction-summary `TLine` can hold several of them.
    committed_buffer_lines: usize,
    transcript_top: usize,
    /// Wrapped rows of line `transcript_top` hidden above the viewport.
    transcript_top_row: usize,
    /// Cell column that consecutive row motions try to stay in.
    transcript_goal: Option<usize>,
    mouse_drag: Option<scroll::MouseDrag>,
    pending: Option<Pending>,
    editing: bool,
    prompt: Prompt,
    attention_state: AttentionState,
    attention_state_for: Option<AttentionId>,
    pending_edit_path: Option<PathBuf>,
    pending_edit_tag: Option<u64>,
    pending_edit_term: Option<(TermId, PathBuf)>,
    pending_profile: Option<(u64, String)>,
    pending_add_file: Option<(u64, String)>,
    watch_tag: Option<u64>,
    history_tag: Option<u64>,
    history_failed: bool,
    cols: u16,
    transcript_rows: u16,
    prompt_rows: u16,
    generation: u64,
    image_tx: mpsc::Sender<ImageJobResult>,
    image_rx: mpsc::Receiver<ImageJobResult>,
    compose_job: Option<JoinHandle<()>>,
    next_compose_id: u64,
    active_compose_id: Option<u64>,
    thumbnail_jobs: HashMap<ImageKey, JoinHandle<()>>,
    raster_cache: HashMap<ImageKey, Option<Raster>>,
    raster_cache_order: VecDeque<ImageKey>,
    enlarged: Option<ImageKey>,
    pending_send: Option<PendingSend>,
    approval_diff: Vec<UnifiedRow>,
    completion: Option<complete::Completion>,
    pending_files: Option<complete::PendingFiles>,
    #[cfg(test)]
    committed_rebuilds: usize,
}

/// Fold headers are cut at the edge instead of wrapped, so each action takes one row.
fn line_row_starts(line: &TLine, width: u16) -> Vec<usize> {
    if line.kind == LineKind::ToolFold {
        vec![0]
    } else {
        wrap::row_starts(&line.text, width)
    }
}

impl ChatView {
    pub fn new(chat: ChatId) -> Self {
        let (image_tx, image_rx) = mpsc::channel(32);
        Self {
            chat,
            project: None,
            summary: None,
            snapshot: None,
            more_before: None,
            live_text: String::new(),
            live_reasoning: String::new(),
            running: BTreeMap::new(),
            expanded: HashSet::new(),
            transcript: TextBuffer::new(Access::ReadOnly),
            tlines: Vec::new(),
            committed_line_count: 0,
            joined_text: String::new(),
            committed_text_boundary: 0,
            committed_buffer_lines: 0,
            transcript_top: 0,
            transcript_top_row: 0,
            transcript_goal: None,
            mouse_drag: None,
            pending: None,
            editing: false,
            prompt: Prompt::new(),
            attention_state: AttentionState::new(),
            attention_state_for: None,
            pending_edit_path: None,
            pending_edit_tag: None,
            pending_edit_term: None,
            pending_profile: None,
            pending_add_file: None,
            watch_tag: None,
            history_tag: None,
            history_failed: false,
            cols: 80,
            transcript_rows: 20,
            prompt_rows: 3,
            generation: 0,
            image_tx,
            image_rx,
            compose_job: None,
            next_compose_id: 0,
            active_compose_id: None,
            thumbnail_jobs: HashMap::new(),
            raster_cache: HashMap::new(),
            raster_cache_order: VecDeque::new(),
            enlarged: None,
            pending_send: None,
            approval_diff: Vec::new(),
            completion: None,
            pending_files: None,
            #[cfg(test)]
            committed_rebuilds: 0,
        }
    }

    /// An attention item belongs here either directly, or because this is the root chat of the
    /// sub-agent chat it was raised in (IF-07: approvals and questions surface in the root chat).
    fn matches_chat(&self, item: &AttentionItem) -> bool {
        item.chat == self.chat || item.root_chat == self.chat
    }

    fn current_attention<'a>(&self, cx: &'a Cx) -> Option<&'a AttentionItem> {
        cx.overview()
            .attention
            .iter()
            .filter(|item| self.matches_chat(item))
            .min_by_key(|item| item.at)
    }

    fn current_attention_owned(&self, cx: &RenderCx) -> Option<AttentionItem> {
        cx.overview
            .attention
            .iter()
            .filter(|item| self.matches_chat(item))
            .min_by_key(|item| item.at)
            .cloned()
    }

    fn pending_count(&self, cx: &RenderCx) -> usize {
        cx.overview
            .attention
            .iter()
            .filter(|item| self.matches_chat(item))
            .count()
    }

    fn project_root(&self, cx: &Cx) -> PathBuf {
        cx.overview()
            .projects
            .iter()
            .find(|p| Some(&p.id) == self.project.as_ref())
            .map(|p| p.root.clone())
            .unwrap_or_default()
    }

    fn apply_area(&mut self, cols: u16, rows: u16) {
        self.set_cols(cols);
        let prompt_text_rows = self.wrapped_prompt(cols).0.len();
        let (transcript_rows, prompt_rows) =
            layout_heights_without_attention(rows, prompt_text_rows);
        self.transcript_rows = transcript_rows;
        self.prompt_rows = prompt_rows;
        self.sync_transcript_view();
    }

    /// Awaits a semaphore permit (a compose job must always finish, so it does not use the
    /// non-blocking path thumbnails use), then prepares `source` and reports under `id`. The
    /// permit is held in a guard across the whole job, including an abort, so it is always
    /// released before the one redraw it triggers (see `PermitGuard`).
    fn spawn_compose_job(&self, source: Source, id: u64) -> JoinHandle<()> {
        let tx = self.image_tx.clone();
        let semaphore = image_job_semaphore();
        tokio::spawn(async move {
            let Ok(permit) = semaphore.acquire_owned().await else {
                return;
            };
            let _permit = PermitGuard::new(permit);
            let result = prepare(source).await;
            let _ = tx
                .send(ImageJobResult {
                    kind: ImageJobKind::Compose(id),
                    result,
                })
                .await;
        })
    }

    /// Allocates a fresh id for a newly staged image and starts preparing it; used by every
    /// path that stages one (explicit attach, clipboard, pasted path).
    fn start_compose_job(&mut self, source: Source) {
        self.next_compose_id = self.next_compose_id.wrapping_add(1);
        let id = self.next_compose_id;
        self.active_compose_id = Some(id);
        self.compose_job = Some(self.spawn_compose_job(source, id));
    }

    /// Drained on every draw and input, never inside rendering itself: this only reads an
    /// already-computed channel, no I/O. A compose result for any id but the currently staged
    /// one is dropped (the image was removed or replaced while it was in flight); a thumbnail
    /// result from a superseded generation (a reset since the job started) is dropped too.
    fn drain_image_jobs(&mut self) {
        let protected = self.protected_image_keys();
        while let Ok(msg) = self.image_rx.try_recv() {
            match msg.kind {
                ImageJobKind::Compose(id) => {
                    if Some(id) == self.active_compose_id {
                        self.compose_job = None;
                        self.prompt.resolve_attach(msg.result);
                    }
                }
                ImageJobKind::Thumbnail { key, generation } => {
                    if generation != self.generation {
                        continue;
                    }
                    self.thumbnail_jobs.remove(&key);
                    let raster = msg.result.ok().and_then(|prepared| prepared.raster);
                    self.cache_raster(key, raster, &protected);
                }
            }
        }
    }

    /// Every currently visible image key, plus the enlarged one if any: these may never be
    /// evicted from `raster_cache` to make room for another visible image.
    fn protected_image_keys(&self) -> Vec<ImageKey> {
        let mut keys = self.visible_image_keys();
        if let Some(key) = self.enlarged
            && !keys.contains(&key)
        {
            keys.push(key);
        }
        keys
    }

    /// Bounded to `IMAGE_CACHE_CAP` entries, including negative (`None`) results so a failed
    /// decode is never retried every render pass. Eviction never removes a `protected` key;
    /// if every cached entry is protected, the new result is dropped rather than growing past
    /// the cap or displacing something still on screen.
    fn cache_raster(&mut self, key: ImageKey, raster: Option<Raster>, protected: &[ImageKey]) {
        if let std::collections::hash_map::Entry::Occupied(mut existing) =
            self.raster_cache.entry(key)
        {
            existing.insert(raster);
            return;
        }
        if self.raster_cache_order.len() >= IMAGE_CACHE_CAP {
            let Some(pos) = self
                .raster_cache_order
                .iter()
                .position(|cached| !protected.contains(cached))
            else {
                return;
            };
            let victim = self.raster_cache_order.remove(pos).expect("pos is valid");
            self.raster_cache.remove(&victim);
        }
        self.raster_cache_order.push_back(key);
        self.raster_cache.insert(key, raster);
    }

    /// Every distinct image key with at least one row inside the current transcript
    /// viewport, in order of first appearance; a caption scrolled just above the viewport
    /// must not stop its body rows below it from loading.
    fn visible_image_keys(&self) -> Vec<ImageKey> {
        let start = self.transcript_top.min(self.tlines.len());
        let end =
            (self.transcript_top + self.transcript_rows.max(1) as usize).min(self.tlines.len());
        let mut keys = Vec::new();
        for line in &self.tlines[start..end] {
            if let Some((key, _)) = line.image
                && !keys.contains(&key)
            {
                keys.push(key);
            }
        }
        keys
    }

    /// Starts a decode for every visible image not already cached or in flight, up to
    /// `IMAGE_CACHE_CAP` active (cached or in-flight) among those currently visible; any
    /// beyond that show the text fallback instead of being retried every render. Skipped
    /// entirely while a compose job is loading, so intake is never starved by thumbnails
    /// competing for the same two job slots. A permit is acquired here, non-blocking, before
    /// the payload is cloned; if none is free the key is simply retried on a later render.
    fn ensure_visible_images_decoding(&mut self) {
        if matches!(
            self.prompt.pending_image.as_ref().map(|image| &image.state),
            Some(PendingImageState::Loading)
        ) {
            return;
        }
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let records = snapshot.records.as_slice();
        let visible = self.visible_image_keys();
        let mut active = visible
            .iter()
            .filter(|key| {
                self.raster_cache.contains_key(key) || self.thumbnail_jobs.contains_key(key)
            })
            .count();
        for key in visible {
            if self.raster_cache.contains_key(&key) || self.thumbnail_jobs.contains_key(&key) {
                continue;
            }
            if active >= IMAGE_CACHE_CAP {
                continue;
            }
            let Some((media_type, data)) = transcript::image_at(records, key) else {
                continue;
            };
            let Ok(permit) = image_job_semaphore().try_acquire_owned() else {
                continue;
            };
            let source = Source::Part {
                media_type: media_type.to_string(),
                data: data.to_string(),
            };
            let generation = self.generation;
            let tx = self.image_tx.clone();
            // Built before `spawn`, not as the task's first statement: a task aborted before
            // its first poll still drops this guard (releasing the permit, then redrawing),
            // whereas a bare permit moved in would be dropped by the abort with no redraw.
            let guard = PermitGuard::new(permit);
            let handle = tokio::spawn(async move {
                let _guard = guard;
                let result = prepare(source).await;
                let _ = tx
                    .send(ImageJobResult {
                        kind: ImageJobKind::Thumbnail { key, generation },
                        result,
                    })
                    .await;
            });
            self.thumbnail_jobs.insert(key, handle);
            active += 1;
        }
    }

    /// Bumps the generation so a still-running or already-completed-but-undrained thumbnail
    /// result is discarded on arrival, and aborts every thumbnail decode; called on `Reset`,
    /// which must drop only transcript previews. The compose job belongs to the draft, not
    /// the transcript, and is left running so an attach in progress can still finish. An
    /// abort only signals cancellation; `PermitGuard` requests the redraw once the aborted
    /// task's permit is actually released, so this does not request one itself.
    fn invalidate_preview_jobs(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        for (_, handle) in self.thumbnail_jobs.drain() {
            handle.abort();
        }
    }

    /// Aborts the compose job too and clears its id, so no stale result can ever resolve
    /// into a dropped view; used only by `View::close`. See `invalidate_preview_jobs` for why
    /// this requests no redraw itself.
    fn abort_compose_job(&mut self) {
        self.active_compose_id = None;
        if let Some(handle) = self.compose_job.take() {
            handle.abort();
        }
    }

    fn image_slot_occupied(&self) -> bool {
        self.prompt.pending_image.is_some()
    }

    fn remove_first_notice(cx: &mut Cx) {
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text: "Remove the current image first (e x)".into(),
        });
    }

    /// `chat.attach-image`: reuses the existing `Action::Prompt` path-entry idiom (same as
    /// `rename`/`add_file`), returning a view-local `Action::Message` once the prompt closes.
    /// The actual single-slot check is `Prompt::begin_attach_path`'s, in `message()` below;
    /// this one just avoids popping the prompt float for an attach that is certain to be
    /// rejected.
    fn attach_image_via_path(&mut self, cx: &mut Cx) {
        if self.image_slot_occupied() {
            Self::remove_first_notice(cx);
            return;
        }
        cx.act(Action::Prompt {
            label: "Attach image (path)".into(),
            initial: String::new(),
            run: Box::new(|path| {
                vec![Action::Message {
                    value: serde_json::json!({ "attach_image_path": path }),
                }]
            }),
        });
    }

    fn request_attach_image_path(&mut self, cx: &mut Cx, path: String) {
        if !self.prompt.begin_attach_path(path.clone()) {
            Self::remove_first_notice(cx);
            return;
        }
        self.start_compose_job(Source::Path(path));
    }

    /// `chat.paste-image`: the one Wayland clipboard path; the media type is always
    /// `image/png`, matching `attachment::prepare_clipboard`.
    fn paste_image_from_clipboard(&mut self, cx: &mut Cx) {
        if !self.prompt.begin_attach_clipboard() {
            Self::remove_first_notice(cx);
            return;
        }
        self.start_compose_job(Source::Clipboard);
    }

    /// `chat.remove-image`.
    fn remove_image(&mut self) {
        self.prompt.remove_image();
        self.active_compose_id = None;
        if let Some(handle) = self.compose_job.take() {
            handle.abort();
        }
    }

    /// Starts preparing a pasted image path the same way an explicit attach would, so it
    /// never sits in `Loading` forever; a no-op if `Prompt::paste` did not stage a new image
    /// (plain or multiline text, or a slot already occupied). Takes no `Cx`, so it is directly
    /// testable without going through the input event plumbing.
    fn handle_pasted_text(&mut self, text: &str) {
        let had_image = self.prompt.pending_image.is_some();
        self.prompt.paste(text);
        if !had_image
            && let Some(path) = self
                .prompt
                .pending_image
                .as_ref()
                .map(|image| image.path.clone())
        {
            self.start_compose_job(Source::Path(path));
        }
    }

    /// Pasted text goes to the free-text answer being typed, otherwise to the prompt, which it
    /// opens when needed.
    fn handle_paste(&mut self, text: &str, cx: &mut Cx) {
        if self.enlarged.is_some() {
            return;
        }
        // Most terminals send the line breaks of a bracketed paste as carriage returns.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = gakode_core::sanitize(&text);
        if !self.editing {
            if let Some(item) = self.current_attention(cx).cloned() {
                self.sync_attention_state(&item);
                if let QuestionState::Freeform { text: answer } = &mut self.attention_state.question
                {
                    answer.push_str(&text);
                    return;
                }
            }
            self.editing = true;
            self.prompt.press(KeyCode::Char('a'));
        }
        self.handle_pasted_text(&text);
    }

    /// Scrolls by the least amount that shows the cursor's row, never past the last row.
    fn sync_transcript_view(&mut self) {
        if self.transcript.cursor().line != 0 {
            self.history_failed = false;
        }
        let cursor = self.cursor_row();
        let mut top = self.top_row();
        if cursor < top {
            top = cursor;
        } else if cursor > self.bottom_row() {
            top = self.step_up(cursor, self.page() - 1);
        }
        self.set_top_row(top.min(self.max_top_row()));
    }

    fn rebuild_transcript(&mut self) {
        let was_at_bottom = self.follows_bottom();
        let old_cursor = self.transcript.cursor();
        let records: &[LogRecord] = self
            .snapshot
            .as_ref()
            .map(|s| s.records.as_slice())
            .unwrap_or(&[]);
        let built = transcript::build(records, "", "", &self.expanded);
        self.committed_line_count = built.lines.len();
        self.joined_text = built.text;
        self.committed_text_boundary = self.joined_text.len();
        self.committed_buffer_lines = if self.joined_text.is_empty() {
            0
        } else {
            self.joined_text.matches('\n').count() + 1
        };
        // Held until the live suffix below has been rebuilt on top of the new committed
        // lines: dropping the old `CodeLine` handles first would make `code()` miss its
        // live-growth cache for text it is still highlighting, so it would restart plain.
        let stale = std::mem::replace(&mut self.tlines, built.lines);
        #[cfg(test)]
        {
            self.committed_rebuilds += 1;
        }
        self.finish_transcript_refresh(was_at_bottom, old_cursor, false);
        drop(stale);
    }

    fn refresh_live_suffix(&mut self) {
        let old_cursor = self.transcript.cursor();
        let was_at_bottom = self.follows_bottom();
        // See `rebuild_transcript`: the truncated live suffix must stay alive until
        // `finish_transcript_refresh` has rebuilt it, or its code handles are lost.
        let stale = self.tlines.split_off(self.committed_line_count);
        self.joined_text.truncate(self.committed_text_boundary);
        self.finish_transcript_refresh(was_at_bottom, old_cursor, true);
        drop(stale);
    }

    /// `use_tail` is set only by `refresh_live_suffix`, whose committed prefix is by
    /// construction unchanged since the last `rebuild_transcript`; `rebuild_transcript`
    /// itself always rebuilds the whole buffer, since the committed text just changed.
    fn finish_transcript_refresh(&mut self, was_at_bottom: bool, old_cursor: Pos, use_tail: bool) {
        transcript::append_live_lines(
            &mut self.tlines,
            &mut self.joined_text,
            &self.live_text,
            &self.live_reasoning,
        );
        for (call, info) in &self.running {
            let detail = gakode_core::sanitize(&info.detail).replace('\n', " ");
            let line = format!("⏵ {} {detail}", info.name);
            transcript::append_running_line(&mut self.tlines, &mut self.joined_text, call, line);
        }

        if use_tail && self.committed_text_boundary != 0 {
            let tail = self.joined_text.get(self.committed_text_boundary + 1..);
            self.transcript
                .refresh_tail(self.committed_buffer_lines, tail);
        } else {
            self.transcript.refresh_text(&self.joined_text);
        }
        if was_at_bottom {
            self.move_to_bottom();
        } else {
            self.transcript.set_cursor(old_cursor);
        }
        self.sync_transcript_view();
    }

    fn apply_history(&mut self, records: Vec<LogRecord>) {
        // Continuation and overlap are tracked by seq, not `at`: a page's own records are
        // dropped up to whatever seq this view already has, so a repeated or non-advancing
        // page (including an outright empty one) clears `more_before` instead of looping,
        // and a genuinely older page can never duplicate what is already shown.
        let existing_first_seq = self
            .snapshot
            .as_ref()
            .and_then(|s| s.records.first())
            .map(|r| r.seq);
        let mut incoming = records;
        if let Some(existing_first_seq) = existing_first_seq {
            incoming.retain(|r| r.seq < existing_first_seq);
        }
        let Some(first) = incoming.first() else {
            self.more_before = None;
            return;
        };
        self.more_before = Some(first.seq);
        if let Some(snapshot) = &mut self.snapshot {
            let mut combined = incoming;
            combined.append(&mut snapshot.records);
            snapshot.records = combined;
        }
        // Prepending shifts every existing line down by however many new lines the older
        // page added; re-anchor the cursor and viewport on the same content instead of
        // letting the generic bottom/top rule in `rebuild_transcript` snap to the new top.
        let old_cursor = self.transcript.cursor();
        let old_anchor = self.transcript.visual_anchor();
        let old_top = self.transcript_top;
        let old_line_count = self.tlines.len();
        self.rebuild_transcript();
        let delta = self.tlines.len().saturating_sub(old_line_count);
        if delta > 0 {
            let shifted = |pos: Pos| Pos {
                line: pos.line + delta,
                ..pos
            };
            match old_anchor {
                Some(anchor) => self.transcript.select(
                    self.transcript.mode(),
                    shifted(anchor),
                    shifted(old_cursor),
                ),
                None => self.transcript.set_cursor(shifted(old_cursor)),
            }
            self.transcript_top = old_top + delta;
            self.sync_transcript_view();
        }
    }

    fn apply_record_push(&mut self, record: &LogRecord) {
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.records.push(record.clone());
        }
        if let LogBody::Message { message, .. } = &record.body {
            for part in &message.parts {
                if let Part::ToolOutput { call_id, .. } = part {
                    self.running.remove(call_id);
                }
            }
        }
        if matches!(record.body, LogBody::Message { .. }) {
            self.live_text.clear();
            self.live_reasoning.clear();
        }
        if matches!(
            record.body,
            LogBody::TurnStarted { .. } | LogBody::Changed { .. }
        ) {
            self.refresh_live_suffix();
        } else {
            self.rebuild_transcript();
        }
    }

    fn apply_live_push(&mut self, event: &LiveEvent) {
        match event {
            LiveEvent::TextDelta { text } => self.live_text.push_str(text),
            LiveEvent::ReasoningDelta { text } => self.live_reasoning.push_str(text),
            LiveEvent::StepReset => {
                self.live_text.clear();
                self.live_reasoning.clear();
            }
            LiveEvent::ToolRunning { call, name, detail } => {
                self.running.insert(
                    call.clone(),
                    RunningInfo {
                        name: name.clone(),
                        detail: detail.clone(),
                    },
                );
            }
            LiveEvent::ToolProgress { call, text } => {
                if let Some(info) = self.running.get_mut(call) {
                    info.detail = text.clone();
                }
            }
            _ => {}
        }
        self.refresh_live_suffix();
    }

    /// A failed page is not retried merely because an unrelated key leaves the cursor pinned
    /// at line 0 (`history_failed`, cleared by `handle_transcript_key` on an explicit "k" or
    /// "g g" at the top, or by the cursor actually moving away): the user must ask again.
    fn maybe_load_more_history(&mut self, cx: &mut Cx) {
        if self.history_tag.is_some() || self.transcript.cursor().line != 0 || self.history_failed {
            return;
        }
        let Some(before) = self.more_before else {
            return;
        };
        self.history_tag = Some(cx.request(ClientRequest::ChatHistory {
            chat: self.chat.clone(),
            before,
        }));
    }

    fn decide(&mut self, cx: &mut Cx, id: &AttentionId, decision: Decision) {
        cx.request(ClientRequest::Decide {
            id: id.clone(),
            decision,
        });
    }

    fn approve_all(&mut self, cx: &mut Cx) {
        let ids: Vec<AttentionId> = cx
            .overview()
            .attention
            .iter()
            .filter(|item| {
                self.matches_chat(item) && matches!(item.body, AttentionBody::Approval { .. })
            })
            .map(|item| item.id.clone())
            .collect();
        for id in ids {
            self.decide(cx, &id, Decision::Allow);
        }
    }

    fn decide_first(&mut self, cx: &mut Cx, decision: Decision) {
        if let Some(id) = self.current_attention(cx).map(|item| item.id.clone()) {
            self.decide(cx, &id, decision);
        }
    }

    /// Resets to match a newly-shown item; a free-text-only question (no options) starts
    /// directly in Freeform, since there is nothing to select from.
    fn sync_attention_state(&mut self, item: &AttentionItem) {
        if self.attention_state_for.as_ref() == Some(&item.id) {
            return;
        }
        self.attention_state_for = Some(item.id.clone());
        self.approval_diff = match &item.body {
            AttentionBody::Approval {
                preview: Some(ToolDisplay::Diff { path, unified }),
                ..
            } => unified_rows(path, &transcript::diff_lines(unified)),
            _ => Vec::new(),
        };
        match &item.body {
            AttentionBody::Question {
                options,
                allow_freeform,
                ..
            } if options.is_empty() && *allow_freeform => {
                self.attention_state.question = QuestionState::Freeform {
                    text: String::new(),
                };
            }
            _ => self.attention_state.reset(),
        }
    }

    fn stop_turn(&mut self, cx: &mut Cx) {
        cx.act(Action::Request {
            req: ClientRequest::ChatCancel {
                chat: self.chat.clone(),
            },
            then: Then::Nothing,
        });
    }

    fn rename(&mut self, cx: &mut Cx) {
        let chat = self.chat.clone();
        let initial = self
            .summary
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_default();
        cx.act(Action::Prompt {
            label: "Rename chat".into(),
            initial,
            run: Box::new(move |title| {
                vec![Action::Request {
                    req: ClientRequest::ChatUpdate {
                        chat: chat.clone(),
                        change: ChatChange::Title { title },
                    },
                    then: Then::Nothing,
                }]
            }),
        });
    }

    fn delete(&mut self, cx: &mut Cx, and_new: bool) {
        cx.act(Action::Confirm {
            text: "Delete this chat?".into(),
            yes: delete_actions(self.chat.clone(), self.project.clone(), and_new),
        });
    }

    /// Also used by `/profile`. `pick_profile` reaches this through `message()` (not a direct
    /// `Action::Request`) so a response of `ServiceError::EngineChange` can be caught and
    /// turned into a new-chat offer; `run_builtin` calls it directly.
    fn set_profile(&mut self, profile: String, cx: &mut Cx) {
        let tag = cx.request(ClientRequest::ChatUpdate {
            chat: self.chat.clone(),
            change: ChatChange::Profile {
                profile: profile.clone(),
            },
        });
        self.pending_profile = Some((tag, profile));
    }

    fn pick_profile(&mut self, cx: &mut Cx) {
        let items = cx
            .catalog()
            .profiles
            .iter()
            .map(|profile| {
                let profile = profile.clone();
                PickItem {
                    label: profile.clone(),
                    detail: String::new(),
                    // Routed through message() (not a direct Action::Request) so a response of
                    // ServiceError::EngineChange can be caught and turned into a new-chat offer.
                    actions: vec![Action::Message {
                        value: serde_json::json!({ "set_profile": profile }),
                    }],
                }
            })
            .collect();
        cx.act(Action::Pick {
            title: "Profile".into(),
            items,
        });
    }

    fn pick_agent(&mut self, cx: &mut Cx) {
        let chat = self.chat.clone();
        let items = cx
            .catalog()
            .agents
            .iter()
            .filter(|agent| agent.mode == AgentMode::Primary)
            .map(|agent| {
                let chat = chat.clone();
                let agent_name = agent.name.clone();
                PickItem {
                    label: agent.name.clone(),
                    detail: agent.description.clone(),
                    actions: vec![Action::Request {
                        req: ClientRequest::ChatUpdate {
                            chat,
                            change: ChatChange::Agent { agent: agent_name },
                        },
                        then: Then::Nothing,
                    }],
                }
            })
            .collect();
        cx.act(Action::Pick {
            title: "Agent".into(),
            items,
        });
    }

    fn next_agent(&mut self, cx: &mut Cx) {
        let Some(summary) = &self.summary else {
            return;
        };
        let names: Vec<String> = cx
            .catalog()
            .agents
            .iter()
            .filter(|agent| agent.mode == AgentMode::Primary)
            .map(|agent| agent.name.clone())
            .collect();
        if names.is_empty() {
            return;
        }
        let idx = names
            .iter()
            .position(|name| name == &summary.agent)
            .unwrap_or(0);
        let next = names[(idx + 1) % names.len()].clone();
        cx.act(Action::Request {
            req: ClientRequest::ChatUpdate {
                chat: self.chat.clone(),
                change: ChatChange::Agent { agent: next },
            },
            then: Then::Nothing,
        });
    }

    fn toggle_auto_edit(&mut self, cx: &mut Cx) {
        let Some(summary) = &self.summary else {
            return;
        };
        let on = !summary.auto_edit;
        let jailed = self.jailed(cx);
        cx.act(auto_edit_action(self.chat.clone(), on, jailed));
    }

    fn toggle_allow_all(&mut self, cx: &mut Cx) {
        let Some(summary) = &self.summary else {
            return;
        };
        let on = !summary.allow_all;
        let jailed = self.jailed(cx);
        cx.act(allow_all_action(self.chat.clone(), on, jailed));
    }

    fn jailed(&self, cx: &Cx) -> bool {
        cx.overview()
            .projects
            .iter()
            .find(|p| Some(&p.id) == self.project.as_ref())
            .map(|p| p.jailed)
            .unwrap_or(true)
    }

    fn add_file(&mut self, cx: &mut Cx) {
        cx.act(Action::Prompt {
            label: "Add file to prompt".into(),
            initial: String::new(),
            run: Box::new(|path| {
                vec![Action::Message {
                    value: serde_json::json!({ "add_file": path }),
                }]
            }),
        });
    }

    /// D-13: project text comes through the worker, never `std::fs` in the client.
    fn request_add_file(&mut self, cx: &mut Cx, path: String) {
        let Some(project) = self.project.clone() else {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "no project for this chat".into(),
            });
            return;
        };
        let tag = cx.request(ClientRequest::ProjectTool {
            project,
            tool: "gakode__read_file".into(),
            args: serde_json::json!({ "path": path }),
        });
        self.pending_add_file = Some((tag, path));
    }

    /// Blocks submission while a staged image is still loading or failed, so a send can
    /// never go out silently missing the image the user believes is attached.
    fn can_submit(&self) -> bool {
        !matches!(
            self.prompt.pending_image.as_ref().map(|image| &image.state),
            Some(PendingImageState::Loading) | Some(PendingImageState::Error(_))
        )
    }

    fn send_prompt(&mut self, cx: &mut Cx) {
        if self.run_builtin(cx) {
            return;
        }
        if self.pending_send.is_some() {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "still sending".into(),
            });
            return;
        }
        if !self.can_submit() {
            let text = match self.prompt.pending_image.as_ref().map(|image| &image.state) {
                Some(PendingImageState::Loading) => "image still loading",
                Some(PendingImageState::Error(_)) => "image failed to prepare",
                _ => "can't send yet",
            };
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: text.into(),
            });
            return;
        }
        let text = self.prompt.buffer.text();
        let trimmed = text.trim().to_string();
        let image_part = match self.prompt.pending_image.as_ref().map(|image| &image.state) {
            Some(PendingImageState::Ready { image, .. }) => Some(image.clone()),
            _ => None,
        };
        let mut parts = Vec::new();
        if let Some(image) = image_part.clone() {
            parts.push(image);
        }
        if !trimmed.is_empty() {
            parts.push(Part::Text { text: trimmed });
        }
        if parts.is_empty() {
            return;
        }
        let req = ClientRequest::ChatSend {
            chat: self.chat.clone(),
            input: parts,
        };
        if image_part.is_none() {
            // Fire-and-forget: clear the draft at once, with no wait for a response.
            cx.act(Action::Request {
                req,
                then: Then::Nothing,
            });
            self.prompt.buffer.set_text("");
            return;
        }
        let size = serde_json::to_vec(&req)
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX);
        if size > gakode_core::MAX_FRAME.saturating_sub(64 * 1024) {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "image too large to send".into(),
            });
            return;
        }
        // The draft and the staged image both stay in place until a response is accepted,
        // compared against the exact text that was sent (not the trimmed copy in the
        // request), so a later edit and a failed send's retry both behave correctly.
        let tag = cx.request(req);
        self.pending_send = Some(PendingSend {
            tag,
            sent_text: text,
            image_id: self.active_compose_id,
        });
    }

    fn edit_in_neovim(&mut self, cx: &mut Cx) {
        let path = std::env::temp_dir().join(format!("gakode-prompt-{}.md", self.chat.as_str()));
        if std::fs::write(&path, self.prompt.buffer.text()).is_err() {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "could not open editor".into(),
            });
            return;
        }
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        let cwd = self.project_root(cx);
        let tag = cx.request(ClientRequest::TermOpen {
            open: TermOpen {
                project: self.project.clone(),
                cwd,
                kind: TermKind::Editor {
                    path: Some(path.clone()),
                    line: None,
                },
                title: Some("prompt".into()),
                cols: 80,
                rows: 24,
            },
        });
        self.pending_edit_path = Some(path);
        self.pending_edit_tag = Some(tag);
    }

    fn open_file_under_cursor(&mut self, cx: &mut Cx) {
        let line = self.transcript.cursor().line;
        let Some(path) = self.tlines.get(line).and_then(|l| l.path.clone()) else {
            return;
        };
        let cwd = self.project_root(cx);
        cx.act(Action::Request {
            req: ClientRequest::TermOpen {
                open: TermOpen {
                    project: self.project.clone(),
                    cwd,
                    kind: TermKind::Editor {
                        path: Some(PathBuf::from(path)),
                        line: None,
                    },
                    title: None,
                    cols: 80,
                    rows: 24,
                },
            },
            then: Then::Open {
                place: Place::Split,
            },
        });
    }

    fn open_sub_agent_chat_under_cursor(&mut self, cx: &mut Cx) -> bool {
        let line = self.transcript.cursor().line;
        let Some(chat) = self.tlines.get(line).and_then(|l| l.agent_chat.clone()) else {
            return false;
        };
        cx.act(Action::Open {
            spec: ViewSpec::chat(&chat),
            place: Place::Split,
        });
        true
    }

    fn toggle_fold(&mut self) {
        let line = self.transcript.cursor().line;
        if let Some(fold) = self.tlines.get(line).and_then(|l| l.fold.clone()) {
            if !self.expanded.remove(&fold) {
                self.expanded.insert(fold);
            }
            self.rebuild_transcript();
        }
    }

    fn jump_message(&mut self, forward: bool) {
        let cursor = self.transcript.cursor().line;
        let starts: Vec<usize> = self
            .tlines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.message_start)
            .map(|(i, _)| i)
            .collect();
        let target = if forward {
            starts.iter().find(|&&i| i > cursor).copied()
        } else {
            starts.iter().rev().find(|&&i| i < cursor).copied()
        };
        if let Some(target) = target {
            self.transcript.set_cursor(Pos {
                line: target,
                col: 0,
            });
        }
    }

    fn handle_transcript_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        // A single-line chat can never move the cursor off line 0, so `sync_transcript_view`
        // alone could never clear a failed fetch there; an explicit "k" or the "g" completing
        // "g g" also clears it, so one such key press always makes at most one new request.
        let asks_to_go_up = no_mods(&key.mods)
            && (matches!(key.code, KeyCode::Char('k') | KeyCode::Up | KeyCode::PageUp)
                || (matches!(self.pending, Some(Pending::G))
                    && matches!(key.code, KeyCode::Char('g'))));
        let handled = self.dispatch_transcript_key(key, cx);
        self.sync_transcript_view();
        if asks_to_go_up && self.transcript.cursor().line == 0 {
            self.history_failed = false;
        }
        self.maybe_load_more_history(cx);
        handled
    }

    // ]] / [[ / gx are owned entirely by this view: their first key is never forwarded to the
    // (read-only) buffer, so no pending state is left there for the buffer to interpret later.
    // A bare "g" is replayed into the buffer only once we know it is not completing "gx", so
    // the buffer's own gg/gj/gk motions still work.
    fn dispatch_transcript_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        let goal = self.transcript_goal.take();
        if self.transcript_busy() && self.transcript.visual_anchor().is_none()
            || !self.transcript.pending().is_empty()
        {
            self.pending = None;
            return self.forward_to_buffer(key, cx);
        }
        if self.pending.is_none()
            && let Some((down, rows)) = self.row_motion(&key)
        {
            self.move_rows(down, rows, goal);
            return Handled::Yes;
        }
        if !no_mods(&key.mods) {
            self.pending = None;
            return self.forward_to_buffer(key, cx);
        }
        if let Some(pending) = self.pending.take() {
            match pending {
                Pending::G => return self.resume_g_sequence(key, cx),
                Pending::Bracket(open) => {
                    let code = key.code;
                    match (open, code) {
                        (']', KeyCode::Char(']')) => {
                            self.jump_message(true);
                            return Handled::Yes;
                        }
                        ('[', KeyCode::Char('[')) => {
                            self.jump_message(false);
                            return Handled::Yes;
                        }
                        _ => {}
                    }
                }
            }
        }
        let normal = self.transcript.mode() == VimMode::Normal;
        match &key.code {
            KeyCode::Char('G') if normal => {
                self.move_to_bottom();
                Handled::Yes
            }
            KeyCode::Char('$') => {
                let handled = self.forward_to_buffer(key, cx);
                self.transcript_goal = Some(usize::MAX);
                handled
            }
            KeyCode::Tab if normal => {
                self.toggle_fold();
                Handled::Yes
            }
            KeyCode::Char(']') => {
                self.pending = Some(Pending::Bracket(']'));
                Handled::Yes
            }
            KeyCode::Char('[') => {
                self.pending = Some(Pending::Bracket('['));
                Handled::Yes
            }
            KeyCode::Char('g') => {
                self.pending = Some(Pending::G);
                Handled::Yes
            }
            KeyCode::Char('i') if normal => {
                self.editing = true;
                self.prompt.press(KeyCode::Char('i'));
                Handled::Yes
            }
            KeyCode::Enter if normal => {
                // Image rows take precedence over folds, diffs, subagent-open and the
                // buffer; every other row keeps its existing RET behavior unchanged.
                if let Some((img_key, _)) = self
                    .tlines
                    .get(self.transcript.cursor().line)
                    .and_then(|line| line.image)
                {
                    self.enlarged = Some(img_key);
                    Handled::Yes
                } else if self.open_sub_agent_chat_under_cursor(cx) {
                    Handled::Yes
                } else {
                    self.forward_to_buffer(key, cx)
                }
            }
            _ => self.forward_to_buffer(key, cx),
        }
    }

    fn resume_g_sequence(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if matches!(key.code, KeyCode::Char('x')) {
            self.open_file_under_cursor(cx);
            return Handled::Yes;
        }
        let g = Key {
            code: KeyCode::Char('g'),
            mods: Mods::default(),
        };
        let _ = self.forward_to_buffer(g, cx);
        self.forward_to_buffer(key, cx)
    }

    fn forward_to_buffer(&mut self, key: Key, cx: &mut Cx) -> Handled {
        self.transcript.set_top_line(self.transcript_top);
        let visible_lines = self.bottom_row().line + 1 - self.top_row().line;
        match self.transcript.handle(key, visible_lines as u16) {
            VimEvent::Yank { text } => {
                cx.act(Action::Clipboard { text });
                Handled::Yes
            }
            VimEvent::Unhandled { .. } => Handled::No,
            _ => Handled::Yes,
        }
    }

    fn handle_prompt_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if let Some(handled) = self.completion_key(&key, cx) {
            self.prompt.pending_ctrl_c = false;
            self.prompt.pending_ctrl_x = false;
            return handled;
        }
        if ctrl_only(&key.mods) {
            match &key.code {
                KeyCode::Enter => {
                    self.send_prompt(cx);
                    return Handled::Yes;
                }
                KeyCode::Char('c') => {
                    if self.prompt.pending_ctrl_c {
                        self.prompt.pending_ctrl_c = false;
                        self.stop_turn(cx);
                    } else {
                        self.prompt.pending_ctrl_c = true;
                    }
                    return Handled::Yes;
                }
                KeyCode::Char('x') => {
                    self.prompt.pending_ctrl_x = true;
                    return Handled::Yes;
                }
                KeyCode::Char('e') if self.prompt.pending_ctrl_x => {
                    self.prompt.pending_ctrl_x = false;
                    self.edit_in_neovim(cx);
                    return Handled::Yes;
                }
                _ => {}
            }
        }
        self.prompt.pending_ctrl_c = false;
        self.prompt.pending_ctrl_x = false;
        if matches!(&key.code, KeyCode::Esc) && self.prompt.buffer.mode() == VimMode::Normal {
            self.editing = false;
            return Handled::Yes;
        }
        if no_mods(&key.mods) && matches!(&key.code, KeyCode::PageUp | KeyCode::PageDown) {
            self.scroll_transcript(key.code == KeyCode::PageDown, self.page(), cx);
            return Handled::Yes;
        }
        match self.prompt.buffer.handle(key, self.prompt_rows) {
            VimEvent::Submit => {
                self.send_prompt(cx);
                Handled::Yes
            }
            VimEvent::Yank { text } => {
                cx.act(Action::Clipboard { text });
                Handled::Yes
            }
            VimEvent::Unhandled { .. } => Handled::No,
            _ => Handled::Yes,
        }
    }

    fn handle_attention_key(
        &mut self,
        item: &AttentionItem,
        key: &Key,
        cx: &mut Cx,
    ) -> Option<Handled> {
        match &item.body {
            // Uppercase letters already carry their case in KeyCode::Char, so only ctrl/alt/logo
            // are rejected here; a terminal may or may not also report shift for them.
            AttentionBody::Approval { .. } if no_ctrl_alt_logo(&key.mods) => match &key.code {
                KeyCode::Char('y') => {
                    self.decide(cx, &item.id, Decision::Allow);
                    Some(Handled::Yes)
                }
                KeyCode::Char('Y') => {
                    self.decide(cx, &item.id, Decision::AllowAndRemember);
                    Some(Handled::Yes)
                }
                KeyCode::Char('A') => {
                    self.approve_all(cx);
                    Some(Handled::Yes)
                }
                KeyCode::Char('n') | KeyCode::Char('d') => {
                    self.decide(cx, &item.id, Decision::Deny { reason: None });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            AttentionBody::Question {
                options,
                allow_freeform,
                multiple,
                ..
            } => self.handle_question_key(&item.id, options, *allow_freeform, *multiple, key, cx),
            _ => None,
        }
    }

    fn handle_question_key(
        &mut self,
        id: &AttentionId,
        options: &[QuestionOption],
        allow_freeform: bool,
        multiple: bool,
        key: &Key,
        cx: &mut Cx,
    ) -> Option<Handled> {
        match &mut self.attention_state.question {
            QuestionState::Freeform { text } => match key.code {
                KeyCode::Char(c) if no_ctrl_alt_logo(&key.mods) => {
                    text.push(c);
                    Some(Handled::Yes)
                }
                KeyCode::Backspace => {
                    text.pop();
                    Some(Handled::Yes)
                }
                KeyCode::Esc => {
                    self.attention_state.question = QuestionState::Options { selected: 0 };
                    Some(Handled::Yes)
                }
                KeyCode::Enter => {
                    let text = std::mem::take(text);
                    let mut parts = self.attention_state.checked_labels(options);
                    if !text.is_empty() || parts.is_empty() {
                        parts.push(text);
                    }
                    let answer = parts.join("\n");
                    self.attention_state.reset();
                    self.decide(cx, id, Decision::Answer { text: answer });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            QuestionState::Options { selected } if no_ctrl_alt_logo(&key.mods) => match &key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(options.len().saturating_sub(1));
                    Some(Handled::Yes)
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                    Some(Handled::Yes)
                }
                KeyCode::Tab if multiple && !options.is_empty() => {
                    let checked = &mut self.attention_state.checked;
                    if !checked.remove(selected) {
                        checked.insert(*selected);
                    }
                    Some(Handled::Yes)
                }
                KeyCode::Char('/') | KeyCode::Char('i') if allow_freeform => {
                    self.attention_state.question = QuestionState::Freeform {
                        text: String::new(),
                    };
                    Some(Handled::Yes)
                }
                KeyCode::Enter if !options.is_empty() => {
                    let selected = *selected;
                    let checked = self.attention_state.checked_labels(options);
                    let answer = if checked.is_empty() {
                        options
                            .get(selected)
                            .map(|o| o.label.clone())
                            .unwrap_or_default()
                    } else {
                        checked.join("\n")
                    };
                    self.attention_state.reset();
                    self.decide(cx, id, Decision::Answer { text: answer });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            QuestionState::Options { .. } => None,
        }
    }

    fn handle_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        self.drain_image_jobs();
        if self.enlarged.is_some() {
            // q/Esc restores focus, scroll and draft; every other key is swallowed so the
            // overlay cannot be mutated through while it is showing.
            if no_mods(&key.mods) && matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                self.enlarged = None;
            }
            return Handled::Yes;
        }
        if self.editing {
            return self.handle_prompt_key(key, cx);
        }
        // While text is being selected, `y` must copy it, not approve a tool call.
        if !self.transcript_busy()
            && let Some(item) = self.current_attention(cx).cloned()
        {
            self.sync_attention_state(&item);
            if let Some(handled) = self.handle_attention_key(&item, &key, cx) {
                return handled;
            }
        }
        self.handle_transcript_key(key, cx)
    }

    fn render_header(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let mut spans = Vec::new();
        if let Some(summary) = &self.summary {
            spans.push(Span::styled(
                format!(
                    "{}  {}/{}  ",
                    gakode_core::sanitize(&summary.title),
                    summary.agent,
                    summary.profile
                ),
                Style::default().fg(theme.fg),
            ));
            spans.push(Span::styled(
                state_label(&summary.state),
                Style::default().fg(state_color(&summary.state, theme)),
            ));
            if summary.auto_edit {
                spans.push(Span::raw("  "));
                spans.push(Span::styled("EDITS", Style::default().fg(theme.cyan)));
            }
            if summary.allow_all {
                spans.push(Span::raw("  "));
                spans.push(Span::styled("ALLOW ALL", Style::default().fg(theme.red)));
            }
            if summary.queued > 0 {
                spans.push(Span::styled(
                    format!("  queued {}", summary.queued),
                    Style::default().fg(theme.muted),
                ));
            }
            let tokens = summary.usage.input + summary.usage.output;
            if tokens > 0 {
                spans.push(Span::styled(
                    format!("  {tokens}tok"),
                    Style::default().fg(theme.muted),
                ));
            }
            if let Some(pct) = summary.context_percent {
                spans.push(Span::styled(
                    format!("  ctx{pct}%"),
                    Style::default().fg(theme.muted),
                ));
            }
            let cost = match summary.cost_usd {
                Some(usd) if summary.cost_estimated => format!("~${usd:.4}"),
                Some(usd) => format!("${usd:.4}"),
                None => "–".to_string(),
            };
            spans.push(Span::styled(
                format!("  {cost}"),
                Style::default().fg(theme.muted),
            ));
        } else {
            spans.push(Span::styled(
                self.chat.as_str().to_string(),
                Style::default().fg(theme.fg),
            ));
        }
        Widget::render(Paragraph::new(Line::from(spans)), area, buf);
    }

    fn is_running_line(&self, index: usize) -> bool {
        index >= self.committed_line_count
            && matches!(
                self.tlines.get(index).and_then(|line| line.fold.as_ref()),
                Some(FoldId::Call(call)) if self.running.contains_key(call)
            )
    }

    /// What the model is doing right now, while it is doing something.
    fn progress_line(&self, cx: &RenderCx) -> Option<Line<'static>> {
        let state = &self.summary.as_ref()?.state;
        is_working(state).then(|| {
            Line::from(vec![
                Span::styled(state_label(state), Style::default().fg(cx.theme.muted)),
                Span::styled(spinner_dots(cx.now), Style::default().fg(cx.theme.cyan)),
            ])
        })
    }

    /// Draws the visible part of the transcript and returns the cell its cursor is in.
    fn render_transcript(&self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let theme = cx.theme;
        // Other calls can still be running while one waits for approval.
        let tools_busy = self.summary.as_ref().is_some_and(|summary| {
            is_working(&summary.state) || summary.state == ChatState::WaitingApproval
        });
        let color_ok = color_capable();
        let width = area.width as usize;
        let top = self.top_row();
        let cursor = self.transcript.cursor();
        let selection = self.transcript.selection();
        let mut cursor_cell = None;
        let mut selected = Vec::new();
        let mut y = area.y;
        for (index, line) in self.tlines.iter().enumerate().skip(top.line) {
            if y >= area.bottom() {
                break;
            }
            let symbols: Vec<&str> = graphemes(&line.text).collect();
            let starts = line_row_starts(line, area.width);
            let styles = wrap::styles(&line.text, &paint::styled_line(line, theme));
            let first = if index == top.line { top.row } else { 0 };
            for (row, start) in starts.iter().copied().enumerate().skip(first) {
                if y >= area.bottom() {
                    break;
                }
                let end = starts.get(row + 1).copied().unwrap_or(symbols.len());
                let image = line.image.filter(|(_, image_row)| *image_row >= 1);
                if let Some((key, image_row)) = image {
                    let image = self.image_row_line(key, image_row, area.width, color_ok, theme);
                    buf.set_line(area.x, y, &image, area.width);
                }
                if matches!(line.kind, LineKind::UserHeader | LineKind::User) {
                    let row = Rect::new(area.x, y, area.width, 1);
                    buf.set_style(row, Style::default().bg(theme.line));
                }
                let mut x = 0;
                let mut cut = false;
                // An empty line still has one cell for the cursor and the selection.
                for i in start..end.max(start + 1) {
                    let symbol = symbols.get(i).copied().unwrap_or(" ");
                    let cells = wrap::cell_width(symbol);
                    let at = area.x + x.min(width.saturating_sub(1)) as u16;
                    let pos = Pos {
                        line: index,
                        col: i,
                    };
                    if pos == cursor {
                        cursor_cell = Some((at, y));
                    }
                    if x + cells > width {
                        cut = true;
                        continue;
                    }
                    if selection.is_some_and(|(from, to)| {
                        (from.line, from.col) <= (index, i) && (index, i) <= (to.line, to.col)
                    }) {
                        selected.push(Rect::new(at, y, cells as u16, 1));
                    }
                    if cells > 0
                        && image.is_none()
                        && let Some(style) = styles.get(i).copied()
                    {
                        if symbol.starts_with(char::is_control) {
                            buf.set_string(at, y, " ".repeat(cells), style);
                        } else {
                            buf.set_string(at, y, symbol, style);
                        }
                    }
                    x += cells;
                }
                if line.kind == LineKind::ToolFold && cut && width > 0 {
                    let style = Style::default().fg(theme.muted);
                    buf.set_string(area.right() - 1, y, "…", style);
                }
                if tools_busy && self.is_running_line(index) {
                    let dots = spinner_dots(cx.now);
                    let at = x.min(width.saturating_sub(dots.len()));
                    let style = Style::default().fg(theme.cyan);
                    buf.set_stringn(area.x + at as u16, y, dots, width - at, style);
                }
                y += 1;
            }
        }
        extend_tint(area, buf, theme);
        for cells in selected {
            buf.set_style(cells, Style::default().bg(theme.gray));
        }
        cursor_cell
    }

    /// Paints one of the six reserved image rows as upper-half blocks, two RGB pixels per
    /// cell, scaled to fit `width` and the fixed 12-pixel-tall budget, clipped if
    /// the image is narrower or shorter than that. Falls back to safe text when color is
    /// disabled (`NO_COLOR`/a dumb terminal), the pane is too narrow, the raster failed to
    /// decode, or it has not finished decoding yet.
    fn image_row_line(
        &self,
        key: ImageKey,
        row: u8,
        width: u16,
        color_ok: bool,
        theme: &Theme,
    ) -> Line<'static> {
        if !color_ok || width < 4 {
            return self.image_fallback_line(row, "preview unavailable", theme);
        }
        match self.raster_cache.get(&key) {
            Some(Some(raster)) => {
                let (scaled_w, scaled_h) =
                    scale_to_fit(raster.width, raster.height, width, IMAGE_PAINT_ROWS * 2);
                let pixel_top = u16::from(row - 1) * 2;
                if pixel_top >= scaled_h {
                    return Line::from("");
                }
                let pixel_bottom = pixel_top + 1;
                let spans: Vec<Span<'static>> = (0..scaled_w)
                    .map(|x| {
                        let top = sample_pixel(raster, scaled_w, scaled_h, x, pixel_top);
                        let bottom = if pixel_bottom < scaled_h {
                            sample_pixel(raster, scaled_w, scaled_h, x, pixel_bottom)
                        } else {
                            top
                        };
                        Span::styled(
                            "▀",
                            Style::default()
                                .fg(Color::Rgb(top.0, top.1, top.2))
                                .bg(Color::Rgb(bottom.0, bottom.1, bottom.2)),
                        )
                    })
                    .collect();
                Line::from(spans)
            }
            Some(None) => self.image_fallback_line(row, "preview unavailable", theme),
            None => self.image_fallback_line(row, "loading preview", theme),
        }
    }

    fn image_fallback_line(&self, row: u8, label: &str, theme: &Theme) -> Line<'static> {
        if row == 1 {
            Line::styled(format!("[{label}]"), Style::default().fg(theme.muted))
        } else {
            Line::from("")
        }
    }

    /// RET-enlarge overlay: painted fitted to the whole pane, over the normal chat content
    /// already drawn into `buf`; never replaces `ChatView` itself.
    fn render_enlarged(
        &self,
        key: ImageKey,
        area: Rect,
        buf: &mut Buffer,
        color_ok: bool,
        theme: &Theme,
    ) {
        Widget::render(Clear, area, buf);
        if !color_ok || area.width < 4 || area.height == 0 {
            self.render_enlarged_fallback(area, buf, theme, "preview unavailable");
            return;
        }
        match self.raster_cache.get(&key) {
            Some(Some(raster)) => {
                let max_h_px = area.height.saturating_mul(2);
                let (scaled_w, scaled_h) =
                    scale_to_fit(raster.width, raster.height, area.width, max_h_px);
                for row in 0..area.height {
                    let top_px = row.saturating_mul(2);
                    if top_px >= scaled_h {
                        break;
                    }
                    let bottom_px = top_px + 1;
                    for col in 0..area.width {
                        if col >= scaled_w {
                            break;
                        }
                        let top = sample_pixel(raster, scaled_w, scaled_h, col, top_px);
                        let bottom = if bottom_px < scaled_h {
                            sample_pixel(raster, scaled_w, scaled_h, col, bottom_px)
                        } else {
                            top
                        };
                        if let Some(cell) = buf.cell_mut((area.x + col, area.y + row)) {
                            cell.set_symbol("▀");
                            cell.set_fg(Color::Rgb(top.0, top.1, top.2));
                            cell.set_bg(Color::Rgb(bottom.0, bottom.1, bottom.2));
                        }
                    }
                }
            }
            Some(None) => self.render_enlarged_fallback(area, buf, theme, "preview unavailable"),
            None => self.render_enlarged_fallback(area, buf, theme, "loading preview"),
        }
    }

    fn render_enlarged_fallback(&self, area: Rect, buf: &mut Buffer, theme: &Theme, label: &str) {
        Widget::render(
            Paragraph::new(Line::styled(
                format!("[{label}] (q/Esc to return)"),
                Style::default().fg(theme.muted),
            ))
            .wrap(Wrap { trim: false }),
            area,
            buf,
        );
    }

    /// The panel's lines, and the index of the one that must stay visible.
    fn attention_lines(
        &self,
        item: &AttentionItem,
        theme: &Theme,
        pending_count: usize,
    ) -> (Vec<Line<'static>>, usize) {
        let mut lines = Vec::new();
        let mut focus = 0;
        if pending_count > 1 {
            lines.push(Line::styled(
                format!("(1 of {pending_count} pending)"),
                Style::default().fg(theme.muted),
            ));
        }
        match &item.body {
            AttentionBody::Approval {
                tool,
                args,
                preview,
                reason,
            } => {
                lines.push(Line::styled(
                    format!(
                        "approval: {} {}",
                        gakode_core::sanitize(tool),
                        gakode_core::sanitize(&args.to_string())
                    ),
                    Style::default().fg(theme.fg),
                ));
                if let Some(reason) = reason {
                    lines.push(Line::styled(
                        format!("reason: {}", gakode_core::sanitize(reason)),
                        Style::default().fg(theme.muted),
                    ));
                }
                if let Some(ToolDisplay::Diff { path, unified }) = preview {
                    lines.push(Line::styled(
                        format!("diff: {}", gakode_core::sanitize(path)),
                        Style::default().fg(theme.muted),
                    ));
                    for (raw, row) in transcript::diff_lines(unified)
                        .iter()
                        .zip(&self.approval_diff)
                    {
                        lines.push(unified_line("", raw, row, theme));
                    }
                }
                lines.push(Line::styled(
                    "[y] approve  [Y] approve+remember  [A] approve all  [n] deny",
                    Style::default().fg(theme.muted),
                ));
            }
            AttentionBody::Question {
                question,
                options,
                allow_freeform,
                multiple,
            } => {
                lines.push(Line::styled(
                    format!("question: {}", gakode_core::sanitize(question)),
                    Style::default().fg(theme.fg),
                ));
                match &self.attention_state.question {
                    QuestionState::Options { selected } => {
                        for (i, option) in options.iter().enumerate() {
                            let marker = if i == *selected { "> " } else { "  " };
                            let checkbox =
                                match (multiple, self.attention_state.checked.contains(&i)) {
                                    (false, _) => "",
                                    (true, true) => "[x] ",
                                    (true, false) => "[ ] ",
                                };
                            if i == *selected {
                                focus = lines.len();
                            }
                            let color = if i == *selected {
                                theme.light_blue
                            } else {
                                theme.fg
                            };
                            let mut spans = vec![Span::styled(
                                format!(
                                    "{marker}{checkbox}{}",
                                    gakode_core::sanitize(&option.label)
                                ),
                                Style::default().fg(color),
                            )];
                            if let Some(description) = &option.description {
                                spans.push(Span::styled(
                                    format!("  {}", gakode_core::sanitize(description)),
                                    Style::default().fg(theme.muted),
                                ));
                            }
                            lines.push(Line::from(spans));
                        }
                        let mut hints = Vec::new();
                        if !options.is_empty() {
                            hints.push("[j/k] move");
                            if *multiple {
                                hints.push("[TAB] select several");
                            }
                            hints.push("[RET] answer");
                        }
                        if *allow_freeform {
                            hints.push("[/] free text");
                        }
                        lines.push(Line::styled(
                            hints.join("  "),
                            Style::default().fg(theme.muted),
                        ));
                    }
                    QuestionState::Freeform { text } => {
                        let checked = self.attention_state.checked_labels(options);
                        if !checked.is_empty() {
                            lines.push(Line::styled(
                                format!("with: {}", gakode_core::sanitize(&checked.join(", "))),
                                Style::default().fg(theme.muted),
                            ));
                        }
                        for (i, row) in text.split('\n').enumerate() {
                            let marker = if i == 0 { "> " } else { "  " };
                            lines.push(Line::styled(
                                format!("{marker}{row}"),
                                Style::default().fg(theme.fg),
                            ));
                        }
                        focus = lines.len() - 1;
                    }
                }
            }
        }
        (lines, focus)
    }

    /// Title text by prompt state; a pending image is folded in here instead of taking its
    /// own text row.
    fn prompt_title(&self, question_free_text: bool) -> String {
        let base = if self.editing {
            match self.prompt.buffer.mode() {
                VimMode::Insert => " INSERT  ESC RET: send  C-RET: send ",
                VimMode::Normal => " NORMAL  RET: send  i: insert  ESC: transcript ",
                _ => " ESC: back to normal mode ",
            }
        } else if self.transcript.visual_anchor().is_some() {
            " VISUAL  y: copy  ESC: cancel "
        } else if question_free_text {
            " answer the question above "
        } else {
            " i: write a message "
        };
        match &self.prompt.pending_image {
            // `chip_label` already sanitizes and flattens the path/error for display
            // (titles render raw, unfiltered-for-control-characters text in ratatui 0.29);
            // the stored path itself is untouched.
            Some(image) => format!("{} [image: {}] ", base.trim_end(), image.chip_label()),
            None => base.to_string(),
        }
    }

    fn wrapped_prompt(&self, width: u16) -> (Vec<String>, (usize, usize)) {
        wrap_prompt_lines(
            self.prompt.buffer.lines(),
            width,
            self.prompt.buffer.cursor(),
        )
    }

    /// Draws the bordered prompt and its wrapped text, returning the cursor: scrolled to
    /// follow the cursor only while editing, otherwise always from the top, and only reported
    /// when there is editable text area to put it in.
    fn render_prompt(
        &self,
        area: Rect,
        buf: &mut Buffer,
        cx: &RenderCx,
        question_free_text: bool,
        (rows, (cursor_row, cursor_col)): (Vec<String>, (usize, usize)),
    ) -> Option<(u16, u16)> {
        let theme = cx.theme;
        let border_style = Style::default().fg(if self.editing { theme.blue } else { theme.gray });
        let block = Block::default()
            .borders(Borders::TOP)
            .border_style(border_style)
            .title(Span::styled(
                self.prompt_title(question_free_text),
                border_style,
            ));
        let inner = block.inner(area);
        Widget::render(block, area, buf);

        let scroll = if self.editing {
            (cursor_row + 1).saturating_sub(inner.height as usize)
        } else {
            0
        };
        let lines: Vec<Line> = rows
            .iter()
            .skip(scroll)
            .take(inner.height as usize)
            .map(|row| Line::styled(row.clone(), Style::default().fg(theme.fg)))
            .collect();
        Widget::render(Paragraph::new(lines), inner, buf);

        if self.editing && cx.focused && inner.width > 0 && inner.height > 0 {
            // `cursor_row - scroll` is always below `inner.height` by construction of `scroll`.
            Some((
                inner.x + cursor_col as u16,
                inner.y + (cursor_row - scroll) as u16,
            ))
        } else {
            None
        }
    }
}

impl Default for ChatView {
    fn default() -> Self {
        Self::new(ChatId::default())
    }
}

/// Row heights for the header, transcript, attention panel and the (bordered) prompt block,
/// shared by `render()` and `message()`'s area update. Saturating so a pane shorter than the
/// header and prompt never underflows or panics. The prompt grows with its text up to half the
/// pane, without taking rows the attention panel needs.
struct ChatLayout {
    header: u16,
    transcript: u16,
    attention: u16,
    prompt: u16,
}

/// The prompt block's border and the three text rows it always has.
const MIN_PROMPT_ROWS: u16 = 4;

fn chat_layout(rows: u16, attention_rows: u16, prompt_text_rows: usize) -> ChatLayout {
    let header = rows.min(1);
    let remaining = rows.saturating_sub(header);
    let max_prompt = (rows / 2)
        .min(remaining.saturating_sub(attention_rows))
        .max(MIN_PROMPT_ROWS);
    let wanted = u16::try_from(prompt_text_rows.saturating_add(1)).unwrap_or(u16::MAX);
    let prompt = remaining.min(wanted.clamp(MIN_PROMPT_ROWS, max_prompt));
    let remaining = remaining.saturating_sub(prompt);
    let attention = remaining.min(attention_rows);
    let transcript = remaining.saturating_sub(attention);
    ChatLayout {
        header,
        transcript,
        attention,
        prompt,
    }
}

const ATTENTION_ROWS: u16 = 6;
/// How far down the focused line of a question is looked for when scrolling to it.
const FOCUS_SCAN_ROWS: u16 = 200;

/// Rows `lines` take once wrapped to `width`, counted up to `max`. Measured by drawing them,
/// because ratatui's own line count is not a stable API.
fn wrapped_rows(lines: &[Line], width: u16, max: u16) -> u16 {
    let area = Rect::new(0, 0, width, max);
    let mut buf = Buffer::empty(area);
    Widget::render(
        Paragraph::new(lines.to_vec()).wrap(Wrap { trim: false }),
        area,
        &mut buf,
    );
    (0..max)
        .rev()
        .find(|y| (0..width).any(|x| buf[(x, *y)].symbol() != " "))
        .map_or(0, |y| y + 1)
}

/// Heights `message()`'s area update reserves for the transcript and the prompt's inner text
/// rows (the vim page size), minus the (unknown at that point) attention panel; a pending
/// approval still gets its own space once the next `render()` actually draws it.
fn layout_heights_without_attention(rows: u16, prompt_text_rows: usize) -> (u16, u16) {
    let layout = chat_layout(rows, 0, prompt_text_rows);
    (layout.transcript, layout.prompt.saturating_sub(1))
}

/// Terminal-row budget reserved for an image's pixel rows: `transcript.rs` reserves exactly
/// this many rows after the caption, two pixel rows each via upper-half blocks.
const IMAGE_PAINT_ROWS: u16 = 6;

/// `NO_COLOR` or a `dumb` `TERM` fall back to safe text instead of color blocks.
fn color_capable() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    !matches!(std::env::var("TERM"), Ok(term) if term == "dumb")
}

/// Scales `(src_w, src_h)` to fit within `(max_w, max_h)` while preserving aspect ratio;
/// always at least `1x1` when the source has any pixels, never larger than the given bounds.
fn scale_to_fit(src_w: u16, src_h: u16, max_w: u16, max_h: u16) -> (u16, u16) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (0, 0);
    }
    let w_ratio = f64::from(max_w) / f64::from(src_w);
    let h_ratio = f64::from(max_h) / f64::from(src_h);
    let ratio = w_ratio.min(h_ratio);
    let w = ((f64::from(src_w) * ratio).floor() as u16).clamp(1, max_w);
    let h = ((f64::from(src_h) * ratio).floor() as u16).clamp(1, max_h);
    (w, h)
}

/// Nearest-neighbor sample of `raster` at scaled coordinates `(x, y)` within a
/// `(scaled_w, scaled_h)` box.
fn sample_pixel(raster: &Raster, scaled_w: u16, scaled_h: u16, x: u16, y: u16) -> (u8, u8, u8) {
    let scaled_w = u32::from(scaled_w).max(1);
    let scaled_h = u32::from(scaled_h).max(1);
    let src_x =
        (u32::from(x) * u32::from(raster.width) / scaled_w).min(u32::from(raster.width) - 1);
    let src_y =
        (u32::from(y) * u32::from(raster.height) / scaled_h).min(u32::from(raster.height) - 1);
    let idx = (src_y as usize * raster.width as usize + src_x as usize) * 3;
    (raster.rgb[idx], raster.rgb[idx + 1], raster.rgb[idx + 2])
}

/// Maps one logical prompt line to visual rows wrapped at `width` cells, and, when `cursor_col`
/// (a grapheme index into this line) is given, the `(row, column)` it lands at.
fn wrap_line(
    text: &str,
    width: u16,
    cursor_col: Option<usize>,
) -> (Vec<String>, Option<(usize, usize)>) {
    let width = width.max(1) as usize;
    let mut rows = vec![String::new()];
    let mut row_width = 0usize;
    let mut cursor_pos = None;
    let mut index = 0usize;
    let line = Line::styled(text.to_string(), Style::default());
    for grapheme in line.styled_graphemes(Style::default()) {
        let symbol = grapheme.symbol;
        let is_control = symbol.chars().next().is_some_and(char::is_control);
        let draw = if is_control { " " } else { symbol };
        let cell_width = Span::raw(draw).width();
        if cell_width > 0 && row_width > 0 && row_width + cell_width > width {
            rows.push(String::new());
            row_width = 0;
        }
        if cursor_col == Some(index) {
            // A zero-width grapheme (e.g. U+200B) never triggers the row push above, so a
            // cursor on one that ends an exactly full row would otherwise land at column
            // `width`, one past the last valid cell.
            cursor_pos = Some((rows.len() - 1, row_width.min(width - 1)));
        }
        if cell_width > 0 {
            let last = rows.len() - 1;
            rows[last].push_str(draw);
            row_width += cell_width;
        }
        index += 1;
    }
    if cursor_col == Some(index) {
        cursor_pos = Some(if row_width >= width {
            rows.push(String::new());
            (rows.len() - 1, 0)
        } else {
            (rows.len() - 1, row_width)
        });
    }
    (rows, cursor_pos)
}

/// Wraps every buffer line and locates `cursor` (a `TextBuffer::cursor()` position) across the
/// resulting visual rows. Row and column stay `usize`: a huge paste can produce more visual
/// rows than fit in a `u16`, and callers convert only the bounded on-screen offset.
fn wrap_prompt_lines(lines: &[String], width: u16, cursor: Pos) -> (Vec<String>, (usize, usize)) {
    let mut rows: Vec<String> = Vec::new();
    let mut cursor_pos = (0usize, 0usize);
    for (i, line) in lines.iter().enumerate() {
        let col = if i == cursor.line {
            Some(cursor.col)
        } else {
            None
        };
        let (line_rows, pos) = wrap_line(line, width, col);
        if let Some((row, column)) = pos {
            cursor_pos = (rows.len() + row, column);
        }
        rows.extend(line_rows);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    (rows, cursor_pos)
}

fn state_label(state: &ChatState) -> String {
    match state {
        ChatState::Idle => "idle".to_string(),
        ChatState::Starting => "starting".to_string(),
        ChatState::Thinking => "thinking".to_string(),
        ChatState::Responding => "responding".to_string(),
        ChatState::Tool => "running a tool".to_string(),
        ChatState::WaitingApproval => "waiting for approval".to_string(),
        ChatState::WaitingQuestion => "waiting for an answer".to_string(),
        ChatState::WaitingAgents => "waiting for sub-agents".to_string(),
        ChatState::RateLimited { until: Some(ts) } => format!("rate limited until {ts}"),
        ChatState::RateLimited { until: None } => "rate limited".to_string(),
        ChatState::Compacting => "compacting".to_string(),
        ChatState::Failed { message } => format!("failed: {}", gakode_core::sanitize(message)),
        ChatState::Interrupted => "interrupted".to_string(),
    }
}

/// Whether the model or its tools are busy, as opposed to done or waiting for the user.
fn is_working(state: &ChatState) -> bool {
    matches!(
        state,
        ChatState::Starting
            | ChatState::Thinking
            | ChatState::Responding
            | ChatState::Tool
            | ChatState::WaitingAgents
            | ChatState::Compacting
    )
}

/// Padded to a fixed width so each frame paints over the previous one.
fn spinner_dots(now: u64) -> &'static str {
    let step = u128::from(now) / gakode_tui::TICK.as_millis();
    [".  ", ".. ", "..."][(step % 3) as usize]
}

fn state_color(state: &ChatState, theme: &Theme) -> Color {
    match state {
        ChatState::Failed { .. } | ChatState::RateLimited { .. } => theme.red,
        ChatState::WaitingApproval | ChatState::WaitingQuestion | ChatState::WaitingAgents => {
            theme.yellow
        }
        ChatState::Interrupted => theme.coral,
        _ => theme.fg,
    }
}

/// Builds the fenced block inserted into the prompt; pure and sanitized so it is testable
/// without a `Cx` even though the content now always arrives through the worker (D-13).
fn fenced_block(path: &str, content: &str) -> String {
    format!("\n```{path}\n{}\n```\n", gakode_core::sanitize(content))
}

fn delete_actions(chat: ChatId, project: Option<ProjectId>, and_new: bool) -> Vec<Action> {
    let mut yes = vec![
        Action::Request {
            req: ClientRequest::ChatDelete { chat },
            then: Then::Nothing,
        },
        Action::CloseWindow,
    ];
    if and_new && let Some(project) = project {
        yes.push(Action::Request {
            req: ClientRequest::ChatCreate {
                new: NewChat {
                    project,
                    agent: None,
                    profile: None,
                    title: None,
                },
            },
            then: Then::Open {
                place: Place::Current,
            },
        });
    }
    yes
}

fn needs_unjailed_confirmation(turning_on: bool, jailed: bool) -> bool {
    turning_on && !jailed
}

fn auto_edit_action(chat: ChatId, on: bool, jailed: bool) -> Action {
    let req = ClientRequest::ChatUpdate {
        chat,
        change: ChatChange::AutoEdit { on },
    };
    if needs_unjailed_confirmation(on, jailed) {
        Action::Confirm {
            text: "Automatic edits in an unjailed project can write anywhere you can. Continue?"
                .into(),
            yes: vec![Action::Request {
                req,
                then: Then::Nothing,
            }],
        }
    } else {
        Action::Request {
            req,
            then: Then::Nothing,
        }
    }
}

fn allow_all_action(chat: ChatId, on: bool, jailed: bool) -> Action {
    let action = Action::Request {
        req: ClientRequest::ChatUpdate {
            chat,
            change: ChatChange::AllowAll { on },
        },
        then: Then::Nothing,
    };
    if needs_unjailed_confirmation(on, jailed) {
        Action::Confirm {
            text: "Allow every action without asking? This project is unjailed, so its agents can run any command as you.".into(),
            yes: vec![action],
        }
    } else {
        action
    }
}

/// Built from a ChatUpdate response's `ServiceError::EngineChange` (IF-07): offers a new chat
/// using the profile that would have changed the engine, instead of applying it in place.
fn engine_change_actions(project: Option<ProjectId>, profile: String) -> Vec<Action> {
    let Some(project) = project else {
        return Vec::new();
    };
    vec![Action::Confirm {
        text: format!(
            "The \"{profile}\" profile uses a different engine; start a new chat with it?"
        ),
        yes: vec![Action::Request {
            req: ClientRequest::ChatCreate {
                new: NewChat {
                    project,
                    agent: None,
                    profile: Some(profile),
                    title: None,
                },
            },
            then: Then::Open {
                place: Place::Current,
            },
        }],
    }]
}

impl View for ChatView {
    fn spec(&self) -> ViewSpec {
        ViewSpec::chat(&self.chat)
    }

    fn title(&self) -> String {
        self.summary
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| self.chat.as_str().to_string())
    }

    fn capture(&self) -> Capture {
        if self.editing {
            if self.prompt.buffer.mode() == VimMode::Normal {
                Capture::Normal
            } else {
                Capture::Text
            }
        } else if matches!(
            self.attention_state.question,
            QuestionState::Freeform { .. }
        ) {
            Capture::Text
        } else {
            Capture::Normal
        }
    }

    fn open(&mut self, cx: &mut Cx) {
        self.watch_tag = Some(cx.request(ClientRequest::ChatWatch {
            chat: self.chat.clone(),
        }));
    }

    fn close(&mut self, cx: &mut Cx) {
        cx.request(ClientRequest::ChatUnwatch {
            chat: self.chat.clone(),
        });
        self.invalidate_preview_jobs();
        self.abort_compose_job();
    }

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        match ev {
            InputEvent::Key { key } => self.handle_key(*key, cx),
            InputEvent::Paste { text } => {
                self.close_completion();
                self.handle_paste(text, cx);
                Handled::Yes
            }
            InputEvent::Mouse {
                kind,
                button,
                row,
                col,
                ..
            } => {
                // The wheel leaves the list open; only a click closes it.
                if matches!(kind, MouseKind::Down) {
                    self.close_completion();
                }
                self.handle_mouse(*kind, *button, *row, *col, cx)
            }
            _ => Handled::No,
        }
    }

    fn command(&mut self, id: &str, cx: &mut Cx) -> Handled {
        self.close_completion();
        match id {
            "chat.stop" => self.stop_turn(cx),
            "chat.toggle-window" => cx.act(Action::CloseWindow),
            "chat.rename" => self.rename(cx),
            "chat.compact" => cx.act(Action::Request {
                req: ClientRequest::ChatCompact {
                    chat: self.chat.clone(),
                },
                then: Then::Nothing,
            }),
            "chat.delete" => self.delete(cx, false),
            "chat.delete-and-new" => self.delete(cx, true),
            "chat.profile" => self.pick_profile(cx),
            "chat.agent" => self.pick_agent(cx),
            "chat.next-agent" => self.next_agent(cx),
            "chat.toggle-auto-edit" => self.toggle_auto_edit(cx),
            "chat.toggle-allow-all" => self.toggle_allow_all(cx),
            "chat.add-file" => self.add_file(cx),
            "chat.approve-all" => self.approve_all(cx),
            "chat.approve-and-remember" => self.decide_first(cx, Decision::AllowAndRemember),
            "chat.reject-next" => self.decide_first(cx, Decision::Deny { reason: None }),
            "chat.attach-image" => self.attach_image_via_path(cx),
            "chat.paste-image" => self.paste_image_from_clipboard(cx),
            "chat.remove-image" => self.remove_image(),
            _ => return Handled::No,
        }
        Handled::Yes
    }

    fn message(&mut self, value: serde_json::Value, cx: &mut Cx) {
        if let Some(area) = value.get("area") {
            let cols = area.get("cols").and_then(|v| v.as_u64()).unwrap_or(80) as u16;
            let rows = area.get("rows").and_then(|v| v.as_u64()).unwrap_or(24) as u16;
            self.apply_area(cols, rows);
            return;
        }
        if let Some(path) = value.get("add_file").and_then(|v| v.as_str()) {
            self.request_add_file(cx, path.to_string());
            return;
        }
        if let Some(path) = value.get("attach_image_path").and_then(|v| v.as_str()) {
            self.request_attach_image_path(cx, path.to_string());
            return;
        }
        if let Some(profile) = value.get("set_profile").and_then(|v| v.as_str()) {
            self.set_profile(profile.to_string(), cx);
        }
    }

    fn push(&mut self, push: &Push, _cx: &mut Cx) {
        match push {
            Push::Chat { chat, item } if *chat == self.chat => match item {
                ChatPush::Reset { snapshot } => {
                    self.project = Some(snapshot.summary.project.clone());
                    self.summary = Some(snapshot.summary.clone());
                    self.live_text = snapshot.live_text.clone();
                    self.live_reasoning = snapshot.live_reasoning.clone();
                    self.more_before = snapshot.more_before;
                    self.running.clear();
                    self.snapshot = Some(snapshot.clone());
                    // A reset drops any history request and invalidates cached transcript
                    // previews, so a stale tag or a late decode from before this reset can
                    // never surface against the new content. The compose job is left running:
                    // it belongs to the draft, which a transcript reset does not touch.
                    self.history_tag = None;
                    self.history_failed = false;
                    self.invalidate_preview_jobs();
                    self.raster_cache.clear();
                    self.raster_cache_order.clear();
                    self.enlarged = None;
                    self.rebuild_transcript();
                }
                ChatPush::Record { record } => self.apply_record_push(record),
                ChatPush::Live { event } => self.apply_live_push(event),
            },
            Push::Overview { overview } => {
                if let Some(summary) = overview.chats.iter().find(|s| s.id == self.chat) {
                    self.project = Some(summary.project.clone());
                    self.summary = Some(summary.clone());
                }
            }
            Push::TermExited { term, .. } => {
                if let Some((pending_term, path)) = self.pending_edit_term.take() {
                    if &pending_term == term {
                        if let Ok(text) = std::fs::read_to_string(&path) {
                            self.prompt.buffer.set_text(&gakode_core::sanitize(&text));
                        }
                        let _ = std::fs::remove_file(&path);
                    } else {
                        self.pending_edit_term = Some((pending_term, path));
                    }
                }
            }
            _ => {}
        }
    }

    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) {
        if Some(tag) == self.pending_edit_tag {
            self.pending_edit_tag = None;
            if let ClientResult::Ok {
                value: ClientResponse::Term { id },
            } = result
            {
                if let Some(path) = self.pending_edit_path.take() {
                    self.pending_edit_term = Some((id.clone(), path));
                }
                cx.act(Action::Open {
                    spec: ViewSpec::term(id),
                    place: Place::Split,
                });
            }
            return;
        }
        if Some(tag) == self.watch_tag {
            self.watch_tag = None;
            if let ClientResult::Err { error } = result {
                cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: error.to_string(),
                });
            }
            return;
        }
        if let Some((profile_tag, profile)) = self.pending_profile.clone()
            && tag == profile_tag
        {
            self.pending_profile = None;
            match result {
                ClientResult::Err {
                    error: ServiceError::EngineChange,
                } => {
                    for action in engine_change_actions(self.project.clone(), profile) {
                        cx.act(action);
                    }
                }
                ClientResult::Err { error } => {
                    cx.act(Action::Notice {
                        level: NoticeLevel::Error,
                        text: error.to_string(),
                    });
                }
                ClientResult::Ok { .. } => {}
            }
            return;
        }
        if let Some((add_tag, path)) = self.pending_add_file.clone()
            && tag == add_tag
        {
            self.pending_add_file = None;
            let ok = if let ClientResult::Ok {
                value: ClientResponse::Tool { result },
            } = result
                && result.status == ToolStatus::Ok
            {
                let text = result
                    .content
                    .iter()
                    .find_map(|c| match c {
                        ToolContent::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                self.prompt.buffer.insert(&fenced_block(&path, &text));
                true
            } else {
                false
            };
            if !ok {
                cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: format!("could not read {path}"),
                });
            }
            return;
        }
        if self.pending_files.as_ref().map(|pending| pending.tag) == Some(tag) {
            self.files_response(result, cx);
            return;
        }
        if Some(tag) == self.history_tag {
            self.history_tag = None;
            match result {
                ClientResult::Ok {
                    value: ClientResponse::Records { records },
                } => {
                    self.apply_history(records.clone());
                }
                ClientResult::Err { error } => {
                    // `more_before` stays as is, so the page can still be retried, but only
                    // once the user deliberately asks again (see `maybe_load_more_history`).
                    self.history_failed = true;
                    cx.act(Action::Notice {
                        level: NoticeLevel::Error,
                        text: error.to_string(),
                    });
                }
                ClientResult::Ok { .. } => {}
            }
            return;
        }
        if let Some(pending) = &self.pending_send
            && tag == pending.tag
        {
            let pending_send = self.pending_send.take().expect("checked above");
            match result {
                ClientResult::Ok { .. } => {
                    // Clear the chip only if it is still the image that was sent (it may
                    // have been removed and replaced while the request was in flight), and
                    // the draft only if it still matches exactly what was sent, so anything
                    // typed in the meantime is never erased.
                    if pending_send.image_id.is_none()
                        || pending_send.image_id == self.active_compose_id
                    {
                        self.prompt.remove_image();
                        self.active_compose_id = None;
                    }
                    if self.prompt.buffer.text() == pending_send.sent_text {
                        self.prompt.buffer.set_text("");
                    }
                }
                ClientResult::Err { error } => {
                    // No automatic resend: the draft and the staged image both stay in
                    // place so the user can retry.
                    cx.act(Action::Notice {
                        level: NoticeLevel::Error,
                        text: error.to_string(),
                    });
                }
            }
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        // Drained on every draw, before anything else is laid out or painted; this only
        // reads an already-computed channel, no I/O.
        self.drain_image_jobs();
        let attention_item = self.current_attention_owned(cx);
        if let Some(item) = &attention_item {
            self.sync_attention_state(item);
        }
        let (attention_lines, focus) = match &attention_item {
            Some(item) => self.attention_lines(item, cx.theme, self.pending_count(cx)),
            None => (Vec::new(), 0),
        };
        let attention_rows = match attention_item.as_ref().map(|item| &item.body) {
            Some(AttentionBody::Question { .. }) => {
                wrapped_rows(&attention_lines, area.width, area.height).max(ATTENTION_ROWS)
            }
            Some(AttentionBody::Approval { .. }) => ATTENTION_ROWS,
            None => 0,
        };
        if self.cols != area.width {
            self.set_cols(area.width);
        }
        let wrapped_prompt = self.wrapped_prompt(area.width);
        let layout = chat_layout(area.height, attention_rows, wrapped_prompt.0.len());
        let progress = self.progress_line(cx).filter(|_| layout.transcript > 1);
        let transcript_rows = layout.transcript - u16::from(progress.is_some());
        let header_area = Rect::new(area.x, area.y, area.width, layout.header);
        let transcript_area =
            Rect::new(area.x, area.y + layout.header, area.width, transcript_rows);
        if let Some(progress) = &progress {
            buf.set_line(area.x, transcript_area.bottom(), progress, area.width);
        }
        let attention_area = Rect::new(
            area.x,
            area.y + layout.header + layout.transcript,
            area.width,
            layout.attention,
        );
        let prompt_area = Rect::new(
            area.x,
            area.y + layout.header + layout.transcript + layout.attention,
            area.width,
            layout.prompt,
        );
        self.transcript_rows = transcript_rows;
        self.prompt_rows = layout.prompt.saturating_sub(1);
        self.sync_transcript_view();
        self.ensure_visible_images_decoding();
        self.render_header(header_area, buf, cx.theme);
        let transcript_cursor = self.render_transcript(transcript_area, buf, cx);
        if cx.focused
            && !self.editing
            && let Some(cell) = transcript_cursor.and_then(|at| buf.cell_mut(at))
        {
            cell.modifier.insert(Modifier::REVERSED);
        }
        if attention_item.is_some() {
            let focus_end = wrapped_rows(&attention_lines[..=focus], area.width, FOCUS_SCAN_ROWS);
            let scroll = focus_end.saturating_sub(attention_area.height);
            Widget::render(
                Paragraph::new(attention_lines)
                    .wrap(Wrap { trim: false })
                    .scroll((scroll, 0)),
                attention_area,
                buf,
            );
            extend_tint(attention_area, buf, cx.theme);
        }
        let question_free_text = matches!(
            &attention_item,
            Some(item) if matches!(&item.body, AttentionBody::Question { allow_freeform: true, .. })
        );
        let cursor = self.render_prompt(prompt_area, buf, cx, question_free_text, wrapped_prompt);
        if cx.focused {
            // `CompletionList::render` draws at the bottom of the rect it is given; when the
            // transcript itself has no rows, anchor to everything above the prompt instead
            // (an empty transcript rect would make it draw nothing at all).
            let above = if transcript_area.height == 0 {
                Rect::new(
                    area.x,
                    area.y,
                    area.width,
                    prompt_area.y.saturating_sub(area.y),
                )
            } else {
                transcript_area
            };
            self.render_completion(above, buf, cx.theme);
        }
        // RET-enlarge paints fitted to the whole pane, over the chat just drawn above; it
        // never replaces this `render()`'s normal output, only overlays it for this frame.
        if let Some(key) = self.enlarged {
            self.render_enlarged(key, area, buf, color_capable(), cx.theme);
            return None;
        }
        cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::Paint;
    use gakode_contracts::testing::chat_summary;
    use gakode_contracts::{Message, Overview, Role, ToolCall, ToolResult};

    #[test]
    fn needs_unjailed_confirmation_only_when_turning_on_in_an_unjailed_project() {
        assert!(needs_unjailed_confirmation(true, false));
        assert!(!needs_unjailed_confirmation(true, true));
        assert!(!needs_unjailed_confirmation(false, false));
    }

    #[test]
    fn auto_edit_action_confirms_first_in_an_unjailed_project() {
        let chat = ChatId::new();
        let Action::Confirm { yes, .. } = auto_edit_action(chat, true, false) else {
            panic!("expected a confirm action")
        };
        assert_eq!(yes.len(), 1);
        let Action::Request { req, then } = &yes[0] else {
            panic!("expected a request action")
        };
        assert!(matches!(then, Then::Nothing));
        let ClientRequest::ChatUpdate { change, .. } = req else {
            panic!("expected a ChatUpdate request")
        };
        assert!(matches!(change, ChatChange::AutoEdit { on: true }));
    }

    #[test]
    fn auto_edit_action_runs_immediately_in_a_jailed_project() {
        let chat = ChatId::new();
        let Action::Request { req, then } = auto_edit_action(chat, true, true) else {
            panic!("expected a request action")
        };
        assert!(matches!(then, Then::Nothing));
        let ClientRequest::ChatUpdate { change, .. } = req else {
            panic!("expected a ChatUpdate request")
        };
        assert!(matches!(change, ChatChange::AutoEdit { on: true }));
    }

    #[test]
    fn delete_actions_with_and_new_also_creates_a_chat_in_the_same_project() {
        let chat = ChatId::new();
        let project = ProjectId::from_root(std::path::Path::new("/tmp/gakode-test-project"));
        let actions = delete_actions(chat, Some(project), true);
        assert!(actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatDelete { .. },
                ..
            }
        )));
        assert!(actions.iter().any(|a| matches!(a, Action::CloseWindow)));
        assert!(actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatCreate { .. },
                then: Then::Open {
                    place: Place::Current
                }
            }
        )));
    }

    #[test]
    fn delete_actions_without_and_new_does_not_create_a_chat() {
        let chat = ChatId::new();
        let actions = delete_actions(chat, None, false);
        assert_eq!(actions.len(), 2);
        assert!(!actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatCreate { .. },
                ..
            }
        )));
    }

    #[test]
    fn engine_change_actions_offer_a_new_chat_with_the_new_profile() {
        let project = ProjectId::from_root(std::path::Path::new("/tmp/gakode-test-project"));
        let actions = engine_change_actions(Some(project), "private".to_string());
        assert_eq!(actions.len(), 1);
        let Action::Confirm { yes, .. } = &actions[0] else {
            panic!("expected a confirm action")
        };
        assert_eq!(yes.len(), 1);
        let Action::Request { req, then } = &yes[0] else {
            panic!("expected a request action")
        };
        assert!(matches!(
            then,
            Then::Open {
                place: Place::Current
            }
        ));
        let ClientRequest::ChatCreate { new } = req else {
            panic!("expected a ChatCreate request")
        };
        assert_eq!(new.profile.as_deref(), Some("private"));
    }

    #[test]
    fn engine_change_actions_without_a_project_offers_nothing() {
        assert!(engine_change_actions(None, "private".to_string()).is_empty());
    }

    #[test]
    fn fenced_block_wraps_sanitized_content_in_a_fence_named_by_path() {
        let block = fenced_block("a.rs", "hi\u{1b}there");
        assert!(block.contains("a.rs"));
        assert!(block.contains("hithere"));
        assert!(!block.contains('\u{1b}'));
    }

    #[test]
    fn state_label_describes_rate_limited_and_failed_states() {
        assert_eq!(
            state_label(&ChatState::RateLimited { until: Some(42) }),
            "rate limited until 42"
        );
        assert_eq!(
            state_label(&ChatState::Failed {
                message: "boom".into()
            }),
            "failed: boom"
        );
        assert_eq!(state_label(&ChatState::Interrupted), "interrupted");
        assert_eq!(state_label(&ChatState::Idle), "idle");
    }

    #[test]
    fn layout_heights_reserve_the_header_and_bordered_prompt_rows() {
        let (transcript, prompt) = layout_heights_without_attention(24, 1);
        assert_eq!(prompt, 3);
        assert_eq!(transcript, 19);
    }

    #[test]
    fn wrap_line_wraps_at_the_exact_width() {
        let (rows, cursor) = wrap_line("abcdef", 3, Some(3));
        assert_eq!(rows, vec!["abc".to_string(), "def".to_string()]);
        assert_eq!(cursor, Some((1, 0)));
    }

    #[test]
    fn wrap_line_wraps_by_cell_width_not_grapheme_count() {
        let (rows, _) = wrap_line("ab你cd", 3, None);
        assert_eq!(
            rows,
            vec!["ab".to_string(), "你c".to_string(), "d".to_string()]
        );
    }

    #[test]
    fn wrap_line_draws_a_tab_as_one_space() {
        let (rows, cursor) = wrap_line("a\tb", 10, Some(1));
        assert_eq!(rows, vec!["a b".to_string()]);
        assert_eq!(cursor, Some((0, 1)));
    }

    #[test]
    fn wrap_line_cursor_past_an_exactly_full_row_starts_a_new_one() {
        let (rows, cursor) = wrap_line("abc", 3, Some(3));
        assert_eq!(rows, vec!["abc".to_string(), String::new()]);
        assert_eq!(cursor, Some((1, 0)));
    }

    #[test]
    fn wrap_line_cursor_on_a_zero_width_grapheme_after_an_exact_full_row_stays_within_width() {
        let (rows, cursor) = wrap_line("abc\u{200b}", 3, Some(3));
        assert_eq!(rows, vec!["abc".to_string()]);
        assert_eq!(cursor, Some((0, 2)));
    }

    #[test]
    fn wrap_prompt_lines_handles_more_than_three_buffer_lines() {
        let lines = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        let (rows, cursor) = wrap_prompt_lines(&lines, 10, Pos { line: 3, col: 0 });
        assert_eq!(rows, lines);
        assert_eq!(cursor, (3, 0));
    }

    fn record(seq: u64, body: LogBody) -> LogRecord {
        LogRecord {
            v: 1,
            seq,
            at: seq,
            body,
        }
    }

    fn text_message(role: Role, text: &str) -> Message {
        Message {
            role,
            parts: vec![Part::Text {
                text: text.to_string(),
            }],
        }
    }

    fn snapshot(chat: &ChatId, records: Vec<LogRecord>) -> ChatSnapshot {
        ChatSnapshot {
            summary: chat_summary(chat.as_str(), ChatState::Idle),
            records,
            more_before: None,
            live_text: String::new(),
            live_reasoning: String::new(),
        }
    }

    struct ReferenceReplay {
        view: ChatView,
        rebuilds: usize,
    }

    impl ReferenceReplay {
        fn new(snapshot: ChatSnapshot) -> Self {
            let mut view = ChatView::new(snapshot.summary.id.clone());
            view.snapshot = Some(snapshot);
            let mut reference = Self { view, rebuilds: 0 };
            reference.rebuild();
            reference
        }

        fn rebuild(&mut self) {
            let view = &mut self.view;
            let records: &[LogRecord] = view
                .snapshot
                .as_ref()
                .map(|s| s.records.as_slice())
                .unwrap_or(&[]);
            let built = transcript::build(
                records,
                &view.live_text,
                &view.live_reasoning,
                &view.expanded,
            );
            let was_at_bottom = view.transcript.cursor().line + 1 >= view.tlines.len().max(1);
            let mut tlines = built.lines;
            let mut text = built.text;
            for (call, info) in &view.running {
                let line = format!("⏵ {} {}", info.name, gakode_core::sanitize(&info.detail));
                transcript::append_running_line(&mut tlines, &mut text, call, line);
            }
            view.tlines = tlines;
            let old_cursor = view.transcript.cursor();
            view.transcript.set_text(&text);
            let max_line = view.tlines.len().saturating_sub(1);
            if was_at_bottom {
                view.move_to_bottom();
            } else {
                view.transcript.set_cursor(Pos {
                    line: old_cursor.line.min(max_line),
                    col: 0,
                });
            }
            view.sync_transcript_view();
            self.rebuilds += 1;
        }

        fn apply_record(&mut self, record: LogRecord) {
            let view = &mut self.view;
            if let Some(snapshot) = &mut view.snapshot {
                snapshot.records.push(record.clone());
            }
            if let LogBody::Message { message, .. } = &record.body {
                for part in &message.parts {
                    if let Part::ToolOutput { call_id, .. } = part {
                        view.running.remove(call_id);
                    }
                }
            }
            if matches!(record.body, LogBody::Message { .. }) {
                view.live_text.clear();
                view.live_reasoning.clear();
            }
            self.rebuild();
        }

        fn apply_live(&mut self, event: &LiveEvent) {
            let view = &mut self.view;
            match event {
                LiveEvent::TextDelta { text } => view.live_text.push_str(text),
                LiveEvent::ReasoningDelta { text } => view.live_reasoning.push_str(text),
                LiveEvent::StepReset => {
                    view.live_text.clear();
                    view.live_reasoning.clear();
                }
                LiveEvent::ToolRunning { call, name, detail } => {
                    view.running.insert(
                        call.clone(),
                        RunningInfo {
                            name: name.clone(),
                            detail: detail.clone(),
                        },
                    );
                }
                LiveEvent::ToolProgress { call, text } => {
                    if let Some(info) = view.running.get_mut(call) {
                        info.detail = text.clone();
                    }
                }
                _ => {}
            }
            self.rebuild();
        }

        fn toggle_fold(&mut self, call: &CallId) {
            let fold = FoldId::Call(call.clone());
            if !self.view.expanded.remove(&fold) {
                self.view.expanded.insert(fold);
            }
            self.rebuild();
        }

        fn assert_matches(&self, view: &ChatView) {
            assert_eq!(self.view.tlines, view.tlines);
            assert_eq!(self.view.transcript.text(), view.transcript.text());
            assert_eq!(self.view.transcript.cursor(), view.transcript.cursor());
            assert_eq!(self.view.transcript_top, view.transcript_top);
        }
    }

    #[test]
    fn replay_matches_full_reference_after_every_event() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let tool_call_id = CallId::new();
        let tool_call = ToolCall {
            id: tool_call_id.clone(),
            provider_id: "p-1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path":"src/main.rs"}),
        };

        let seed = vec![record(
            1,
            LogBody::Message {
                turn: turn.clone(),
                message: text_message(Role::User, "seed"),
            },
        )];

        let mut view = ChatView::new(chat.clone());
        let initial_snapshot = snapshot(&chat, seed.clone());
        view.project = Some(initial_snapshot.summary.project.clone());
        view.summary = Some(initial_snapshot.summary.clone());
        view.more_before = initial_snapshot.more_before;
        view.running.clear();
        view.snapshot = Some(initial_snapshot);
        view.rebuild_transcript();
        let mut reference = ReferenceReplay::new(snapshot(&chat, seed));
        reference.assert_matches(&view);

        let metadata = [
            record(
                2,
                LogBody::TurnStarted {
                    turn: turn.clone(),
                    model: gakode_core::config::ModelRef {
                        provider: "anthropic".into(),
                        model: "claude".into(),
                    },
                    variant: None,
                    command: None,
                },
            ),
            record(
                3,
                LogBody::Changed {
                    change: ChatChange::Title {
                        title: "renamed".into(),
                    },
                },
            ),
        ];
        for item in metadata {
            view.apply_record_push(&item);
            reference.apply_record(item);
            reference.assert_matches(&view);
        }

        view.apply_record_push(&record(
            4,
            LogBody::Message {
                turn: turn.clone(),
                message: text_message(Role::User, "**hi** café"),
            },
        ));
        reference.apply_record(record(
            4,
            LogBody::Message {
                turn: turn.clone(),
                message: text_message(Role::User, "**hi** café"),
            },
        ));
        reference.assert_matches(&view);

        view.apply_live_push(&LiveEvent::ReasoningDelta {
            text: "thinking".into(),
        });
        reference.apply_live(&LiveEvent::ReasoningDelta {
            text: "thinking".into(),
        });
        reference.assert_matches(&view);

        view.transcript.set_cursor(Pos { line: 0, col: 0 });
        view.sync_transcript_view();
        reference
            .view
            .transcript
            .set_cursor(Pos { line: 0, col: 0 });
        reference.view.sync_transcript_view();
        view.apply_live_push(&LiveEvent::TextDelta {
            text: "first Δ".into(),
        });
        reference.apply_live(&LiveEvent::TextDelta {
            text: "first Δ".into(),
        });
        assert!(view.transcript.text().contains("first Δ"));
        reference.assert_matches(&view);

        let markdown_deltas = [" **bo", "ld**", " and `co", "de`"];
        for delta in markdown_deltas {
            view.apply_live_push(&LiveEvent::TextDelta { text: delta.into() });
            reference.apply_live(&LiveEvent::TextDelta { text: delta.into() });
            let reference_text = reference.view.transcript.text().to_string();
            let view_text = view.transcript.text().to_string();
            let reference_suffix = reference_text
                .rsplit_once('\n')
                .map_or(reference_text.as_str(), |(_, suffix)| suffix);
            let view_suffix = view_text
                .rsplit_once('\n')
                .map_or(view_text.as_str(), |(_, suffix)| suffix);
            assert_eq!(view_suffix, reference_suffix);
            reference.assert_matches(&view);
        }

        for _ in 0..100 {
            view.apply_live_push(&LiveEvent::TextDelta {
                text: "x".repeat(16),
            });
            reference.apply_live(&LiveEvent::TextDelta {
                text: "x".repeat(16),
            });
            reference.assert_matches(&view);
        }

        view.apply_live_push(&LiveEvent::ToolRunning {
            call: tool_call_id.clone(),
            name: "read_file".into(),
            detail: "0/2".into(),
        });
        reference.apply_live(&LiveEvent::ToolRunning {
            call: tool_call_id.clone(),
            name: "read_file".into(),
            detail: "0/2".into(),
        });
        reference.assert_matches(&view);

        view.apply_live_push(&LiveEvent::ToolProgress {
            call: tool_call_id.clone(),
            text: "1/2".into(),
        });
        reference.apply_live(&LiveEvent::ToolProgress {
            call: tool_call_id.clone(),
            text: "1/2".into(),
        });
        reference.assert_matches(&view);

        view.apply_live_push(&LiveEvent::StepReset);
        reference.apply_live(&LiveEvent::StepReset);
        reference.assert_matches(&view);

        let tool_output = record(
            5,
            LogBody::Message {
                turn: turn.clone(),
                message: Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::ToolCall {
                            call: tool_call.clone(),
                        },
                        Part::ToolOutput {
                            call_id: tool_call.id.clone(),
                            provider_id: "p-1".into(),
                            result: ToolResult {
                                status: ToolStatus::Ok,
                                content: vec![ToolContent::Text {
                                    text: "line1\nline2".into(),
                                }],
                                display: None,
                            },
                        },
                    ],
                },
            },
        );
        view.apply_record_push(&tool_output);
        reference.apply_record(tool_output);
        reference.assert_matches(&view);

        let fold_line = view
            .tlines
            .iter()
            .position(|line| line.fold == Some(FoldId::Call(tool_call_id.clone())))
            .expect("expected a tool fold line");
        view.transcript.set_cursor(Pos {
            line: fold_line,
            col: 0,
        });
        view.toggle_fold();
        reference.view.transcript.set_cursor(Pos {
            line: fold_line,
            col: 0,
        });
        reference.toggle_fold(&tool_call_id);
        reference.assert_matches(&view);

        let cancelled = record(
            6,
            LogBody::TurnFinished {
                turn: turn.clone(),
                outcome: gakode_contracts::FinishKind::Cancelled,
                error: None,
            },
        );
        view.apply_record_push(&cancelled);
        reference.apply_record(cancelled);
        reference.assert_matches(&view);

        let fenced = record(
            7,
            LogBody::Message {
                turn: turn.clone(),
                message: text_message(Role::Assistant, "see\n\n```rust,ignore\nfn main() {}\n```"),
            },
        );
        view.apply_record_push(&fenced);
        reference.apply_record(fenced);
        reference.assert_matches(&view);

        let failed = record(
            8,
            LogBody::TurnFinished {
                turn,
                outcome: gakode_contracts::FinishKind::Failed,
                error: Some("boom".into()),
            },
        );
        view.apply_record_push(&failed);
        reference.apply_record(failed);
        reference.assert_matches(&view);

        let reset_records = vec![record(
            9,
            LogBody::Notice {
                text: "after reset".into(),
            },
        )];
        let reset_snapshot = snapshot(&chat, reset_records.clone());
        view.project = Some(reset_snapshot.summary.project.clone());
        view.summary = Some(reset_snapshot.summary.clone());
        view.live_text = reset_snapshot.live_text.clone();
        view.live_reasoning = reset_snapshot.live_reasoning.clone();
        view.more_before = reset_snapshot.more_before;
        view.running.clear();
        view.snapshot = Some(reset_snapshot);
        view.rebuild_transcript();
        reference = ReferenceReplay::new(snapshot(&chat, reset_records));
        reference.assert_matches(&view);
    }

    #[test]
    fn streaming_after_multi_line_reasoning_matches_full_reference() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let mut view = ChatView::new(chat.clone());
        let seed = snapshot(
            &chat,
            vec![record(
                1,
                LogBody::Message {
                    turn: turn.clone(),
                    message: text_message(Role::User, "seed"),
                },
            )],
        );
        let mut reference = ReferenceReplay::new(seed.clone());
        view.snapshot = Some(seed);
        view.rebuild_transcript();
        reference.assert_matches(&view);

        // A multi-line reasoning delta is held as one `TLine` with embedded newlines while
        // live (see `push_live_lines`), so this is the case where `refresh_tail`'s tail
        // spans several buffer lines from a single transcript line.
        let reasoning = LiveEvent::ReasoningDelta {
            text: "first line\nsecond line\nthird line".into(),
        };
        view.apply_live_push(&reasoning);
        reference.apply_live(&reasoning);
        reference.assert_matches(&view);

        for delta in ["more ", "thinking ", "still going"] {
            let event = LiveEvent::ReasoningDelta { text: delta.into() };
            view.apply_live_push(&event);
            reference.apply_live(&event);
            reference.assert_matches(&view);
        }

        let text_delta = LiveEvent::TextDelta {
            text: "answer".into(),
        };
        view.apply_live_push(&text_delta);
        reference.apply_live(&text_delta);
        reference.assert_matches(&view);
    }

    #[test]
    fn streaming_after_a_notice_with_a_line_break_matches_full_reference() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let mut view = ChatView::new(chat.clone());
        let seed = snapshot(
            &chat,
            vec![record(
                1,
                LogBody::Message {
                    turn: turn.clone(),
                    message: text_message(Role::User, "seed"),
                },
            )],
        );
        let mut reference = ReferenceReplay::new(seed.clone());
        view.snapshot = Some(seed);
        view.rebuild_transcript();
        reference.assert_matches(&view);

        // `push_plain` does not split a notice's text on `\n`, so this commits one `TLine`
        // that spans two buffer lines, exercising `committed_buffer_lines` counted from
        // `joined_text` rather than from the `TLine` count.
        let notice = record(
            2,
            LogBody::Notice {
                text: "line one\nline two".into(),
            },
        );
        view.apply_record_push(&notice);
        reference.apply_record(notice);
        reference.assert_matches(&view);

        for delta in ["first", " second", " third"] {
            let event = LiveEvent::TextDelta { text: delta.into() };
            view.apply_live_push(&event);
            reference.apply_live(&event);
            reference.assert_matches(&view);
        }
    }

    fn streaming_turn(turn: &gakode_core::TurnId, seq: u64) -> [LogRecord; 3] {
        [
            record(
                seq,
                LogBody::TurnStarted {
                    turn: turn.clone(),
                    model: gakode_core::config::ModelRef {
                        provider: "anthropic".into(),
                        model: "claude".into(),
                    },
                    variant: None,
                    command: None,
                },
            ),
            record(
                seq + 1,
                LogBody::Changed {
                    change: ChatChange::Title { title: "t".into() },
                },
            ),
            record(
                seq + 2,
                LogBody::Message {
                    turn: turn.clone(),
                    message: text_message(Role::User, "user"),
                },
            ),
        ]
    }

    #[test]
    fn only_committed_messages_rebuild_after_seed_sequence() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let mut view = ChatView::new(chat.clone());
        let seed = snapshot(
            &chat,
            vec![record(
                1,
                LogBody::Message {
                    turn: turn.clone(),
                    message: text_message(Role::User, "seed"),
                },
            )],
        );
        let mut reference = ReferenceReplay::new(seed.clone());
        view.snapshot = Some(seed);
        view.rebuild_transcript();
        let baseline = view.committed_rebuilds;
        for item in streaming_turn(&turn, 2) {
            view.apply_record_push(&item);
            reference.apply_record(item);
            reference.assert_matches(&view);
        }
        assert_eq!(view.committed_rebuilds - baseline, 1);
        let first = LiveEvent::TextDelta { text: "a".into() };
        view.apply_live_push(&first);
        reference.apply_live(&first);
        reference.assert_matches(&view);
        assert!(view.transcript.text().ends_with("\na"));
        let before_burst = reference.rebuilds;
        let delta = LiveEvent::TextDelta { text: "b".into() };
        for _ in 0..100 {
            view.apply_live_push(&delta);
            reference.apply_live(&delta);
            reference.assert_matches(&view);
        }
        assert_eq!(reference.rebuilds - before_burst, 100);
        assert_eq!(view.committed_rebuilds - baseline, 1);
        let reply = format!("a{}", "b".repeat(100));
        let committed = record(
            5,
            LogBody::Message {
                turn,
                message: text_message(Role::Assistant, &reply),
            },
        );
        view.apply_record_push(&committed);
        reference.apply_record(committed);
        reference.assert_matches(&view);
        assert_eq!(view.transcript.text().matches(&reply).count(), 1);
        assert_eq!(view.snapshot.as_ref().unwrap().records.len(), 5);
        assert_eq!(view.committed_rebuilds - baseline, 2);
    }

    #[test]
    fn live_delta_keeps_cursor_when_reader_is_not_at_bottom() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![
                record(
                    1,
                    LogBody::Message {
                        turn: turn.clone(),
                        message: text_message(Role::User, "a"),
                    },
                ),
                record(
                    2,
                    LogBody::Message {
                        turn,
                        message: text_message(Role::Assistant, "b"),
                    },
                ),
            ],
        ));
        view.rebuild_transcript();
        view.transcript.set_cursor(Pos { line: 0, col: 0 });
        view.sync_transcript_view();

        view.apply_live_push(&LiveEvent::TextDelta {
            text: "first".into(),
        });

        assert_eq!(view.transcript.cursor().line, 0);
        assert!(view.transcript.text().contains("first"));
    }

    /// Finds the first row whose rendered text contains `needle`.
    fn find_row(buf: &Buffer, area: Rect, needle: &str) -> u16 {
        (area.y..area.y + area.height)
            .find(|&y| buf_text_row(buf, area, y).contains(needle))
            .unwrap_or_else(|| panic!("expected a rendered row containing {needle:?}"))
    }

    /// The cell at the first occurrence of `substr` within row `y`.
    fn cell_at<'a>(buf: &'a Buffer, area: Rect, y: u16, substr: &str) -> &'a ratatui::buffer::Cell {
        let row = buf_text_row(buf, area, y);
        let x = row
            .find(substr)
            .unwrap_or_else(|| panic!("expected {substr:?} on row {row:?}")) as u16;
        buf.cell((area.x + x, y)).unwrap()
    }

    fn last_column_bg(buf: &Buffer, area: Rect, y: u16) -> Color {
        buf.cell((area.x + area.width - 1, y)).unwrap().bg
    }

    #[test]
    fn highlight_chat_fence_with_a_blank_first_line_keeps_each_lines_own_colour() {
        let mut view = ChatView::new(ChatId::new());
        view.apply_live_push(&LiveEvent::TextDelta {
            text: "```rust\n\n// c\nfn main() {}\n```".into(),
        });
        gakode_highlight::settle();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        // On the buggy index-by-counter code, the blank first line is skipped by the
        // overlap test and every later line is coloured as the line before it: the
        // comment renders with no colour at all, and the keyword renders as a comment.
        let comment_row = find_row(&buf, area, "// c");
        assert_eq!(cell_at(&buf, area, comment_row, "/").fg, theme.comment);

        let keyword_row = find_row(&buf, area, "fn main");
        assert_eq!(cell_at(&buf, area, keyword_row, "fn").fg, theme.keyword);
    }

    #[test]
    fn highlight_chat_fence_with_a_blank_middle_line_keeps_each_lines_own_colour() {
        let mut view = ChatView::new(ChatId::new());
        view.apply_live_push(&LiveEvent::TextDelta {
            text: "```rust\nlet a = 1;\n\nfn main() {}\n```".into(),
        });
        gakode_highlight::settle();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        let keyword_row = find_row(&buf, area, "fn main");
        assert_eq!(cell_at(&buf, area, keyword_row, "fn").fg, theme.keyword);
    }

    #[test]
    fn highlight_chat_live_delta_keeps_earlier_code_colours_without_settling_again() {
        let mut view = ChatView::new(ChatId::new());
        view.apply_live_push(&LiveEvent::TextDelta {
            text: "```rust\nfn one() {}\nfn two() {}\n".into(),
        });
        gakode_highlight::settle();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);
        let row_one = find_row(&buf, area, "fn one");
        assert_eq!(cell_at(&buf, area, row_one, "fn").fg, theme.keyword);
        let row_two = find_row(&buf, area, "fn two");
        assert_eq!(cell_at(&buf, area, row_two, "fn").fg, theme.keyword);

        view.apply_live_push(&LiveEvent::TextDelta {
            text: "fn three() {}\n```".into(),
        });
        // No settle() here: the first line is already past the worker's completion point
        // (the last line of a growing block is never marked complete and may legitimately
        // be recomputed once the worker resumes, but the first line can never be rewound
        // and so must still show its colour without waiting for the worker again).
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);
        let row_one = find_row(&buf, area, "fn one");
        assert_eq!(cell_at(&buf, area, row_one, "fn").fg, theme.keyword);
    }

    #[test]
    fn highlight_chat_live_block_keeps_its_colour_once_committed() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let text = "```rust\nfn one() {}\n```";
        view.apply_live_push(&LiveEvent::TextDelta { text: text.into() });
        gakode_highlight::settle();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);
        let row = find_row(&buf, area, "fn one");
        assert_eq!(cell_at(&buf, area, row, "fn").fg, theme.keyword);

        view.snapshot = Some(snapshot(&chat, Vec::new()));
        view.apply_record_push(&record(
            1,
            LogBody::Message {
                turn: gakode_core::TurnId::new(),
                message: Message {
                    role: Role::Assistant,
                    parts: vec![Part::Text {
                        text: text.to_string(),
                    }],
                },
            },
        ));
        // No `settle()`: committing the exact same text must hit the cache synchronously
        // and reuse the already-parsed document (see `rebuild_transcript`'s keep-alive).
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);
        let row = find_row(&buf, area, "fn one");
        assert_eq!(cell_at(&buf, area, row, "fn").fg, theme.keyword);
    }

    #[test]
    fn highlight_chat_inline_code_is_cyan_for_assistant_and_user_text() {
        let chat = ChatId::from("c-highlight-inline");
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![
                record(
                    1,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::Assistant,
                            parts: vec![Part::Text {
                                text: "see `code` here".into(),
                            }],
                        },
                    },
                ),
                record(
                    2,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::User,
                            parts: vec![Part::Text {
                                text: "check `code` too".into(),
                            }],
                        },
                    },
                ),
            ],
        ));
        view.rebuild_transcript();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        let assistant_row = find_row(&buf, area, "see code here");
        assert_eq!(cell_at(&buf, area, assistant_row, "code").fg, theme.cyan);
        assert_ne!(cell_at(&buf, area, assistant_row, "see").fg, theme.cyan);

        let user_row = find_row(&buf, area, "> check code too");
        assert_eq!(cell_at(&buf, area, user_row, "code").fg, theme.cyan);
        assert_ne!(cell_at(&buf, area, user_row, "check").fg, theme.cyan);

        for row in [user_row - 1, user_row] {
            assert_eq!(buf[(0, row)].bg, theme.line);
            assert_eq!(buf[(area.width - 1, row)].bg, theme.line);
        }
        assert_ne!(buf[(0, assistant_row)].bg, theme.line);
    }

    #[test]
    fn highlight_chat_fence_label_controls_keyword_colour() {
        let chat = ChatId::from("c-highlight-label");
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![
                record(
                    1,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::Assistant,
                            parts: vec![Part::Text {
                                text: "```rust,ignore\nfn main() {}\n```".into(),
                            }],
                        },
                    },
                ),
                record(
                    2,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::Assistant,
                            parts: vec![Part::Text {
                                text: "```\nfn plain() {}\n```".into(),
                            }],
                        },
                    },
                ),
                record(
                    3,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::Assistant,
                            parts: vec![Part::Text {
                                text: "```notalanguage\nfn unknown() {}\n```".into(),
                            }],
                        },
                    },
                ),
            ],
        ));
        view.rebuild_transcript();
        gakode_highlight::settle();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 14);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        let labelled_row = find_row(&buf, area, "fn main");
        assert_eq!(cell_at(&buf, area, labelled_row, "fn").fg, theme.keyword);

        let unlabelled_row = find_row(&buf, area, "fn plain");
        assert_eq!(cell_at(&buf, area, unlabelled_row, "fn").fg, theme.fg);

        let unknown_row = find_row(&buf, area, "fn unknown");
        assert_eq!(cell_at(&buf, area, unknown_row, "fn").fg, theme.fg);
    }

    fn plain_tline(text: &str, paint: Paint) -> TLine {
        TLine {
            text: text.to_string(),
            fold: None,
            path: None,
            agent_chat: None,
            message_start: true,
            kind: LineKind::Assistant,
            image: None,
            paint,
        }
    }

    #[test]
    fn highlight_chat_render_transcript_falls_back_to_plain_on_an_invalid_range() {
        use gakode_highlight::{Mark, ProseRole};

        let mut view = ChatView::new(ChatId::new());
        view.apply_live_push(&LiveEvent::TextDelta {
            text: "```rust\nfn f() {}\n```".into(),
        });
        let code_line = view
            .tlines
            .iter()
            .find_map(|l| match &l.paint {
                Paint::Code { line, .. } => Some(line.clone()),
                _ => None,
            })
            .expect("expected a code-painted line");
        view.tlines = vec![
            plain_tline(
                "short",
                Paint::Code {
                    start: 50,
                    line: code_line,
                },
            ),
            plain_tline(
                "hi",
                Paint::Marks(vec![(10..12, Mark::new(ProseRole::Path))]),
            ),
        ];

        let theme = Theme::default();
        let area = Rect::new(0, 0, 20, 4);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        assert!(buf_text_row(&buf, area, 0).contains("short"));
        assert!(buf_text_row(&buf, area, 1).contains("hi"));
    }

    #[test]
    fn highlight_chat_prose_gives_each_kind_of_text_its_own_colour() {
        let chat = ChatId::from("c-highlight-prose");
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![record(
                1,
                LogBody::Message {
                    turn: gakode_core::TurnId::new(),
                    message: Message {
                        role: Role::Assistant,
                        parts: vec![Part::Text {
                            text: "see \"hello\" at src/main.rs and `code` now plain".into(),
                        }],
                    },
                },
            )],
        ));
        view.rebuild_transcript();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 80, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        let row = find_row(&buf, area, "hello");
        let quoted = cell_at(&buf, area, row, "hello").fg;
        let path = cell_at(&buf, area, row, "src/main.rs").fg;
        let code = cell_at(&buf, area, row, "code").fg;
        let plain = cell_at(&buf, area, row, "plain").fg;

        assert_eq!(quoted, theme.quoted_string);
        assert_eq!(path, theme.path);
        assert_eq!(code, theme.inline_code);
        assert_eq!(plain, theme.fg);
        assert_ne!(quoted, path);
        assert_ne!(quoted, code);
        assert_ne!(quoted, plain);
        assert_ne!(path, code);
        assert_ne!(path, plain);
        assert_ne!(code, plain);
    }

    #[test]
    fn highlight_chat_non_diff_tool_output_is_not_tinted_in_the_transcript() {
        let chat = ChatId::from("c-highlight-plain");
        let mut view = ChatView::new(chat.clone());
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "shell_command".into(),
            args: serde_json::json!({}),
        };
        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call.id.clone()));
        view.expanded = expanded;
        view.snapshot = Some(snapshot(
            &chat,
            vec![
                record(
                    1,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::Assistant,
                            parts: vec![Part::ToolCall { call: call.clone() }],
                        },
                    },
                ),
                record(
                    2,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::User,
                            parts: vec![Part::ToolOutput {
                                call_id: call.id,
                                provider_id: "1".into(),
                                result: ToolResult::text("+not a diff"),
                            }],
                        },
                    },
                ),
            ],
        ));
        view.rebuild_transcript();
        let line = view
            .tlines
            .iter()
            .find(|line| line.text.contains("+not a diff"))
            .expect("expected the tool output line");
        assert_eq!(line.paint, Paint::Plain);

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);
        let rendered_y = (area.y..area.y + area.height)
            .find(|&y| buf_text_row(&buf, area, y).contains("+not a diff"))
            .expect("expected the non-diff output line to render");
        // The old heuristic coloured any "  +"/"  -" line green/red regardless of whether it
        // was an actual diff; the sign of a non-diff tool line must now keep the body colour.
        let sign_x = buf_text_row(&buf, area, rendered_y)
            .find('+')
            .expect("expected the sign character on the rendered row") as u16;
        let cell = buf.cell((area.x + sign_x, rendered_y)).unwrap();
        assert_ne!(cell.fg, theme.green);
    }

    #[test]
    fn highlight_chat_expanded_tool_diff_is_tinted() {
        let chat = ChatId::from("c-highlight-tool-diff");
        let mut view = ChatView::new(chat.clone());
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "edit_file".into(),
            args: serde_json::json!({}),
        };
        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call.id.clone()));
        view.expanded = expanded;
        view.snapshot = Some(snapshot(
            &chat,
            vec![
                record(
                    1,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::Assistant,
                            parts: vec![Part::ToolCall { call: call.clone() }],
                        },
                    },
                ),
                record(
                    2,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::User,
                            parts: vec![Part::ToolOutput {
                                call_id: call.id,
                                provider_id: "1".into(),
                                result: ToolResult {
                                    status: ToolStatus::Ok,
                                    content: Vec::new(),
                                    display: Some(ToolDisplay::Diff {
                                        path: "a.rs".into(),
                                        unified: "+fn main() {}\n-let x = 1;\n".into(),
                                    }),
                                },
                            }],
                        },
                    },
                ),
            ],
        ));
        view.rebuild_transcript();
        gakode_highlight::settle();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        let added_row = find_row(&buf, area, "+fn main");
        assert_eq!(cell_at(&buf, area, added_row, "+").fg, theme.green);
        assert_eq!(cell_at(&buf, area, added_row, "fn").fg, theme.keyword);
        assert_eq!(last_column_bg(&buf, area, added_row), theme.diff_added_bg);

        let removed_row = find_row(&buf, area, "-let x");
        assert_eq!(cell_at(&buf, area, removed_row, "-").fg, theme.red);
        assert_eq!(cell_at(&buf, area, removed_row, "let").fg, theme.keyword);
        assert_eq!(
            last_column_bg(&buf, area, removed_row),
            theme.diff_removed_bg
        );
    }

    #[test]
    fn highlight_chat_expanded_tool_diff_wrapped_row_tints_every_row_to_the_last_column() {
        let chat = ChatId::from("c-highlight-wrap-diff");
        let mut view = ChatView::new(chat.clone());
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "edit_file".into(),
            args: serde_json::json!({}),
        };
        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call.id.clone()));
        view.expanded = expanded;
        let unified = format!("+{}\n", "x".repeat(40));
        view.snapshot = Some(snapshot(
            &chat,
            vec![
                record(
                    1,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::Assistant,
                            parts: vec![Part::ToolCall { call: call.clone() }],
                        },
                    },
                ),
                record(
                    2,
                    LogBody::Message {
                        turn: gakode_core::TurnId::new(),
                        message: Message {
                            role: Role::User,
                            parts: vec![Part::ToolOutput {
                                call_id: call.id,
                                provider_id: "1".into(),
                                result: ToolResult {
                                    status: ToolStatus::Ok,
                                    content: Vec::new(),
                                    display: Some(ToolDisplay::Diff {
                                        path: "a.rs".into(),
                                        unified,
                                    }),
                                },
                            }],
                        },
                    },
                ),
            ],
        ));
        view.rebuild_transcript();

        let theme = Theme::default();
        let area = Rect::new(0, 0, 10, 20);
        let mut buf = Buffer::empty(area);
        draw_transcript(&view, area, &mut buf, &theme);

        // "  +" (3) + 40 'x's = 43 cells, wrapped at width 10 into several rows; walk every
        // row that still carries the added line's content and check each is tinted to the
        // last column, rather than assuming an exact row count.
        let first_row = find_row(&buf, area, "+xxxxxxx");
        let mut wrapped_rows = 0;
        for row in first_row..area.y + area.height {
            if !buf_text_row(&buf, area, row).contains('x') {
                break;
            }
            assert_eq!(
                last_column_bg(&buf, area, row),
                theme.diff_added_bg,
                "row {row} must be tinted to the last column"
            );
            wrapped_rows += 1;
        }
        assert!(
            wrapped_rows > 1,
            "expected the added line to wrap across multiple rows, got {wrapped_rows}"
        );
    }

    #[test]
    fn highlight_chat_approval_preview_diff_is_tinted() {
        let chat = ChatId::from("c-highlight-approval-diff");
        let mut view = ChatView::new(chat.clone());
        let item = AttentionItem {
            id: AttentionId::new(),
            project: ProjectId::from("p-test"),
            chat: chat.clone(),
            root_chat: chat,
            agent: "lead".into(),
            call: CallId::new(),
            at: 1,
            body: AttentionBody::Approval {
                tool: "edit_file".into(),
                args: serde_json::json!({}),
                preview: Some(ToolDisplay::Diff {
                    path: "a.rs".into(),
                    unified: "+fn main() {}\n-let x = 1;\n".into(),
                }),
                reason: None,
            },
        };
        let theme = Theme::default();
        let overview = Overview {
            attention: vec![item],
            ..Default::default()
        };
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 60, 20);
        let mut buf = Buffer::empty(area);
        // Builds `approval_diff` (queuing the background parse); settle, then render again
        // to see the populated colours.
        view.render(area, &mut buf, &cx);
        gakode_highlight::settle();
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        let added_row = find_row(&buf, area, "+fn main");
        assert_eq!(cell_at(&buf, area, added_row, "+").fg, theme.green);
        assert_eq!(cell_at(&buf, area, added_row, "fn").fg, theme.keyword);
        assert_eq!(last_column_bg(&buf, area, added_row), theme.diff_added_bg);

        let removed_row = find_row(&buf, area, "-let x");
        assert_eq!(cell_at(&buf, area, removed_row, "-").fg, theme.red);
        assert_eq!(cell_at(&buf, area, removed_row, "let").fg, theme.keyword);
        assert_eq!(
            last_column_bg(&buf, area, removed_row),
            theme.diff_removed_bg
        );
    }

    fn buf_text_row(buf: &Buffer, area: Rect, y: u16) -> String {
        (area.x..area.x + area.width)
            .map(|x| buf.cell((x, y)).unwrap().symbol())
            .collect()
    }

    fn render_cx<'a>(theme: &'a Theme, overview: &'a Overview, focused: bool) -> RenderCx<'a> {
        RenderCx {
            theme,
            focused,
            overview,
            now: 0,
        }
    }

    fn draw_transcript(view: &ChatView, area: Rect, buf: &mut Buffer, theme: &Theme) {
        view.render_transcript(area, buf, &render_cx(theme, &Overview::default(), true));
    }

    fn rows_at(view: &mut ChatView, width: u16, now: u64) -> Vec<String> {
        let (theme, overview) = (Theme::default(), Overview::default());
        let cx = RenderCx {
            now,
            ..render_cx(&theme, &overview, true)
        };
        let area = Rect::new(0, 0, width, 12);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);
        (0..area.height)
            .map(|y| row_text(&buf, area, y).trim_end().to_string())
            .collect()
    }

    fn view_running_a_tool(detail: &str) -> ChatView {
        let mut view = ChatView::new(ChatId::from("c-spin"));
        view.summary = Some(chat_summary("c-spin", ChatState::Tool));
        view.apply_live_push(&LiveEvent::ToolRunning {
            call: CallId::new(),
            name: "shell_command".into(),
            detail: detail.into(),
        });
        view
    }

    #[test]
    fn moving_dots_follow_the_running_tool_and_the_status_line() {
        let mut view = view_running_a_tool("npm test");
        let text = view.transcript.text();
        for (now, dots) in [(0, "."), (500, ".."), (1000, "..."), (1500, ".")] {
            let rows = rows_at(&mut view, 60, now);
            assert!(rows.contains(&format!("⏵ shell_command npm test{dots}")));
            assert_eq!(rows[7], format!("running a tool{dots}"));
        }
        assert_eq!(view.transcript.text(), text, "dots must not be copyable");
    }

    #[test]
    fn dots_stay_visible_on_a_tool_line_cut_at_the_edge() {
        let mut view = view_running_a_tool(&"x".repeat(80));
        let rows = rows_at(&mut view, 30, 1000);
        assert!(
            rows.iter()
                .any(|row| row.starts_with('⏵') && row.ends_with("x..."))
        );
    }

    #[test]
    fn no_status_line_while_the_user_is_waited_for_or_nothing_runs() {
        for state in [
            ChatState::Idle,
            ChatState::Interrupted,
            ChatState::WaitingApproval,
            ChatState::WaitingQuestion,
        ] {
            let mut view = ChatView::new(ChatId::from("c-spin"));
            view.summary = Some(chat_summary("c-spin", state));
            assert_eq!(rows_at(&mut view, 60, 1000)[7], "");
        }
    }

    #[test]
    fn the_last_transcript_line_stays_visible_above_the_status_line() {
        let chat = ChatId::from("c-spin");
        let text = (0..30).map(|i| format!("line {i}\n\n")).collect::<String>();
        let message = text_message(Role::Assistant, &text);
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(&chat, vec![message_record(1, 1, message)]));
        view.summary = Some(chat_summary("c-spin", ChatState::Idle));
        view.rebuild_transcript();
        view.move_to_bottom();
        assert_eq!(rows_at(&mut view, 60, 0)[7], "line 29");

        view.summary = Some(chat_summary("c-spin", ChatState::Thinking));
        let rows = rows_at(&mut view, 60, 0);
        assert_eq!(rows[6], "line 29");
        assert_eq!(rows[7], "thinking.");
    }

    #[test]
    fn render_returns_no_cursor_when_not_editing() {
        let mut view = ChatView::new(ChatId::default());
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        assert_eq!(view.render(area, &mut buf, &cx), None);
    }

    #[test]
    fn render_returns_no_cursor_when_not_focused() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, false);
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        assert_eq!(view.render(area, &mut buf, &cx), None);
    }

    #[test]
    fn render_returns_the_cursor_when_editing_and_focused() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        view.prompt.buffer.insert("hi");
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        assert!(view.render(area, &mut buf, &cx).is_some());
    }

    #[test]
    fn layouts_render_without_a_panic_from_one_to_fourteen_rows() {
        let theme = Theme::default();
        let chat = ChatId::default();
        let item = AttentionItem {
            id: AttentionId::new(),
            project: ProjectId::from("p-test"),
            chat: chat.clone(),
            root_chat: chat.clone(),
            agent: "lead".into(),
            call: CallId::new(),
            at: 1,
            body: AttentionBody::Approval {
                tool: "edit_file".into(),
                args: serde_json::json!({}),
                preview: None,
                reason: None,
            },
        };
        let overview = Overview::default();
        let overview_with_attention = Overview {
            attention: vec![item],
            ..Default::default()
        };
        let cx = render_cx(&theme, &overview, true);
        let cx_with_attention = render_cx(&theme, &overview_with_attention, true);
        for rows in 1..=14u16 {
            for attention_present in [false, true] {
                let layout =
                    chat_layout(rows, if attention_present { ATTENTION_ROWS } else { 0 }, 50);
                assert_eq!(
                    layout.header + layout.transcript + layout.attention + layout.prompt,
                    rows
                );
            }

            let mut view = ChatView::new(chat.clone());
            view.editing = true;
            let area = Rect::new(0, 0, 40, rows);
            let mut buf = Buffer::empty(area);
            view.render(area, &mut buf, &cx);

            let mut view = ChatView::new(chat.clone());
            view.editing = true;
            let mut buf = Buffer::empty(area);
            view.render(area, &mut buf, &cx_with_attention);
        }
    }

    fn row_text(buf: &Buffer, area: Rect, y: u16) -> String {
        (0..area.width)
            .map(|x| {
                buf.cell((area.x + x, y))
                    .map(|cell| cell.symbol())
                    .unwrap_or(" ")
            })
            .collect()
    }

    #[test]
    fn wide_and_tall_prompt_text_scrolls_to_the_cursor_while_editing_and_resets_after() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        // Enter insert mode so the cursor can land exactly at the end of the line (col ==
        // length), matching where it sits right after typing.
        view.prompt.buffer.handle(
            Key {
                code: KeyCode::Char('i'),
                mods: Mods::default(),
            },
            3,
        );
        view.prompt.buffer.insert(&"x".repeat(90));
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 20, 24);

        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &cx);
        assert_eq!(cursor, Some((10, 23)));
        assert_eq!(row_text(&buf, area, 23).trim_end(), "x".repeat(10));

        view.editing = false;
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &cx);
        assert_eq!(cursor, None);
        assert_eq!(row_text(&buf, area, 21).trim_end(), "x".repeat(20));
    }

    #[test]
    fn pending_image_appears_in_the_title_without_taking_a_text_row() {
        let mut view = ChatView::new(ChatId::default());
        view.prompt.buffer.set_text("hello");
        view.prompt.pending_image = Some(crate::attachment::PendingImage {
            path: "/tmp/shot.png".into(),
            media_type: "image/png",
            state: PendingImageState::Ready {
                image: Part::Image {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                },
                raster: Some(Raster {
                    width: 1,
                    height: 1,
                    rgb: vec![0, 0, 0],
                }),
            },
        });
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 60, 24);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        assert!(row_text(&buf, area, 20).contains("[image: /tmp/shot.png]"));
        assert!(row_text(&buf, area, 21).trim_start().starts_with("hello"));
    }

    #[test]
    fn pending_image_path_control_characters_do_not_reach_the_rendered_title() {
        let mut view = ChatView::new(ChatId::default());
        let path = "/tmp/\u{1b}evil\nname.png".to_string();
        view.prompt.pending_image = Some(crate::attachment::PendingImage {
            path: path.clone(),
            media_type: "image/png",
            state: PendingImageState::Loading,
        });
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 60, 24);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        for y in 0..area.height {
            assert!(!row_text(&buf, area, y).chars().any(char::is_control));
        }
        assert_eq!(view.prompt.pending_image.as_ref().unwrap().path, path);
    }

    #[test]
    fn prompt_with_more_than_65535_rows_renders_with_the_cursor_inside_the_prompt_area() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        view.prompt.buffer.set_text(&"\n".repeat(65535));
        view.prompt.buffer.set_cursor(Pos {
            line: 65535,
            col: 0,
        });
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 20, 24);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &cx);

        let Some((_, y)) = cursor else {
            panic!("expected a cursor while editing and focused")
        };
        assert!(y < area.height);
    }

    fn record_at(seq: u64, at: u64, body: LogBody) -> LogRecord {
        LogRecord {
            v: 1,
            seq,
            at,
            body,
        }
    }

    fn message_record(seq: u64, at: u64, message: Message) -> LogRecord {
        record_at(
            seq,
            at,
            LogBody::Message {
                turn: gakode_core::TurnId::new(),
                message,
            },
        )
    }

    fn image_message(role: Role, media_type: &str, data: &str) -> Message {
        Message {
            role,
            parts: vec![Part::Image {
                media_type: media_type.to_string(),
                data: data.to_string(),
            }],
        }
    }

    fn raster(width: u16, height: u16, rgb: Vec<u8>) -> Raster {
        Raster { width, height, rgb }
    }

    /// The smallest valid PNG (1x1, 8-bit grayscale), so a staged image actually resolves
    /// through the real `attachment::prepare` pipeline.
    const TEST_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3A,
        0x7E, 0x9B, 0x55, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x60,
        0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x48, 0xAF, 0xA4, 0x71, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn write_test_png(label: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "gakode-chatview-view-{label}-{}-{nanos}.png",
            std::process::id()
        ));
        std::fs::write(&path, TEST_PNG).expect("write a real temp PNG fixture");
        path.to_str().expect("utf-8 temp path").to_string()
    }

    /// Serializes every test in this binary that dispatches a real job through the
    /// process-wide `image_job_semaphore()`, so they never contend with each other for its
    /// two permits: held for a whole test's body (declared first, so it is released last).
    fn semaphore_test_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    /// Polls `condition` until it is true or `timeout` elapses, instead of a fixed poll
    /// count: each job may itself queue behind the shared semaphore and run a real helper
    /// subprocess with its own multi-second timeout, so a short, fixed number of 1ms polls
    /// can time out even though the job is still healthy.
    async fn wait_until(timeout: std::time::Duration, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if condition() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    #[test]
    fn apply_history_continues_from_seq_not_at_and_preserves_the_visible_anchor() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let mut initial = snapshot(
            &chat,
            vec![message_record(30, 999, text_message(Role::User, "page0"))],
        );
        initial.more_before = Some(30);
        view.more_before = initial.more_before;
        view.snapshot = Some(initial);
        view.rebuild_transcript();
        assert_eq!(view.tlines[view.transcript.cursor().line].text, "> page0");

        view.apply_history(vec![message_record(
            20,
            111,
            text_message(Role::User, "page1"),
        )]);

        assert_eq!(
            view.more_before,
            Some(20),
            "continuation must use seq (20), not at (111)"
        );
        let seqs: Vec<u64> = view
            .snapshot
            .as_ref()
            .unwrap()
            .records
            .iter()
            .map(|r| r.seq)
            .collect();
        assert_eq!(seqs, vec![20, 30]);
        // The previously visible line (page0) keeps its cursor position, shifted down by
        // the newly prepended lines, instead of the
        // viewport jumping to show the new top; with only five lines total the viewport (far
        // taller here) shows everything, so the top stays at 0.
        assert_eq!(view.transcript.cursor().line, 4);
        assert_eq!(view.tlines[4].text, "> page0");
        assert_eq!(view.transcript_top, 0);
    }

    #[test]
    fn apply_history_anchor_stays_properly_scrolled_when_more_content_than_fits() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let records: Vec<LogRecord> = (100..110u64)
            .map(|seq| message_record(seq, seq, text_message(Role::User, "line")))
            .collect();
        let mut initial = snapshot(&chat, records);
        initial.more_before = Some(100);
        view.more_before = initial.more_before;
        view.snapshot = Some(initial);
        view.rebuild_transcript();
        view.transcript_rows = 3;
        view.transcript.set_cursor(Pos { line: 0, col: 0 });
        view.transcript_top = 0;

        view.apply_history(vec![message_record(
            50,
            50,
            text_message(Role::User, "older"),
        )]);

        // The older prompt adds its header, its text and a blank line.
        assert_eq!(view.transcript.cursor().line, 3);
        assert_eq!(view.transcript_top, 3);
        assert!(view.transcript_top <= view.tlines.len() - view.transcript_rows as usize);
    }

    #[test]
    fn apply_history_drops_overlap_by_seq() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let mut initial = snapshot(
            &chat,
            vec![message_record(30, 30, text_message(Role::User, "keep"))],
        );
        initial.more_before = Some(30);
        view.more_before = initial.more_before;
        view.snapshot = Some(initial);
        view.rebuild_transcript();

        // The page claims an already-covered seq (35) alongside a genuinely older one (25);
        // only the older one may be kept.
        view.apply_history(vec![
            message_record(25, 25, text_message(Role::User, "older")),
            message_record(35, 35, text_message(Role::User, "overlap")),
        ]);

        let seqs: Vec<u64> = view
            .snapshot
            .as_ref()
            .unwrap()
            .records
            .iter()
            .map(|r| r.seq)
            .collect();
        assert_eq!(seqs, vec![25, 30]);
    }

    #[test]
    fn apply_history_clears_more_before_on_an_empty_page() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        view.more_before = Some(30);
        view.snapshot = Some(snapshot(
            &chat,
            vec![message_record(30, 30, text_message(Role::User, "x"))],
        ));
        view.rebuild_transcript();

        view.apply_history(Vec::new());

        assert_eq!(view.more_before, None);
        assert_eq!(view.snapshot.as_ref().unwrap().records.len(), 1);
    }

    #[test]
    fn apply_history_clears_more_before_on_a_nonadvancing_page() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let mut initial = snapshot(
            &chat,
            vec![message_record(30, 30, text_message(Role::User, "x"))],
        );
        initial.more_before = Some(30);
        view.more_before = initial.more_before;
        view.snapshot = Some(initial);
        view.rebuild_transcript();

        // A page that fails to move past the current boundary must stop pagination instead
        // of looping forever.
        view.apply_history(vec![message_record(
            30,
            30,
            text_message(Role::User, "repeat"),
        )]);

        assert_eq!(view.more_before, None);
        assert_eq!(view.snapshot.as_ref().unwrap().records.len(), 1);
    }

    #[test]
    fn history_pages_use_seq_not_at_across_three_pages_with_a_concurrent_push() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let mut initial = snapshot(
            &chat,
            vec![message_record(30, 999, text_message(Role::User, "page0"))],
        );
        initial.more_before = Some(30);
        view.more_before = initial.more_before;
        view.snapshot = Some(initial);
        view.rebuild_transcript();

        view.apply_history(vec![message_record(
            20,
            111,
            text_message(Role::User, "page1"),
        )]);
        assert_eq!(view.more_before, Some(20));

        // A concurrent live push arrives between pages; it must not disturb pagination.
        view.apply_record_push(&message_record(
            31,
            31,
            text_message(Role::User, "live-between"),
        ));

        view.apply_history(vec![message_record(
            10,
            222,
            text_message(Role::User, "page2"),
        )]);
        assert_eq!(view.more_before, Some(10));

        view.apply_history(vec![message_record(
            1,
            333,
            text_message(Role::User, "page3"),
        )]);
        assert_eq!(view.more_before, Some(1));

        let seqs: Vec<u64> = view
            .snapshot
            .as_ref()
            .unwrap()
            .records
            .iter()
            .map(|r| r.seq)
            .collect();
        assert_eq!(seqs, vec![1, 10, 20, 30, 31]);
        let unique: HashSet<u64> = seqs.iter().copied().collect();
        assert_eq!(
            unique.len(),
            5,
            "no seq was lost or duplicated across the walk"
        );
    }

    #[test]
    fn tool_result_on_a_newer_page_is_reconciled_once_the_call_arrives_via_history() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
        };
        let output = message_record(
            5,
            5,
            Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: call.id.clone(),
                    provider_id: "1".into(),
                    result: ToolResult::text("done"),
                }],
            },
        );
        view.snapshot = Some(snapshot(&chat, vec![output]));
        view.expanded.insert(FoldId::Call(call.id.clone()));
        view.rebuild_transcript();
        assert!(view.tlines.iter().all(|l| l.fold.is_none()));

        let call_record = message_record(
            1,
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        view.apply_history(vec![call_record]);

        let fold_lines: Vec<&TLine> = view
            .tlines
            .iter()
            .filter(|l| l.fold == Some(FoldId::Call(call.id.clone())))
            .collect();
        assert!(fold_lines.iter().any(|l| l.text.contains("status: Ok")));
        assert!(!view.joined_text.contains("(running)"));
    }

    #[test]
    fn late_job_completion_after_a_reset_is_discarded() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        let stale_generation = view.generation;
        view.invalidate_preview_jobs();
        assert_ne!(view.generation, stale_generation);

        view.image_tx
            .try_send(ImageJobResult {
                kind: ImageJobKind::Thumbnail {
                    key,
                    generation: stale_generation,
                },
                result: Ok(Prepared {
                    image: None,
                    raster: Some(raster(1, 1, vec![1, 2, 3])),
                }),
            })
            .expect("channel has room");
        view.drain_image_jobs();

        assert!(
            !view.raster_cache.contains_key(&key),
            "a stale generation's result must not be cached"
        );
    }

    #[test]
    fn matching_generation_results_are_applied() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        let generation = view.generation;
        view.image_tx
            .try_send(ImageJobResult {
                kind: ImageJobKind::Thumbnail { key, generation },
                result: Ok(Prepared {
                    image: None,
                    raster: Some(raster(1, 1, vec![9, 8, 7])),
                }),
            })
            .expect("channel has room");
        view.drain_image_jobs();

        assert_eq!(
            view.raster_cache.get(&key),
            Some(&Some(raster(1, 1, vec![9, 8, 7])))
        );
    }

    #[tokio::test]
    async fn reset_does_not_abort_the_compose_job_so_the_draft_can_still_be_sent() {
        let _lock = semaphore_test_lock().lock().await;
        let mut view = ChatView::new(ChatId::new());
        let path = write_test_png("reset-keeps-compose");
        assert!(view.prompt.begin_attach_path(path.clone()));
        view.start_compose_job(Source::Path(path.clone()));
        assert!(view.compose_job.is_some());

        view.invalidate_preview_jobs();
        assert!(
            view.compose_job.is_some(),
            "a reset must not abort the compose job"
        );

        let resolved = wait_until(std::time::Duration::from_secs(10), || {
            view.drain_image_jobs();
            view.compose_job.is_none()
        })
        .await;
        assert!(resolved, "the compose job must still finish");
        assert!(matches!(
            view.prompt.pending_image.as_ref().map(|i| &i.state),
            Some(PendingImageState::Ready { .. })
        ));
        assert!(view.can_submit());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn removing_and_reattaching_ignores_a_stale_compose_result_for_the_old_slot() {
        let mut view = ChatView::new(ChatId::new());
        assert!(view.prompt.begin_attach_path("/tmp/old.png".to_string()));
        view.next_compose_id += 1;
        let old_id = view.next_compose_id;
        view.active_compose_id = Some(old_id);

        view.remove_image();
        assert!(view.active_compose_id.is_none());

        assert!(view.prompt.begin_attach_path("/tmp/new.png".to_string()));
        view.next_compose_id += 1;
        let new_id = view.next_compose_id;
        view.active_compose_id = Some(new_id);

        view.image_tx
            .try_send(ImageJobResult {
                kind: ImageJobKind::Compose(old_id),
                result: Ok(Prepared {
                    image: Some(Part::Image {
                        media_type: "image/png".into(),
                        data: "OLD".into(),
                    }),
                    raster: None,
                }),
            })
            .expect("channel has room");
        view.drain_image_jobs();
        assert!(
            matches!(
                view.prompt.pending_image.as_ref().map(|i| &i.state),
                Some(PendingImageState::Loading)
            ),
            "a stale result for the old slot must be ignored"
        );

        view.image_tx
            .try_send(ImageJobResult {
                kind: ImageJobKind::Compose(new_id),
                result: Ok(Prepared {
                    image: Some(Part::Image {
                        media_type: "image/png".into(),
                        data: "NEW".into(),
                    }),
                    raster: None,
                }),
            })
            .expect("channel has room");
        view.drain_image_jobs();
        match view.prompt.pending_image.as_ref().map(|i| &i.state) {
            Some(PendingImageState::Ready {
                image: Part::Image { data, .. },
                ..
            }) => {
                assert_eq!(data, "NEW");
            }
            other => panic!("expected a Ready image with data \"NEW\", got {other:?}"),
        }
    }

    #[tokio::test]
    async fn ensure_visible_images_decoding_skips_a_visible_key_when_no_permit_is_free() {
        let _lock = semaphore_test_lock().lock().await;
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![message_record(
                1,
                1,
                image_message(Role::Assistant, "image/png", "AAAA"),
            )],
        ));
        view.rebuild_transcript();

        // Held exclusively via `semaphore_test_lock`, so both permits should already be free;
        // still wait with a generous deadline rather than assuming the very first try succeeds,
        // in case a just-finished job's permit release is still in flight.
        let mut acquired: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)> = None;
        wait_until(std::time::Duration::from_secs(10), || {
            if let (Ok(a), Ok(b)) = (
                image_job_semaphore().try_acquire_owned(),
                image_job_semaphore().try_acquire_owned(),
            ) {
                acquired = Some((a, b));
                true
            } else {
                false
            }
        })
        .await;
        let (permit_a, permit_b) =
            acquired.expect("both permits never became free at once within the deadline");

        view.ensure_visible_images_decoding();
        assert!(view.thumbnail_jobs.is_empty());

        drop(permit_a);
        drop(permit_b);
        view.ensure_visible_images_decoding();
        assert_eq!(view.thumbnail_jobs.len(), 1);
    }

    #[tokio::test]
    async fn aborting_a_thumbnail_job_before_its_first_poll_still_releases_the_permit() {
        let _lock = semaphore_test_lock().lock().await;
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![message_record(
                1,
                1,
                image_message(Role::Assistant, "image/png", "AAAA"),
            )],
        ));
        view.rebuild_transcript();

        let before = image_job_semaphore().available_permits();
        view.ensure_visible_images_decoding();
        assert_eq!(view.thumbnail_jobs.len(), 1);
        assert_eq!(
            image_job_semaphore().available_permits(),
            before - 1,
            "dispatch must hold a permit for the new job"
        );

        // No `.await` has happened since `tokio::spawn` above, so the task has never been
        // polled; aborting it here exercises that exact race.
        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        let handle = view
            .thumbnail_jobs
            .remove(&key)
            .expect("the job was just dispatched");
        handle.abort();

        let released = wait_until(std::time::Duration::from_secs(10), || {
            image_job_semaphore().available_permits() == before
        })
        .await;
        assert!(
            released,
            "an abort before the task's first poll must still release its permit"
        );
    }

    #[test]
    fn cache_raster_never_evicts_a_protected_key_for_another_entry() {
        let mut view = ChatView::new(ChatId::new());
        let first_key = ImageKey {
            seq: 0,
            part: 0,
            content: None,
        };
        for seq in 0..8u64 {
            let key = ImageKey {
                seq,
                part: 0,
                content: None,
            };
            view.cache_raster(key, Some(raster(1, 1, vec![1, 2, 3])), &[]);
        }
        assert_eq!(view.raster_cache.len(), 8);

        let ninth = ImageKey {
            seq: 9,
            part: 0,
            content: None,
        };
        view.cache_raster(ninth, Some(raster(1, 1, vec![9, 9, 9])), &[first_key]);
        assert!(
            view.raster_cache.contains_key(&first_key),
            "a protected key must survive eviction for a new entry"
        );
        assert_eq!(view.raster_cache.len(), 8);

        let all_cached: Vec<ImageKey> = view.raster_cache_order.iter().cloned().collect();
        let tenth = ImageKey {
            seq: 10,
            part: 0,
            content: None,
        };
        view.cache_raster(tenth, Some(raster(1, 1, vec![10, 10, 10])), &all_cached);
        assert!(
            !view.raster_cache.contains_key(&tenth),
            "with every cached entry protected, the new result must be dropped rather than \
             grow past the cap"
        );
        assert_eq!(view.raster_cache.len(), 8);
    }

    #[test]
    fn ensure_visible_images_decoding_never_exceeds_eight_active_among_visible_images() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        let records: Vec<LogRecord> = (0..10u64)
            .map(|seq| {
                message_record(
                    seq,
                    seq,
                    image_message(Role::Assistant, "image/png", "AAAA"),
                )
            })
            .collect();
        view.snapshot = Some(snapshot(&chat, records));
        view.rebuild_transcript();
        view.transcript_rows = 1000;
        view.transcript_top = 0;

        let visible = view.visible_image_keys();
        assert_eq!(visible.len(), 10, "all ten images must be in the viewport");
        for &key in visible.iter().take(8) {
            view.cache_raster(key, Some(raster(1, 1, vec![0, 0, 0])), &[]);
        }

        // With eight already active (cached), redrawing must never dispatch the other two,
        // instead of re-queuing them (and evicting a visible entry) on every pass.
        for _ in 0..5 {
            view.drain_image_jobs();
            view.ensure_visible_images_decoding();
            assert!(
                view.thumbnail_jobs.is_empty(),
                "the two remaining visible images must stay on the text fallback, not retried"
            );
            assert_eq!(view.raster_cache.len(), 8);
        }
    }

    #[test]
    fn visible_image_keys_includes_a_key_whose_caption_row_is_scrolled_off() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![message_record(
                1,
                1,
                image_message(Role::Assistant, "image/png", "AAAA"),
            )],
        ));
        view.rebuild_transcript();
        view.transcript_top = 1;
        view.transcript_rows = 6;

        assert_eq!(view.visible_image_keys().len(), 1);
    }

    #[tokio::test]
    async fn pasting_an_image_path_starts_its_compose_job() {
        let _lock = semaphore_test_lock().lock().await;
        let mut view = ChatView::new(ChatId::new());
        let path = write_test_png("paste-starts-compose");

        view.handle_pasted_text(&path);
        assert!(matches!(
            view.prompt.pending_image.as_ref().map(|i| &i.state),
            Some(PendingImageState::Loading)
        ));
        assert!(view.compose_job.is_some());

        let resolved = wait_until(std::time::Duration::from_secs(10), || {
            view.drain_image_jobs();
            view.compose_job.is_none()
        })
        .await;
        assert!(resolved, "the compose job must still finish");
        assert!(matches!(
            view.prompt.pending_image.as_ref().map(|i| &i.state),
            Some(PendingImageState::Ready { .. })
        ));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pasting_plain_text_does_not_start_a_compose_job() {
        let mut view = ChatView::new(ChatId::new());
        view.handle_pasted_text("hello");
        assert!(view.compose_job.is_none());
        assert!(view.prompt.pending_image.is_none());
    }

    #[test]
    fn raster_cache_is_bounded_to_eight_entries_oldest_evicted_first() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        for i in 0..10u64 {
            let key = ImageKey {
                seq: i,
                part: 0,
                content: None,
            };
            view.cache_raster(key, Some(raster(1, 1, vec![i as u8, 0, 0])), &[]);
        }
        assert_eq!(view.raster_cache.len(), 8);
        assert!(!view.raster_cache.contains_key(&ImageKey {
            seq: 0,
            part: 0,
            content: None
        }));
        assert!(!view.raster_cache.contains_key(&ImageKey {
            seq: 1,
            part: 0,
            content: None
        }));
        assert!(view.raster_cache.contains_key(&ImageKey {
            seq: 9,
            part: 0,
            content: None
        }));
    }

    #[test]
    fn raster_cache_counts_negative_results_toward_the_bound() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        for i in 0..8u64 {
            view.cache_raster(
                ImageKey {
                    seq: i,
                    part: 0,
                    content: None,
                },
                None,
                &[],
            );
        }
        view.cache_raster(
            ImageKey {
                seq: 100,
                part: 0,
                content: None,
            },
            Some(raster(1, 1, vec![1, 2, 3])),
            &[],
        );
        assert_eq!(view.raster_cache.len(), 8);
        assert!(!view.raster_cache.contains_key(&ImageKey {
            seq: 0,
            part: 0,
            content: None
        }));
    }

    #[test]
    fn two_chats_with_the_same_seq_paint_their_own_cached_colors() {
        let chat_a = ChatId::from("chat-a-same-seq");
        let chat_b = ChatId::from("chat-b-same-seq");
        let mut view_a = ChatView::new(chat_a.clone());
        let mut view_b = ChatView::new(chat_b.clone());
        view_a.snapshot = Some(snapshot(
            &chat_a,
            vec![message_record(
                1,
                1,
                image_message(Role::Assistant, "image/png", "AAAA"),
            )],
        ));
        view_b.snapshot = Some(snapshot(
            &chat_b,
            vec![message_record(
                1,
                1,
                image_message(Role::Assistant, "image/png", "BBBB"),
            )],
        ));
        view_a.rebuild_transcript();
        view_b.rebuild_transcript();

        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        view_a.cache_raster(key, Some(raster(1, 1, vec![255, 0, 0])), &[]);
        view_b.cache_raster(key, Some(raster(1, 1, vec![0, 0, 255])), &[]);

        let theme = Theme::default();
        let line_a = view_a.image_row_line(key, 1, 10, true, &theme);
        let line_b = view_b.image_row_line(key, 1, 10, true, &theme);
        assert_eq!(line_a.spans[0].style.fg, Some(Color::Rgb(255, 0, 0)));
        assert_eq!(line_b.spans[0].style.fg, Some(Color::Rgb(0, 0, 255)));
    }

    #[tokio::test]
    async fn bounded_decode_count_stays_at_one_job_across_many_live_deltas() {
        let _lock = semaphore_test_lock().lock().await;
        let chat = ChatId::new();
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![message_record(
                1,
                1,
                image_message(Role::Assistant, "image/png", "AAAA"),
            )],
        ));
        view.rebuild_transcript();

        view.ensure_visible_images_decoding();
        assert_eq!(view.thumbnail_jobs.len(), 1);

        for _ in 0..20 {
            view.apply_live_push(&LiveEvent::TextDelta { text: "x".into() });
            view.ensure_visible_images_decoding();
            assert_eq!(
                view.thumbnail_jobs.len(),
                1,
                "a still-pending key must not be re-dispatched"
            );
        }

        let resolved = wait_until(std::time::Duration::from_secs(10), || {
            view.drain_image_jobs();
            view.thumbnail_jobs.is_empty()
        })
        .await;
        assert!(
            resolved,
            "the one job must have resolved (even to a negative result, with no helper here)"
        );
        assert_eq!(view.raster_cache.len(), 1);
    }

    #[test]
    fn image_row_line_paints_rgb_colors_from_a_cached_raster() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        // A 10x12 raster matching the box exactly (width 10, the fixed 12px paint height):
        // scale_to_fit then maps 1:1, so row 1 (pixel rows 0 and 1) samples exactly the
        // raster's own row 0 (red) and row 1 (blue), with no nearest-neighbor rounding.
        let mut rgb = vec![0u8; 10 * 12 * 3];
        for x in 0..10usize {
            rgb[x * 3..x * 3 + 3].copy_from_slice(&[255, 0, 0]);
            let row1 = (10 + x) * 3;
            rgb[row1..row1 + 3].copy_from_slice(&[0, 0, 255]);
        }
        view.cache_raster(key, Some(raster(10, 12, rgb)), &[]);
        let theme = Theme::default();
        let line = view.image_row_line(key, 1, 10, true, &theme);
        assert_eq!(line.spans.len(), 10);
        for span in &line.spans {
            assert_eq!(span.style.fg, Some(Color::Rgb(255, 0, 0)));
            assert_eq!(span.style.bg, Some(Color::Rgb(0, 0, 255)));
            assert_eq!(span.content.as_ref(), "▀");
        }
    }

    #[test]
    fn tiny_pane_and_disabled_color_both_fall_back_to_safe_text() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        view.cache_raster(key, Some(raster(4, 4, vec![100; 4 * 4 * 3])), &[]);
        let theme = Theme::default();

        let tiny = view.image_row_line(key, 1, 3, true, &theme);
        assert!(tiny.spans[0].content.contains("preview unavailable"));
        assert!(tiny.spans[0].style.fg != Some(Color::Rgb(100, 100, 100)));

        let no_color = view.image_row_line(key, 1, 60, false, &theme);
        assert!(no_color.spans[0].content.contains("preview unavailable"));
    }

    #[test]
    fn missing_and_unavailable_rasters_show_distinct_safe_labels() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        let loading_key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        let failed_key = ImageKey {
            seq: 2,
            part: 0,
            content: None,
        };
        view.cache_raster(failed_key, None, &[]);
        let theme = Theme::default();

        let loading = view.image_row_line(loading_key, 1, 60, true, &theme);
        assert!(loading.spans[0].content.contains("loading preview"));

        let failed = view.image_row_line(failed_key, 1, 60, true, &theme);
        assert!(failed.spans[0].content.contains("preview unavailable"));
    }

    #[test]
    fn render_enlarged_paints_more_cells_than_the_inline_thumbnail() {
        let chat = ChatId::new();
        let mut view = ChatView::new(chat);
        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        view.cache_raster(key, Some(raster(40, 40, vec![200; 40 * 40 * 3])), &[]);
        let theme = Theme::default();

        let inline_count: usize = (1..=6u8)
            .map(|row| {
                let line = view.image_row_line(key, row, 60, true, &theme);
                line.spans
                    .iter()
                    .filter(|s| s.content.as_ref() == "▀")
                    .count()
            })
            .sum();

        let enlarged_area = Rect::new(0, 0, 60, 24);
        let mut buf = Buffer::empty(enlarged_area);
        view.render_enlarged(key, enlarged_area, &mut buf, true, &theme);
        let enlarged_count = (0..enlarged_area.width)
            .flat_map(|x| (0..enlarged_area.height).map(move |y| (x, y)))
            .filter(|&(x, y)| buf.cell((x, y)).map(|c| c.symbol() == "▀").unwrap_or(false))
            .count();

        assert!(
            enlarged_count > inline_count,
            "enlarging to the full pane must paint more cells than the 6-row inline thumbnail \
             ({inline_count} vs {enlarged_count})"
        );
    }

    #[test]
    fn render_enlarged_falls_back_safely_without_color_or_a_cached_raster() {
        let chat = ChatId::new();
        let view = ChatView::new(chat);
        let key = ImageKey {
            seq: 1,
            part: 0,
            content: None,
        };
        let theme = Theme::default();
        let area = Rect::new(0, 0, 60, 24);

        let mut buf = Buffer::empty(area);
        view.render_enlarged(key, area, &mut buf, false, &theme);
        assert!(
            !(0..area.width)
                .flat_map(|x| (0..area.height).map(move |y| (x, y)))
                .any(|(x, y)| buf.cell((x, y)).map(|c| c.symbol() == "▀").unwrap_or(false))
        );
    }

    // Send/response/enlarge flows need `Cx`, which cannot be constructed outside
    // gakode-tui, so those paths are tested via Harness in tests/behavior.rs instead.

    #[test]
    fn cannot_submit_while_an_image_is_still_loading() {
        let mut view = ChatView::new(ChatId::default());
        assert!(
            view.prompt
                .begin_attach_path("/tmp/loading.png".to_string())
        );
        assert!(!view.can_submit());
    }
}
