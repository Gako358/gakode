use std::collections::BTreeMap;
use std::ops::Range;

use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, ExecOutput, NoticeLevel};
use gakode_core::{InputEvent, Key, KeyCode, ProjectId, sanitize};
use gakode_git::{
    DiffLine, Direction, FileDiff, FileEntry, FileState, Status, apply_argv, diff_argv, parse_diff,
    parse_status, patch, status_argv,
};
use gakode_highlight::{CodeLine, DiffHighlight, diff_line, extend_tint};
use gakode_tui::{
    Action, Binding, Capture, Cx, Handled, Place, Registry, RenderCx, View, ViewSpec,
};
use gakode_vim::{Access, TextBuffer, VimEvent, VimMode};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use serde_json::{Value, json};

pub fn register(r: &mut Registry) {
    r.view("git-status", create);

    r.bind(Binding {
        keys: "/",
        label: "git status",
        command: "git.status",
    });
    r.bind(Binding {
        keys: "g g",
        label: "git status",
        command: "git.status",
    });

    r.global("git.status", open_status);
}

fn open_status(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text: "No project selected".into(),
        });
        return;
    };
    cx.act(Action::Open {
        spec: ViewSpec {
            kind: "git-status".to_string(),
            arg: json!({ "project": project.as_str() }),
        },
        place: Place::Current,
    });
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let project = arg
        .get("project")
        .and_then(Value::as_str)
        .map(ProjectId::from)
        .unwrap_or_else(|| ProjectId::from(""));
    Box::new(GitStatusView::new(project))
}

#[derive(Clone, Debug, Default)]
struct DiffState {
    staged: Vec<FileDiff>,
    unstaged: Vec<FileDiff>,
    staged_highlight: DiffHighlight,
    unstaged_highlight: DiffHighlight,
    loaded_staged: bool,
    loaded_unstaged: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RowRef {
    File {
        file: usize,
    },
    Hunk {
        file: usize,
        staged: bool,
        diff: usize,
        hunk: usize,
    },
    Line {
        file: usize,
        staged: bool,
        diff: usize,
        hunk: usize,
        line: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct VisualAnchor {
    path: String,
    staged: bool,
    diff: usize,
    hunk: usize,
    line: usize,
}

impl VisualAnchor {
    fn from_row(status: &Status, row: RowRef) -> Option<Self> {
        match row {
            RowRef::Line {
                file,
                staged,
                diff,
                hunk,
                line,
            } => Some(Self {
                path: status.files.get(file)?.path.clone(),
                staged,
                diff,
                hunk,
                line,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum Pending {
    Status,
    Diff { path: String, staged: bool },
    Apply,
    Commit,
}

pub struct GitStatusView {
    project: ProjectId,
    status: Option<Status>,
    diffs: BTreeMap<String, DiffState>,
    unfolded: BTreeMap<String, bool>,
    pending: BTreeMap<u64, Pending>,
    cursor: usize,
    viewport_start: usize,
    visual_anchor: Option<VisualAnchor>,
    commit_mode: bool,
    commit_buffer: TextBuffer,
    commit_viewport_start: usize,
    commit_error: Option<Vec<String>>,
    commit_confirmed: bool,
}

impl GitStatusView {
    fn new(project: ProjectId) -> Self {
        Self {
            project,
            status: None,
            diffs: BTreeMap::new(),
            unfolded: BTreeMap::new(),
            pending: BTreeMap::new(),
            cursor: 0,
            viewport_start: 0,
            visual_anchor: None,
            commit_mode: false,
            commit_buffer: TextBuffer::new(Access::Editable),
            commit_viewport_start: 0,
            commit_error: None,
            commit_confirmed: false,
        }
    }

    fn status_lines(&self) -> Vec<(String, RowRef)> {
        let mut rows = Vec::new();
        let Some(status) = &self.status else {
            return rows;
        };

        for (file_idx, file) in status.files.iter().enumerate() {
            let mut line = format_file_row(file);
            line.insert(0, ' ');
            rows.push((line, RowRef::File { file: file_idx }));

            let path = &file.path;
            if !self.unfolded.get(path).copied().unwrap_or(false) {
                continue;
            }
            let Some(diff_state) = self.diffs.get(path) else {
                rows.push(("   loading diff...".into(), RowRef::File { file: file_idx }));
                continue;
            };

            if !diff_state.unstaged.is_empty() {
                rows.push(("   unstaged".into(), RowRef::File { file: file_idx }));
                append_hunks(&mut rows, file_idx, false, &diff_state.unstaged);
            }
            if !diff_state.staged.is_empty() {
                rows.push(("   staged".into(), RowRef::File { file: file_idx }));
                append_hunks(&mut rows, file_idx, true, &diff_state.staged);
            }
            if diff_state.unstaged.is_empty() && diff_state.staged.is_empty() {
                rows.push(("   no textual diff".into(), RowRef::File { file: file_idx }));
            }
        }

        rows
    }

    fn selected_row(&self) -> Option<RowRef> {
        self.status_lines().get(self.cursor).map(|(_, row)| *row)
    }

    fn current_file(&self) -> Option<&FileEntry> {
        let status = self.status.as_ref()?;
        let file_idx = match self.selected_row()? {
            RowRef::File { file } | RowRef::Hunk { file, .. } | RowRef::Line { file, .. } => file,
        };
        status.files.get(file_idx)
    }

    fn diff_detail(&self, row: RowRef) -> Option<(gakode_git::LineKind, Option<CodeLine>, String)> {
        let RowRef::Line {
            file,
            staged,
            diff,
            hunk,
            line,
        } = row
        else {
            return None;
        };
        let path = &self.status.as_ref()?.files.get(file)?.path;
        let diff_state = self.diffs.get(path)?;
        let file_diff = if staged {
            diff_state.staged.get(diff)
        } else {
            diff_state.unstaged.get(diff)
        }?;
        let dl = file_diff.hunks.get(hunk)?.lines.get(line)?;
        let highlight = if staged {
            &diff_state.staged_highlight
        } else {
            &diff_state.unstaged_highlight
        };
        let code = highlight.line(diff, hunk, line).cloned();
        Some((dl.kind, code, sanitize(&dl.text).into_owned()))
    }

    fn queue_exec(
        &mut self,
        cx: &mut Cx,
        mut argv: Vec<String>,
        stdin: Option<String>,
        pending: Pending,
    ) {
        argv.insert(0, "git".into());
        let tag = cx.request(ClientRequest::ProjectExec {
            project: self.project.clone(),
            argv,
            stdin,
        });
        self.pending.insert(tag, pending);
    }

    fn refresh_status(&mut self, cx: &mut Cx) {
        self.queue_exec(cx, status_argv(), None, Pending::Status);
    }

    fn ensure_diff_loaded(&mut self, file: &FileEntry, cx: &mut Cx) {
        let (load_unstaged, load_staged) = {
            let entry = self.diffs.entry(file.path.clone()).or_default();
            (!entry.loaded_unstaged, !entry.loaded_staged)
        };

        if load_unstaged {
            let argv = diff_argv(false, Some(&file.path));
            self.queue_exec(
                cx,
                argv,
                None,
                Pending::Diff {
                    path: file.path.clone(),
                    staged: false,
                },
            );
            if let Some(entry) = self.diffs.get_mut(&file.path) {
                entry.loaded_unstaged = true;
            }
        }

        if load_staged {
            let argv = diff_argv(true, Some(&file.path));
            self.queue_exec(
                cx,
                argv,
                None,
                Pending::Diff {
                    path: file.path.clone(),
                    staged: true,
                },
            );
            if let Some(entry) = self.diffs.get_mut(&file.path) {
                entry.loaded_staged = true;
            }
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let len = self.status_lines().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        let max = len.saturating_sub(1) as isize;
        let next = (self.cursor as isize + delta).clamp(0, max);
        self.cursor = next as usize;
    }

    fn toggle_unfold(&mut self, cx: &mut Cx) {
        let Some(file) = self.current_file().cloned() else {
            return;
        };
        let unfolded = self.unfolded.entry(file.path.clone()).or_insert(false);
        *unfolded = !*unfolded;
        if *unfolded {
            self.ensure_diff_loaded(&file, cx);
        }
    }

    fn stage_file(&mut self, cx: &mut Cx) {
        let Some(file) = self.current_file() else {
            return;
        };
        let argv = vec!["add".into(), "--".into(), literal_pathspec(&file.path)];
        self.queue_exec(cx, argv, None, Pending::Apply);
    }

    fn unstage_file(&mut self, cx: &mut Cx) {
        let Some(file) = self.current_file() else {
            return;
        };
        let unborn = self
            .status
            .as_ref()
            .and_then(|status| status.oid.as_ref())
            .is_none();
        let argv = match file.staged.as_ref() {
            Some(FileState::Added) if unborn => {
                vec![
                    "rm".into(),
                    "--cached".into(),
                    "--force".into(),
                    "--quiet".into(),
                    "--".into(),
                    literal_pathspec(&file.path),
                ]
            }
            Some(FileState::Added) => vec![
                "restore".into(),
                "--staged".into(),
                "--".into(),
                literal_pathspec(&file.path),
            ],
            Some(FileState::Renamed { from }) => vec![
                "restore".into(),
                "--staged".into(),
                "--".into(),
                literal_pathspec(from),
                literal_pathspec(&file.path),
            ],
            _ => vec![
                "restore".into(),
                "--staged".into(),
                "--".into(),
                literal_pathspec(&file.path),
            ],
        };
        self.queue_exec(cx, argv, None, Pending::Apply);
    }

    fn discard_file(&mut self, cx: &mut Cx) {
        let Some(file) = self.current_file() else {
            return;
        };
        let (command, option) = match file.unstaged {
            Some(FileState::Untracked) if file.staged.is_none() => ("clean", "-f"),
            None | Some(FileState::Untracked) => {
                cx.act(Action::Notice {
                    level: NoticeLevel::Info,
                    text: "Unstage this file before discarding it".into(),
                });
                return;
            }
            Some(_) => ("restore", "--worktree"),
        };
        let argv = vec![
            command.into(),
            option.into(),
            "--".into(),
            literal_pathspec(&file.path),
        ];
        self.queue_exec(cx, argv, None, Pending::Apply);
    }

    fn selected_range(
        &self,
        path: &str,
        staged: bool,
        diff: usize,
        hunk: usize,
        line: usize,
    ) -> Result<Option<Range<usize>>, &'static str> {
        let Some(anchor) = self.visual_anchor.as_ref() else {
            return Ok(None);
        };
        if anchor.path != path {
            return Err("Visual selection must stay within one file");
        }
        if anchor.staged != staged {
            return Err("Visual selection must stay on the same side");
        }
        if anchor.diff != diff || anchor.hunk != hunk {
            return Err("Visual selection must stay within one hunk");
        }
        let start = anchor.line.min(line);
        let end = anchor.line.max(line).saturating_add(1);
        Ok(Some(start..end))
    }

    fn file_row_action_blocked(&self, row: RowRef, cx: &mut Cx) -> bool {
        if self.visual_anchor.is_some() && matches!(row, RowRef::File { .. }) {
            cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "Clear visual selection before file-level actions".into(),
            });
            return true;
        }
        false
    }

    fn apply_hunk(&mut self, row: RowRef, direction: Direction, cx: &mut Cx) {
        let (RowRef::Hunk {
            file,
            staged,
            diff,
            hunk,
        }
        | RowRef::Line {
            file,
            staged,
            diff,
            hunk,
            ..
        }) = row
        else {
            return;
        };

        let Some(status) = &self.status else {
            return;
        };
        let Some(file_entry) = status.files.get(file) else {
            return;
        };
        let Some(diff_state) = self.diffs.get(&file_entry.path) else {
            return;
        };
        let file_diff = if staged {
            diff_state.staged.get(diff)
        } else {
            diff_state.unstaged.get(diff)
        };
        let Some(file_diff) = file_diff else {
            return;
        };

        let lines = match row {
            RowRef::Line {
                line,
                staged,
                diff,
                hunk,
                ..
            } => match self.selected_range(&file_entry.path, staged, diff, hunk, line) {
                Ok(selected) => selected.or(Some(line..line + 1)),
                Err(message) => {
                    cx.act(Action::Notice {
                        level: NoticeLevel::Info,
                        text: message.into(),
                    });
                    return;
                }
            },
            RowRef::Hunk { .. } if self.visual_anchor.is_some() => {
                cx.act(Action::Notice {
                    level: NoticeLevel::Info,
                    text: "Visual selection must stay within one hunk".into(),
                });
                return;
            }
            _ => None,
        };

        let Ok(payload) = patch(file_diff, hunk, lines, direction) else {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "Could not build patch for the selected range".into(),
            });
            return;
        };

        self.visual_anchor = None;
        self.queue_exec(cx, apply_argv(direction), Some(payload), Pending::Apply);
    }

    fn stage_selection(&mut self, cx: &mut Cx) {
        let Some(row) = self.selected_row() else {
            return;
        };
        if self.file_row_action_blocked(row, cx) {
            return;
        }
        match row {
            RowRef::File { .. } => self.stage_file(cx),
            RowRef::Hunk { staged: false, .. } | RowRef::Line { staged: false, .. } => {
                self.apply_hunk(row, Direction::Stage, cx)
            }
            _ => cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "Select unstaged content to stage".into(),
            }),
        }
    }

    fn unstage_selection(&mut self, cx: &mut Cx) {
        let Some(row) = self.selected_row() else {
            return;
        };
        if self.file_row_action_blocked(row, cx) {
            return;
        }
        match row {
            RowRef::File { .. } => self.unstage_file(cx),
            RowRef::Hunk { staged: true, .. } | RowRef::Line { staged: true, .. } => {
                self.apply_hunk(row, Direction::Unstage, cx)
            }
            _ => cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "Select staged content to unstage".into(),
            }),
        }
    }

    fn discard_selection(&mut self, cx: &mut Cx) {
        let Some(row) = self.selected_row() else {
            return;
        };
        if self.file_row_action_blocked(row, cx) {
            return;
        }
        match row {
            RowRef::File { .. } => self.discard_file(cx),
            RowRef::Hunk { staged: false, .. } | RowRef::Line { staged: false, .. } => {
                self.apply_hunk(row, Direction::Discard, cx)
            }
            _ => cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "Discard applies to unstaged content".into(),
            }),
        }
    }

    fn request_commit(&mut self, cx: &mut Cx) {
        let message = self.commit_buffer.text();
        if message.trim().is_empty() {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "Commit message is empty".into(),
            });
            return;
        }
        let argv = vec!["commit".into(), "-F".into(), "-".into()];
        self.queue_exec(cx, argv, Some(message), Pending::Commit);
    }

    fn needs_trunk_confirmation(&self) -> bool {
        !matches!(
            self.status.as_ref().and_then(|s| s.branch.as_deref()),
            Some(branch) if !matches!(branch, "main" | "master" | "trunk")
        )
    }

    fn commit_submit(&mut self, cx: &mut Cx) {
        if self.needs_trunk_confirmation() && !self.commit_confirmed {
            cx.act(Action::Confirm {
                text: "Commit directly on trunk branch?".into(),
                yes: vec![Action::Message {
                    value: json!({ "type": "confirm_commit" }),
                }],
            });
            return;
        }
        self.commit_confirmed = false;
        self.request_commit(cx);
    }

    fn handle_commit_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if key.mods.ctrl || key.mods.alt || key.mods.logo {
            return Handled::No;
        }
        if matches!(key.code, KeyCode::Esc) && self.commit_buffer.mode() == VimMode::Normal {
            self.commit_mode = false;
            self.commit_viewport_start = 0;
            self.visual_anchor = None;
            return Handled::Yes;
        }

        let scrolling_diagnostics =
            self.commit_error.is_some() && self.commit_buffer.mode() == VimMode::Normal;
        if scrolling_diagnostics {
            match key.code {
                KeyCode::Char('j') => {
                    self.commit_viewport_start = self.commit_viewport_start.saturating_add(1);
                    return Handled::Yes;
                }
                KeyCode::Char('k') => {
                    self.commit_viewport_start = self.commit_viewport_start.saturating_sub(1);
                    return Handled::Yes;
                }
                KeyCode::Char('g') => {
                    self.commit_viewport_start = 0;
                    return Handled::Yes;
                }
                KeyCode::Char('G') => {
                    self.commit_viewport_start = usize::MAX;
                    return Handled::Yes;
                }
                _ => {}
            }
        }

        match self.commit_buffer.handle(key, 12) {
            VimEvent::Submit => {
                self.commit_submit(cx);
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

    fn update_after_apply(&mut self) {
        self.status = None;
        self.diffs.clear();
        self.unfolded.clear();
        self.cursor = 0;
        self.viewport_start = 0;
        self.visual_anchor = None;
    }

    fn handle_status_output(&mut self, output: &ExecOutput, cx: &mut Cx) {
        if output.exit_code != Some(0) {
            self.status = None;
            self.cursor = 0;
            self.viewport_start = 0;
            self.visual_anchor = None;
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: command_error("git status", output),
            });
            return;
        }
        if output.truncated {
            self.status = None;
            self.cursor = 0;
            self.viewport_start = 0;
            self.visual_anchor = None;
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "Refusing truncated git status output".into(),
            });
            return;
        }
        match parse_status(&output.stdout) {
            Ok(status) => {
                self.status = Some(status);
                self.cursor = 0;
                self.viewport_start = 0;
                self.visual_anchor = None;
            }
            Err(err) => {
                self.status = None;
                self.cursor = 0;
                self.viewport_start = 0;
                self.visual_anchor = None;
                cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: format!("Could not parse git status output: {err}"),
                });
            }
        }
    }

    fn handle_diff_output(&mut self, path: String, staged: bool, output: &ExecOutput, cx: &mut Cx) {
        if output.exit_code != Some(0) {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: command_error("git diff", output),
            });
            return;
        }
        if output.truncated {
            self.reset_diff_slot(&path, staged);
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "Refusing truncated git diff output".into(),
            });
            return;
        }
        if let Err(err) = self.apply_diff_output(path, staged, &output.stdout) {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: format!("Could not parse git diff output: {err}"),
            });
        }
    }

    /// Clears a diff slot and its highlight, used when the output was truncated.
    fn reset_diff_slot(&mut self, path: &str, staged: bool) {
        if let Some(slot) = self.diffs.get_mut(path) {
            if staged {
                slot.staged.clear();
                slot.staged_highlight = DiffHighlight::default();
                slot.loaded_staged = false;
            } else {
                slot.unstaged.clear();
                slot.unstaged_highlight = DiffHighlight::default();
                slot.loaded_unstaged = false;
            }
        }
    }

    /// Parses a `git diff` output and, on success, stores it with its highlight. Split
    /// out of `handle_diff_output` so tests can exercise the real parse and highlight
    /// construction without a `Cx`.
    fn apply_diff_output(
        &mut self,
        path: String,
        staged: bool,
        stdout: &str,
    ) -> Result<(), gakode_git::ParseError> {
        let diff = parse_diff(stdout)?;
        let slot = self.diffs.entry(path).or_default();
        if staged {
            slot.staged_highlight = DiffHighlight::new(&diff);
            slot.staged = diff;
        } else {
            slot.unstaged_highlight = DiffHighlight::new(&diff);
            slot.unstaged = diff;
        }
        Ok(())
    }

    fn handle_apply_output(&mut self, output: &ExecOutput, cx: &mut Cx) {
        if output.exit_code != Some(0) {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: command_error("git apply", output),
            });
            return;
        }
        self.update_after_apply();
        self.refresh_status(cx);
    }

    fn handle_commit_output(&mut self, output: &ExecOutput, cx: &mut Cx) {
        if output.exit_code == Some(0) {
            self.commit_mode = false;
            self.commit_viewport_start = 0;
            self.commit_error = None;
            self.commit_buffer.set_text("");
            self.update_after_apply();
            self.refresh_status(cx);
            return;
        }

        self.commit_viewport_start = 0;
        self.commit_error = Some(commit_error_lines(output));
    }
}

impl View for GitStatusView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "git-status".to_string(),
            arg: json!({ "project": self.project.as_str() }),
        }
    }

    fn title(&self) -> String {
        "Git status".into()
    }

    fn capture(&self) -> Capture {
        if self.commit_mode && self.commit_buffer.mode() != VimMode::Normal {
            Capture::Text
        } else {
            Capture::Normal
        }
    }

    fn open(&mut self, cx: &mut Cx) {
        self.refresh_status(cx);
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        match ev {
            InputEvent::Paste { text } if self.commit_mode => {
                self.commit_buffer.insert(text);
                Handled::Yes
            }
            InputEvent::Key { key } if self.commit_mode => self.handle_commit_key(*key, cx),
            InputEvent::Key { key } => {
                if key.mods.ctrl || key.mods.alt || key.mods.logo {
                    return Handled::No;
                }
                match key.code {
                    KeyCode::Char('j') => {
                        self.move_cursor(1);
                        Handled::Yes
                    }
                    KeyCode::Char('k') => {
                        self.move_cursor(-1);
                        Handled::Yes
                    }
                    KeyCode::Char('q') => {
                        cx.act(Action::Back);
                        Handled::Yes
                    }
                    KeyCode::Tab | KeyCode::Enter => {
                        self.toggle_unfold(cx);
                        Handled::Yes
                    }
                    KeyCode::Char('s') => {
                        self.stage_selection(cx);
                        Handled::Yes
                    }
                    KeyCode::Char('u') => {
                        self.unstage_selection(cx);
                        Handled::Yes
                    }
                    KeyCode::Char('x') => {
                        cx.act(Action::Confirm {
                            text: "Discard selected change?".into(),
                            yes: vec![Action::Message {
                                value: json!({ "type": "confirm_discard" }),
                            }],
                        });
                        Handled::Yes
                    }
                    KeyCode::Char('c') => {
                        self.commit_mode = true;
                        self.commit_viewport_start = 0;
                        self.commit_error = None;
                        Handled::Yes
                    }
                    KeyCode::Char('v') => {
                        let anchor = self.status.as_ref().and_then(|status| {
                            self.selected_row()
                                .and_then(|row| VisualAnchor::from_row(status, row))
                        });
                        self.visual_anchor = if self.visual_anchor == anchor {
                            None
                        } else {
                            anchor
                        };
                        Handled::Yes
                    }
                    _ => Handled::No,
                }
            }
            _ => Handled::No,
        }
    }

    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }

    fn message(&mut self, value: Value, cx: &mut Cx) {
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            return;
        };
        match kind {
            "confirm_discard" => self.discard_selection(cx),
            "confirm_commit" => {
                self.commit_confirmed = true;
                self.commit_submit(cx);
            }
            _ => {}
        }
    }

    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}

    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) {
        let Some(pending) = self.pending.remove(&tag) else {
            return;
        };
        let ClientResult::Ok {
            value: ClientResponse::Exec { output },
        } = result
        else {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "Git command failed to execute".into(),
            });
            return;
        };

        match pending {
            Pending::Status => self.handle_status_output(output, cx),
            Pending::Diff { path, staged } => self.handle_diff_output(path, staged, output, cx),
            Pending::Apply => self.handle_apply_output(output, cx),
            Pending::Commit => self.handle_commit_output(output, cx),
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let mut lines = Vec::new();

        if let Some(status) = &self.status {
            let (untracked, unstaged, staged, conflicted) = summarize_files(&status.files);
            lines.push(Line::from(vec![
                Span::styled("branch ", Style::default().fg(cx.theme.muted)),
                Span::styled(
                    sanitize(status.branch.as_deref().unwrap_or("detached")).into_owned(),
                    Style::default()
                        .fg(cx.theme.blue)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "  ↑{} ↓{}  u:{}  unstaged:{}  staged:{}  conflict:{}",
                    status.ahead, status.behind, untracked, unstaged, staged, conflicted
                )),
            ]));
        } else {
            lines.push(Line::styled(
                "loading git status...",
                Style::default().fg(cx.theme.muted),
            ));
        }

        lines.push(Line::raw(""));

        if self.commit_mode {
            lines.push(Line::styled(
                "commit message (RET in Normal mode submits; ESC closes):",
                Style::default().fg(cx.theme.cyan),
            ));
            let commit_message_start = lines.len();
            for line in self.commit_buffer.lines() {
                lines.push(Line::raw(format!("  {}", sanitize(line))));
            }
            if self.commit_buffer.lines().is_empty() {
                lines.push(Line::raw("  "));
            }
            if let Some(err) = &self.commit_error {
                lines.push(Line::raw(""));
                for line in err {
                    lines.push(Line::styled(
                        sanitize(line).into_owned(),
                        Style::default().fg(cx.theme.red),
                    ));
                }
            }

            let visible = area.height as usize;
            let cursor = self.commit_buffer.cursor();
            let cursor_row = commit_message_start + cursor.line;
            let cursor_col = (cursor.col + 2) as u16;
            let manual_scroll =
                self.commit_error.is_some() && self.commit_buffer.mode() == VimMode::Normal;

            if visible == 0 {
                self.commit_viewport_start = 0;
                Paragraph::new(lines).render(area, buf);
                return None;
            }

            if !manual_scroll {
                if cursor_row < self.commit_viewport_start {
                    self.commit_viewport_start = cursor_row;
                }
                let viewport_end = self.commit_viewport_start.saturating_add(visible);
                if cursor_row >= viewport_end {
                    self.commit_viewport_start =
                        cursor_row.saturating_add(1).saturating_sub(visible);
                }
            }

            let max_start = lines.len().saturating_sub(visible);
            self.commit_viewport_start = self.commit_viewport_start.min(max_start);
            let start = self.commit_viewport_start;
            let end = lines.len().min(start.saturating_add(visible));
            let rendered: Vec<Line> = lines[start..end].to_vec();
            Paragraph::new(rendered).render(area, buf);

            if (start..end).contains(&cursor_row) {
                let row = (cursor_row - start) as u16;
                return Some((cursor_col.min(area.width.saturating_sub(1)), row));
            }
            return None;
        }

        let status_rows = self.status_lines();
        if status_rows.is_empty() {
            lines.push(Line::styled(
                "no tracked changes",
                Style::default().fg(cx.theme.muted),
            ));
        } else {
            let selected_row = self.selected_row();
            let body_height = area.height.saturating_sub(4) as usize;
            if body_height > 0 {
                if self.cursor < self.viewport_start {
                    self.viewport_start = self.cursor;
                }
                let visible_end = self.viewport_start.saturating_add(body_height);
                if self.cursor >= visible_end {
                    self.viewport_start = self.cursor.saturating_add(1).saturating_sub(body_height);
                }
                let max_start = status_rows.len().saturating_sub(body_height);
                self.viewport_start = self.viewport_start.min(max_start);
            } else {
                self.viewport_start = 0;
            }

            let start = self.viewport_start;
            let end = if body_height == 0 {
                start
            } else {
                status_rows.len().min(start.saturating_add(body_height))
            };
            for (idx, (text, row)) in status_rows
                .iter()
                .enumerate()
                .skip(start)
                .take(end.saturating_sub(start))
            {
                let selected = idx == self.cursor;
                let mut style = Style::default();
                if selected {
                    style = style.fg(cx.theme.bg).bg(cx.theme.blue);
                }
                let marker = if self
                    .visual_anchor
                    .as_ref()
                    .zip(self.status.as_ref())
                    .map(|(anchor, status)| {
                        row_is_in_anchor_span(*row, anchor, selected_row, status)
                    })
                    .unwrap_or(false)
                {
                    "▌"
                } else if selected {
                    ">"
                } else {
                    " "
                };
                let rendered = if let Some((kind, code, raw_text)) = self.diff_detail(*row) {
                    let prefix = format!("{marker}      ");
                    let mut built = diff_line(&prefix, kind, &raw_text, code.as_ref(), cx.theme);
                    if selected {
                        built.spans = built
                            .spans
                            .into_iter()
                            .map(|span| {
                                Span::styled(
                                    span.content,
                                    Style::default().fg(cx.theme.bg).bg(cx.theme.blue),
                                )
                            })
                            .collect();
                    }
                    built
                } else {
                    Line::styled(format!("{marker}{text}"), style)
                };
                lines.push(rendered);
            }
        }

        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "s stage  u unstage  x discard  c commit  TAB/RET unfold  v visual  q back",
            Style::default().fg(cx.theme.muted),
        ));

        Paragraph::new(lines).render(area, buf);
        extend_tint(area, buf, cx.theme);
        None
    }
}

fn append_hunks(
    rows: &mut Vec<(String, RowRef)>,
    file_idx: usize,
    staged: bool,
    diffs: &[FileDiff],
) {
    for (diff_idx, diff) in diffs.iter().enumerate() {
        for (hunk_idx, hunk) in diff.hunks.iter().enumerate() {
            rows.push((
                format!("   @@ {}", sanitize(&hunk.header)),
                RowRef::Hunk {
                    file: file_idx,
                    staged,
                    diff: diff_idx,
                    hunk: hunk_idx,
                },
            ));
            for (line_idx, line) in hunk.lines.iter().enumerate() {
                rows.push((
                    format!("      {}", format_diff_line(line)),
                    RowRef::Line {
                        file: file_idx,
                        staged,
                        diff: diff_idx,
                        hunk: hunk_idx,
                        line: line_idx,
                    },
                ));
            }
        }
    }
}

fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

fn format_file_row(file: &FileEntry) -> String {
    let staged = file
        .staged
        .as_ref()
        .map(format_state)
        .unwrap_or_else(|| "-".into());
    let unstaged = file
        .unstaged
        .as_ref()
        .map(format_state)
        .unwrap_or_else(|| "-".into());
    format!("[{staged:>12}] [{unstaged:>12}] {}", sanitize(&file.path))
}

fn format_state(state: &FileState) -> String {
    match state {
        FileState::Untracked => "untracked".into(),
        FileState::Added => "added".into(),
        FileState::Modified => "modified".into(),
        FileState::Deleted => "deleted".into(),
        FileState::Renamed { from } => format!("renamed {}", sanitize(from)),
        FileState::TypeChanged => "typechange".into(),
        FileState::Conflicted => "conflict".into(),
    }
}

fn format_diff_line(line: &DiffLine) -> String {
    match line.kind {
        gakode_git::LineKind::Context => format!(" {}", sanitize(&line.text)),
        gakode_git::LineKind::Added => format!("+{}", sanitize(&line.text)),
        gakode_git::LineKind::Removed => format!("-{}", sanitize(&line.text)),
        gakode_git::LineKind::NoNewline => "\\ No newline at end of file".into(),
    }
}

fn summarize_files(files: &[FileEntry]) -> (u32, u32, u32, u32) {
    files.iter().fold((0, 0, 0, 0), |mut acc, file| {
        let conflicted = matches!(file.staged, Some(FileState::Conflicted))
            || matches!(file.unstaged, Some(FileState::Conflicted));
        if conflicted {
            acc.3 += 1;
            return acc;
        }
        if matches!(file.unstaged, Some(FileState::Untracked)) {
            acc.0 += 1;
        }
        if file.unstaged.is_some() && !matches!(file.unstaged, Some(FileState::Untracked)) {
            acc.1 += 1;
        }
        if file.staged.is_some() {
            acc.2 += 1;
        }
        acc
    })
}

fn row_is_in_anchor_span(
    row: RowRef,
    anchor: &VisualAnchor,
    selected: Option<RowRef>,
    status: &Status,
) -> bool {
    let Some(RowRef::Line {
        file,
        staged,
        diff,
        hunk,
        line,
    }) = selected
    else {
        return false;
    };
    let selected_path = status.files.get(file).map(|entry| entry.path.as_str());
    if selected_path != Some(anchor.path.as_str())
        || staged != anchor.staged
        || diff != anchor.diff
        || hunk != anchor.hunk
    {
        return false;
    }

    let RowRef::Line {
        file: row_file,
        staged: row_staged,
        diff: row_diff,
        hunk: row_hunk,
        line: row_line,
    } = row
    else {
        return false;
    };
    let row_path = status.files.get(row_file).map(|entry| entry.path.as_str());
    if row_path != Some(anchor.path.as_str())
        || row_staged != anchor.staged
        || row_diff != anchor.diff
        || row_hunk != anchor.hunk
    {
        return false;
    }

    let start = anchor.line.min(line);
    let end = anchor.line.max(line);
    (start..=end).contains(&row_line)
}

fn command_error(command: &str, output: &ExecOutput) -> String {
    let detail = if !output.stderr.trim().is_empty() {
        output.stderr.trim()
    } else if !output.stdout.trim().is_empty() {
        output.stdout.trim()
    } else {
        "no output"
    };
    let code = output
        .exit_code
        .map(|v| v.to_string())
        .unwrap_or_else(|| "signal".into());
    format!("{command} failed ({code}): {detail}")
}

fn commit_error_lines(output: &ExecOutput) -> Vec<String> {
    let code = output
        .exit_code
        .map(|v| v.to_string())
        .unwrap_or_else(|| "signal".into());
    let mut lines = vec![format!("git commit failed ({code})")];

    let stdout_lines: Vec<String> = output
        .stdout
        .lines()
        .map(std::string::ToString::to_string)
        .collect();
    let stderr_lines: Vec<String> = output
        .stderr
        .lines()
        .map(std::string::ToString::to_string)
        .collect();

    if !stdout_lines.is_empty() {
        lines.push("stdout:".into());
        lines.extend(stdout_lines.into_iter().map(|line| format!("  {line}")));
    }
    if !stderr_lines.is_empty() {
        lines.push("stderr:".into());
        lines.extend(stderr_lines.into_iter().map(|line| format!("  {line}")));
    }
    if output.truncated {
        lines.push("output was truncated".into());
    }
    if lines.len() == 1 {
        lines.push("no output".into());
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    use gakode_contracts::{ClientResult, Overview, ProjectState};
    use gakode_git::{Hunk, LineKind};
    use gakode_highlight::settle;
    use gakode_tui::{Harness, Theme};

    fn ok(stdout: &str) -> ClientResult {
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(0),
                    stdout: stdout.into(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        }
    }

    fn fail(stdout: &str, stderr: &str) -> ClientResult {
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(1),
                    stdout: stdout.into(),
                    stderr: stderr.into(),
                    truncated: false,
                },
            },
        }
    }

    fn ok_truncated(stdout: &str) -> ClientResult {
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(0),
                    stdout: stdout.into(),
                    stderr: String::new(),
                    truncated: true,
                },
            },
        }
    }

    fn status_output() -> String {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"# branch.oid 0123456789abcdef0123456789abcdef01234567\0");
        bytes.extend_from_slice(b"# branch.head main\0");
        bytes.extend_from_slice(b"# branch.upstream origin/main\0");
        bytes.extend_from_slice(b"# branch.ab +2 -1\0");
        bytes.extend_from_slice(
            b"1 .M N... 100644 100644 100644 aaaaaaaa aaaaaaaa src/unstaged.txt\0",
        );
        bytes.extend_from_slice(
            b"1 M. N... 100644 100644 100644 bbbbbbbb bbbbbbbb src/staged.txt\0",
        );
        bytes.extend_from_slice(b"2 R. N... 100644 100644 100644 cccccccc cccccccc R100 src/old name.txt\0src/new name.txt\0");
        bytes.extend_from_slice(
            b"u UU N... 100644 100644 100644 100644 dddddddd eeeeeeee ffffffff conflicted.txt\0",
        );
        bytes.extend_from_slice(b"? path with spaces.txt\0");
        String::from_utf8(bytes).expect("utf8")
    }

    fn diff_output() -> &'static str {
        "diff --git a/src/unstaged.txt b/src/unstaged.txt\n--- a/src/unstaged.txt\n+++ b/src/unstaged.txt\n@@ -1,2 +1,2 @@\n-old\n+new\n keep\n"
    }

    #[test]
    fn register_does_not_conflict() {
        let mut r = Registry::new();
        register(&mut r);
    }

    #[test]
    fn opens_git_status_from_global_command() {
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 90, 30);
        h.overview(Overview {
            projects: vec![gakode_contracts::ProjectSummary {
                id: ProjectId::from("p-1"),
                root: "/tmp/p".into(),
                name: "p".into(),
                state: ProjectState::Ready,
                jailed: true,
                profile: "github".into(),
                mcp: vec![],
                warnings: vec![],
                last_used: 0,
            }],
            chats: vec![],
            attention: vec![],
            terminals: vec![],
        });
        let requests = h.requests();
        assert_eq!(requests.len(), 1);
        assert!(matches!(requests[0].1, ClientRequest::ProjectExec { .. }));
    }

    #[test]
    fn renders_status_counts_and_rename() {
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        let requests = h.requests();
        let tag = requests[0].0;
        h.respond(tag, ok(&status_output()));

        let screen = h.screen().join("\n");
        assert!(screen.contains("branch"));
        assert!(screen.contains("↑2 ↓1"));
        assert!(screen.contains("u:1"));
        assert!(screen.contains("unstaged:1"));
        assert!(screen.contains("staged:2"));
        assert!(screen.contains("conflict:1"));
        assert!(screen.contains("renamed"));
        assert!(screen.contains("src/new name.txt"));
        assert!(screen.contains("path with spaces.txt"));
    }

    #[test]
    fn stages_hunk_and_visual_selection_with_apply_and_cached() {
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        let requests = h.requests();
        h.respond(requests[0].0, ok(&status_output()));

        h.key("RET");
        let reqs = h.requests();
        assert_eq!(reqs.len(), 2);
        let unstaged_tag = reqs[0].0;
        let staged_tag = reqs[1].0;
        h.respond(unstaged_tag, ok(diff_output()));
        h.respond(staged_tag, ok(""));

        h.key("j j j s");
        let reqs = h.requests();
        let (_tag, req) = &reqs[0];
        let ClientRequest::ProjectExec { argv, stdin, .. } = req else {
            panic!("expected project exec");
        };
        assert_eq!(argv, &["git", "apply", "--cached", "--recount", "-"]);
        let payload = stdin.as_deref().unwrap_or_default();
        assert!(!payload.is_empty());
        assert!(payload.contains("src/unstaged.txt"));

        h.respond(reqs[0].0, ok(""));
        let refresh = h.requests();
        assert_eq!(refresh.len(), 1);

        h.respond(refresh[0].0, ok(&status_output()));
        h.key("RET");
        let fold = h.requests();
        h.respond(fold[0].0, ok(diff_output()));
        h.respond(fold[1].0, ok(""));

        h.key("j j j v j s");
        let reqs = h.requests();
        let ClientRequest::ProjectExec { argv, stdin, .. } = &reqs[0].1 else {
            panic!("expected project exec");
        };
        assert_eq!(argv, &["git", "apply", "--cached", "--recount", "-"]);
        let payload = stdin.as_deref().unwrap_or_default();
        assert!(payload.contains("+new"));
        assert!(payload.contains(" keep"));
    }

    #[test]
    fn visual_selection_rejects_cross_hunk_stage() {
        let diff = "diff --git a/src/unstaged.txt b/src/unstaged.txt\n--- a/src/unstaged.txt\n+++ b/src/unstaged.txt\n@@ -1,2 +1,2 @@\n-old\n+new\n keep\n@@ -5,2 +5,2 @@\n-before\n+after\n end\n";
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        let requests = h.requests();
        h.respond(requests[0].0, ok(&status_output()));

        h.key("RET");
        let reqs = h.requests();
        h.respond(reqs[0].0, ok(diff));
        h.respond(reqs[1].0, ok(""));

        h.key("j j j v j j j s");
        assert!(h.requests().is_empty());
        let actions = h.actions();
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Notice { text, .. } if text.contains("one hunk")
        )));
    }

    #[test]
    fn commit_confirmation_is_conservative_when_status_is_unknown() {
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        h.key("c i m s g ESC RET");
        assert!(matches!(h.actions().first(), Some(Action::Confirm { .. })));

        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        let requests = h.requests();
        h.respond(requests[0].0, fail("", "status failed"));
        h.key("c i m s g ESC RET");
        assert!(matches!(h.actions().last(), Some(Action::Confirm { .. })));
    }

    #[test]
    fn viewport_follows_selection() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"# branch.oid 0123456789abcdef0123456789abcdef01234567\0");
        bytes.extend_from_slice(b"# branch.head feature\0");
        for i in 0..10 {
            bytes.extend_from_slice(
                format!("1 .M N... 100644 100644 100644 aa bb file-{i}.txt\0").as_bytes(),
            );
        }
        let status = String::from_utf8(bytes).expect("utf8");

        let mut h = Harness::new(create(&json!({"project":"p-1"})), 80, 8);
        let requests = h.requests();
        h.respond(requests[0].0, ok(&status));
        h.key("j j j j j j");

        let screen = h.screen().join("\n");
        assert!(screen.contains("file-6.txt"));
        assert!(!screen.contains("file-0.txt"));
    }

    #[test]
    fn truncated_status_and_diff_are_rejected() {
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        let requests = h.requests();
        h.respond(requests[0].0, ok_truncated(&status_output()));
        h.key("s");
        assert!(h.requests().is_empty());
        let actions = h.actions();
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Notice { text, .. } if text.contains("truncated git status")
        )));

        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        let requests = h.requests();
        h.respond(requests[0].0, ok(&status_output()));
        h.key("RET");
        let reqs = h.requests();
        h.respond(reqs[0].0, ok_truncated(diff_output()));
        h.respond(reqs[1].0, ok(""));
        let actions = h.actions();
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Notice { text, .. } if text.contains("truncated git diff")
        )));
    }

    #[test]
    fn commit_failure_keeps_message_and_shows_hook_output() {
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 120, 40);
        let requests = h.requests();
        h.respond(requests[0].0, ok(&status_output()));

        h.key("c i t e s t ESC RET");
        let actions = h.actions();
        assert!(matches!(actions[0], Action::Confirm { .. }));
        h.message(json!({"type":"confirm_commit"}));
        let reqs = h.requests();
        let ClientRequest::ProjectExec { argv, stdin, .. } = &reqs[0].1 else {
            panic!("expected commit request");
        };
        assert_eq!(argv, &vec!["git", "commit", "-F", "-"]);
        assert_eq!(stdin.as_deref(), Some("test"));

        h.respond(
            reqs[0].0,
            fail(
                "hook says no\nline two",
                "stderr line\n\u{1b}[31mred\u{1b}[0m",
            ),
        );
        let screen = h.screen().join("\n");
        assert!(screen.contains("stdout:"));
        assert!(screen.contains("hook says no"));
        assert!(screen.contains("line two"));
        assert!(screen.contains("stderr:"));
        assert!(screen.contains("stderr line"));
        assert!(!screen.contains("\u{1b}"));
        assert!(screen.contains("test"));
    }

    #[test]
    fn commit_failure_diagnostics_are_scrollable_in_small_windows() {
        let mut h = Harness::new(create(&json!({"project":"p-1"})), 80, 8);
        let requests = h.requests();
        h.respond(requests[0].0, ok(&status_output()));

        h.key("c i m s g ESC RET");
        h.message(json!({"type":"confirm_commit"}));
        let reqs = h.requests();

        let stdout = (1..=12)
            .map(|idx| format!("stdout line {idx}"))
            .collect::<Vec<_>>()
            .join("\n");
        let stderr = (1..=12)
            .map(|idx| format!("stderr line {idx}"))
            .collect::<Vec<_>>()
            .join("\n");
        h.respond(reqs[0].0, fail(&stdout, &stderr));

        let top = h.screen().join("\n");
        assert!(top.contains("stdout line 1"));
        assert!(!top.contains("stderr line 12"));

        h.key("G");
        let bottom = h.screen().join("\n");
        assert!(bottom.contains("stderr line 12"));

        h.key("g");
        let top_again = h.screen().join("\n");
        assert!(top_again.contains("stdout line 1"));
    }

    fn unfolded_view(path: &str, file_diff: FileDiff, cursor: usize) -> GitStatusView {
        let mut view = GitStatusView::new(ProjectId::from("p-1"));
        view.status = Some(Status {
            branch: Some("main".into()),
            oid: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            files: vec![FileEntry {
                path: path.to_string(),
                staged: None,
                unstaged: Some(FileState::Modified),
            }],
        });
        view.unfolded.insert(path.to_string(), true);
        let diff_state = DiffState {
            unstaged_highlight: DiffHighlight::new(std::slice::from_ref(&file_diff)),
            unstaged: vec![file_diff],
            loaded_unstaged: true,
            loaded_staged: true,
            ..DiffState::default()
        };
        view.diffs.insert(path.to_string(), diff_state);
        view.cursor = cursor;
        view
    }

    fn render_to_buffer(view: &mut GitStatusView, area: Rect) -> Buffer {
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = RenderCx {
            theme: &theme,
            focused: true,
            overview: &overview,
            now: 0,
        };
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);
        buf
    }

    #[test]
    fn highlight_git_status_unselected_added_and_removed_rows_are_tinted_with_signed_colours() {
        let file_diff = FileDiff {
            old_path: Some("f".into()),
            new_path: Some("f".into()),
            header: vec![],
            binary: false,
            hunks: vec![Hunk {
                header: "@@ -1,3 +1,3 @@".into(),
                lines: vec![
                    DiffLine {
                        kind: LineKind::Removed,
                        old: Some(1),
                        new: None,
                        text: "old".into(),
                    },
                    DiffLine {
                        kind: LineKind::Added,
                        old: None,
                        new: Some(1),
                        text: "new".into(),
                    },
                    DiffLine {
                        kind: LineKind::Context,
                        old: Some(2),
                        new: Some(2),
                        text: "keep".into(),
                    },
                ],
            }],
        };
        // rows: 0 file, 1 "unstaged", 2 "@@ ...", 3 removed, 4 added, 5 context (selected);
        // the screen also has a 2-line header (branch info + a blank line) above them.
        let mut view = unfolded_view("f", file_diff, 5);
        let theme = Theme::default();
        let buf = render_to_buffer(&mut view, Rect::new(0, 0, 40, 20));

        let removed_sign = buf.cell((7, 5)).expect("cell exists");
        assert_eq!(removed_sign.symbol(), "-");
        assert_eq!(removed_sign.fg, theme.red);
        assert_eq!(
            buf.cell((39, 5)).expect("cell exists").bg,
            theme.diff_removed_bg
        );

        let added_sign = buf.cell((7, 6)).expect("cell exists");
        assert_eq!(added_sign.symbol(), "+");
        assert_eq!(added_sign.fg, theme.green);
        assert_eq!(
            buf.cell((39, 6)).expect("cell exists").bg,
            theme.diff_added_bg
        );
    }

    #[test]
    fn highlight_git_status_selected_added_row_has_no_diff_tint_in_any_cell() {
        let file_diff = FileDiff {
            old_path: Some("f".into()),
            new_path: Some("f".into()),
            header: vec![],
            binary: false,
            hunks: vec![Hunk {
                header: "@@ -1,2 +1,2 @@".into(),
                lines: vec![
                    DiffLine {
                        kind: LineKind::Removed,
                        old: Some(1),
                        new: None,
                        text: "old".into(),
                    },
                    DiffLine {
                        kind: LineKind::Added,
                        old: None,
                        new: Some(1),
                        text: "new".into(),
                    },
                ],
            }],
        };
        // rows: 0 file, 1 "unstaged", 2 "@@ ...", 3 removed, 4 added (selected)
        let mut view = unfolded_view("f", file_diff, 4);
        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 20);
        let buf = render_to_buffer(&mut view, area);

        for x in 0..area.width {
            let cell = buf.cell((x, 6)).expect("cell exists");
            assert_ne!(cell.bg, theme.diff_added_bg, "selected row is never tinted");
            assert_ne!(
                cell.bg, theme.diff_removed_bg,
                "selected row is never tinted"
            );
        }
        let selected_first = buf.cell((0, 6)).expect("cell exists");
        assert_eq!(selected_first.bg, theme.blue);
        assert_eq!(selected_first.fg, theme.bg);
    }

    #[test]
    fn highlight_git_status_unselected_row_is_syntax_coloured_through_the_real_diff_handler_and_truncation_resets_it()
     {
        let mut view = GitStatusView::new(ProjectId::from("p-1"));
        view.status = Some(Status {
            branch: Some("main".into()),
            oid: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            files: vec![FileEntry {
                path: "src/lib.rs".into(),
                staged: None,
                unstaged: Some(FileState::Modified),
            }],
        });
        view.unfolded.insert("src/lib.rs".into(), true);
        // cursor stays on the file row, so the added line with `fn` is unselected.
        view.cursor = 0;

        let raw_diff = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,1 +1,1 @@\n",
            "-old\n",
            "+fn main() {}\n",
        );
        view.apply_diff_output("src/lib.rs".to_string(), false, raw_diff)
            .expect("valid diff");
        settle();

        assert!(
            view.diffs
                .get("src/lib.rs")
                .expect("diff state")
                .unstaged_highlight
                .line(0, 0, 1)
                .is_some(),
            "the added line must be highlighted before truncation"
        );

        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 20);
        let buf = render_to_buffer(&mut view, area);

        let mut found = false;
        for y in 0..area.height {
            for x in 0..area.width.saturating_sub(1) {
                let a = buf.cell((x, y)).map(|c| c.symbol().to_string());
                let b = buf.cell((x + 1, y)).map(|c| c.symbol().to_string());
                if a.as_deref() == Some("f") && b.as_deref() == Some("n") {
                    let cell = buf.cell((x, y)).expect("cell exists");
                    assert_eq!(
                        cell.fg, theme.keyword,
                        "unselected row keeps its syntax colour"
                    );
                    found = true;
                }
            }
        }
        assert!(
            found,
            "expected the highlighted 'fn' keyword on an unselected row"
        );

        view.reset_diff_slot("src/lib.rs", false);
        assert!(
            view.diffs
                .get("src/lib.rs")
                .expect("diff state")
                .unstaged_highlight
                .line(0, 0, 1)
                .is_none(),
            "truncation must reset the stored highlight"
        );
    }
}
