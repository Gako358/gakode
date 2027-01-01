use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, OpenMode, Overview, ProjectSummary,
    Push, ServiceError, TermKind, TermOpen,
};
use gakode_core::{InputEvent, KeyCode, ProjectId, TermId, sanitize};
use gakode_git::{
    Branch, Commit, FileDiff, Worktree, branches_argv, log_argv, parse_branches, parse_diff,
    parse_log, parse_worktrees, show_argv, worktrees_argv,
};
use gakode_highlight::{DiffHighlight, diff_line, extend_tint};
use gakode_tui::{
    Action, Binding, Capture, Cx, Handled, PickItem, Place, RenderCx, Then, View, ViewSpec,
};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Log,
    Branches,
    Worktrees,
}

impl Mode {
    fn from_arg(arg: &Value) -> Self {
        match arg.get("mode").and_then(Value::as_str) {
            Some("branches") => Self::Branches,
            Some("worktrees") => Self::Worktrees,
            _ => Self::Log,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Log => "Git log",
            Self::Branches => "Branches",
            Self::Worktrees => "Worktrees",
        }
    }
}

#[derive(Clone, Debug)]
enum Pending {
    LoadLog,
    LoadDiff,
    LoadBranches,
    LoadWorktrees,
    BranchMutation,
    DirtyCheck {
        path: PathBuf,
        remove_project: Option<ProjectId>,
    },
    Term(TermAction),
}

#[derive(Clone, Debug)]
enum TermAction {
    AddWorktree { path: PathBuf },
    RemoveWorktree { remove_project: Option<ProjectId> },
}

pub struct GitLogView {
    project: ProjectId,
    mode: Mode,
    title: String,
    selected: usize,
    viewport: usize,
    commits: Vec<Commit>,
    branches: Vec<Branch>,
    worktrees: Vec<Worktree>,
    commit_diff: Vec<FileDiff>,
    commit_highlight: DiffHighlight,
    commit_oid: Option<String>,
    load_error: Option<String>,
    pending: BTreeMap<u64, Pending>,
    pending_term: BTreeMap<TermId, TermAction>,
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let project = arg
        .get("project")
        .and_then(Value::as_str)
        .map(ProjectId::from)
        .unwrap_or_else(|| ProjectId::from(""));
    let mode = Mode::from_arg(arg);
    let commit_oid = arg
        .get("oid")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let title = if commit_oid.is_some() {
        "Commit".to_string()
    } else {
        mode.title().to_string()
    };
    Box::new(GitLogView {
        project,
        mode,
        title,
        selected: 0,
        viewport: 0,
        commits: Vec::new(),
        branches: Vec::new(),
        worktrees: Vec::new(),
        commit_diff: Vec::new(),
        commit_highlight: DiffHighlight::default(),
        commit_oid,
        load_error: None,
        pending: BTreeMap::new(),
        pending_term: BTreeMap::new(),
    })
}

pub fn register(r: &mut gakode_tui::Registry) {
    r.view("git-log", create);
    r.view("git-commit", create);

    r.bind(Binding {
        keys: "g l",
        label: "git log",
        command: "git.log",
    });
    r.bind(Binding {
        keys: "g b",
        label: "git branches",
        command: "git.branches",
    });
    r.bind(Binding {
        keys: "g f",
        label: "git fetch",
        command: "git.fetch",
    });
    r.bind(Binding {
        keys: "g p",
        label: "git push",
        command: "git.push",
    });
    r.bind(Binding {
        keys: "g w",
        label: "git worktrees",
        command: "git.worktrees",
    });

    r.global("git.log", open_log);
    r.global("git.branches", open_branches);
    r.global("git.fetch", fetch);
    r.global("git.push", push);
    r.global("git.worktrees", open_worktrees);
}

impl GitLogView {
    fn request(&mut self, cx: &mut Cx, req: ClientRequest, pending: Pending) {
        let tag = cx.request(req);
        self.pending.insert(tag, pending);
    }

    fn load(&mut self, cx: &mut Cx) {
        let (mut argv, pending) = match (&self.commit_oid, self.mode) {
            (Some(oid), _) => (show_argv(oid), Pending::LoadDiff),
            (None, Mode::Log) => (log_argv(0, 200), Pending::LoadLog),
            (None, Mode::Branches) => (branches_argv(), Pending::LoadBranches),
            (None, Mode::Worktrees) => (worktrees_argv(), Pending::LoadWorktrees),
        };
        argv.insert(0, "git".to_string());
        self.request(
            cx,
            ClientRequest::ProjectExec {
                project: self.project.clone(),
                argv,
                stdin: None,
            },
            pending,
        );
    }

    fn branch_or_notice(&self, cx: &mut Cx) -> Option<String> {
        let Some(branch) = self.branches.get(self.selected).map(|b| b.name.clone()) else {
            notice(cx, NoticeLevel::Warn, "No branch selected");
            return None;
        };
        Some(branch)
    }

    fn worktree_or_notice(&self, cx: &mut Cx) -> Option<Worktree> {
        let Some(worktree) = self.worktrees.get(self.selected).cloned() else {
            notice(cx, NoticeLevel::Warn, "No worktree selected");
            return None;
        };
        Some(worktree)
    }

    fn switch_branch(&mut self, branch: String, cx: &mut Cx) {
        if let Some(project) = current_project(cx.overview(), &self.project) {
            if project.jailed {
                self.branch_mutation(vec!["git".to_string(), "switch".to_string(), branch], cx);
            } else {
                open_command_terminal(
                    cx,
                    self.project.clone(),
                    project.root.clone(),
                    "git switch".to_string(),
                    vec!["git".to_string(), "switch".to_string(), branch],
                );
            }
            return;
        }
        notice(cx, NoticeLevel::Warn, "Project not found");
    }

    fn create_branch(&mut self, branch: String, cx: &mut Cx) {
        if !is_valid_branch_name(&branch) {
            notice(cx, NoticeLevel::Warn, "Invalid branch name");
            return;
        }
        if let Some(project) = current_project(cx.overview(), &self.project) {
            if project.jailed {
                self.branch_mutation(
                    vec![
                        "git".to_string(),
                        "switch".to_string(),
                        "-c".to_string(),
                        branch,
                    ],
                    cx,
                );
            } else {
                open_command_terminal(
                    cx,
                    self.project.clone(),
                    project.root.clone(),
                    "git switch -c".to_string(),
                    vec![
                        "git".to_string(),
                        "switch".to_string(),
                        "-c".to_string(),
                        branch,
                    ],
                );
            }
            return;
        }
        notice(cx, NoticeLevel::Warn, "Project not found");
    }

    fn add_worktree(&mut self, branch: String, cx: &mut Cx) {
        if !is_valid_branch_name(&branch) {
            notice(cx, NoticeLevel::Warn, "Invalid branch name");
            return;
        }
        let Some(project) = current_project(cx.overview(), &self.project) else {
            notice(cx, NoticeLevel::Warn, "No project selected");
            return;
        };
        let Some(target) = worktree_target(&project.root, &branch) else {
            notice(cx, NoticeLevel::Warn, "Cannot derive worktree target");
            return;
        };
        if let Err(message) = validate_worktree_target(&target) {
            notice(cx, NoticeLevel::Warn, &message);
            return;
        }

        let text = format!("Create worktree {branch} at {}?", target.to_string_lossy());
        cx.act(Action::Confirm {
            text,
            yes: vec![Action::Message {
                value: json!({
                    "type": "worktree_add_confirmed",
                    "branch": branch,
                    "target": target.to_string_lossy(),
                }),
            }],
        });
    }

    fn add_worktree_confirmed(&mut self, branch: String, target: PathBuf, cx: &mut Cx) {
        let Some(project) = current_project(cx.overview(), &self.project) else {
            return;
        };
        let tag = cx.request(ClientRequest::TermOpen {
            open: TermOpen {
                project: Some(self.project.clone()),
                cwd: project.root.clone(),
                kind: TermKind::Command {
                    argv: vec![
                        "git".to_string(),
                        "-c".to_string(),
                        "core.hooksPath=/dev/null".to_string(),
                        "worktree".to_string(),
                        "add".to_string(),
                        target.to_string_lossy().to_string(),
                        branch,
                    ],
                },
                title: Some("git worktree add".to_string()),
                cols: 120,
                rows: 16,
            },
        });
        self.pending
            .insert(tag, Pending::Term(TermAction::AddWorktree { path: target }));
    }

    fn remove_worktree(&mut self, worktree: Worktree, cx: &mut Cx) {
        if worktree.main {
            notice(
                cx,
                NoticeLevel::Warn,
                "Refusing to remove the main worktree",
            );
            return;
        }
        if let Err(message) = validate_worktree_target(&worktree.path) {
            notice(cx, NoticeLevel::Warn, &message);
            return;
        }

        let remove_project = project_for_root(cx.overview(), &worktree.path);
        let Some(check_project) = remove_project.clone() else {
            notice(
                cx,
                NoticeLevel::Warn,
                "Open the worktree as a project before removing it",
            );
            return;
        };

        self.request(
            cx,
            ClientRequest::ProjectExec {
                project: check_project,
                argv: vec![
                    "git".to_string(),
                    "status".to_string(),
                    "--porcelain".to_string(),
                ],
                stdin: None,
            },
            Pending::DirtyCheck {
                path: worktree.path,
                remove_project,
            },
        );
    }

    fn remove_worktree_confirmed(
        &mut self,
        path: PathBuf,
        remove_project: Option<ProjectId>,
        cx: &mut Cx,
    ) {
        let Some(project) = current_project(cx.overview(), &self.project) else {
            return;
        };
        let tag = cx.request(ClientRequest::TermOpen {
            open: TermOpen {
                project: Some(self.project.clone()),
                cwd: project.root.clone(),
                kind: TermKind::Command {
                    argv: vec![
                        "git".to_string(),
                        "-c".to_string(),
                        "core.hooksPath=/dev/null".to_string(),
                        "worktree".to_string(),
                        "remove".to_string(),
                        path.to_string_lossy().to_string(),
                    ],
                },
                title: Some("git worktree remove".to_string()),
                cols: 120,
                rows: 16,
            },
        });
        self.pending.insert(
            tag,
            Pending::Term(TermAction::RemoveWorktree { remove_project }),
        );
    }

    fn on_message(&mut self, value: Value, cx: &mut Cx) {
        match value.get("type").and_then(Value::as_str) {
            Some("branch_create") => {
                if let Some(branch) = value.get("branch").and_then(Value::as_str) {
                    self.create_branch(branch.to_string(), cx);
                }
            }
            Some("worktree_add") => {
                if let Some(branch) = value.get("branch").and_then(Value::as_str) {
                    self.add_worktree(branch.to_string(), cx);
                }
            }
            Some("worktree_add_confirmed") => {
                let branch = value
                    .get("branch")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let target = value
                    .get("target")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                if let (Some(branch), Some(target)) = (branch, target) {
                    self.add_worktree_confirmed(branch, target, cx);
                }
            }
            Some("worktree_remove_confirmed") => {
                let target = value
                    .get("target")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                let remove_project = value
                    .get("remove_project")
                    .and_then(Value::as_str)
                    .map(ProjectId::from);
                if let Some(path) = target {
                    self.remove_worktree_confirmed(path, remove_project, cx);
                }
            }
            _ => {}
        }
    }

    fn set_title_from_mode(&mut self) {
        if let Some(oid) = &self.commit_oid {
            self.title = format!("Commit {}", short_oid(oid));
        } else {
            self.title = self.mode.title().to_string();
        }
    }

    fn selection_len(&self) -> usize {
        if self.commit_oid.is_some() {
            commit_lines(&self.commit_diff).len().max(1)
        } else {
            match self.mode {
                Mode::Log => self.commits.len(),
                Mode::Branches => self.branches.len(),
                Mode::Worktrees => self.worktrees.len(),
            }
        }
    }

    fn set_selection(&mut self, selected: usize) {
        let len = self.selection_len();
        self.selected = if len == 0 {
            0
        } else {
            selected.min(len.saturating_sub(1))
        };
    }

    fn move_selection(&mut self, delta: isize) {
        if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        } else {
            self.set_selection(self.selected.saturating_add(delta as usize));
        }
    }

    fn sync_selection(&mut self) {
        self.set_selection(self.selected);
    }

    /// Parses a `git show` diff and, on success, stores it with its highlight. Split out
    /// of the `Pending::LoadDiff` response arm so tests can exercise the real parse and
    /// highlight construction without a `Cx`.
    fn apply_commit_diff(&mut self, stdout: &str) -> Result<(), String> {
        match parse_diff(stdout) {
            Ok(diff) => {
                self.commit_highlight = DiffHighlight::new(&diff);
                self.commit_diff = diff;
                Ok(())
            }
            Err(error) => Err(format!("Failed to parse git show output: {error}")),
        }
    }

    fn apply_term_result(&mut self, action: TermAction, code: Option<i32>, cx: &mut Cx) {
        match (action, code) {
            (TermAction::AddWorktree { path }, Some(0)) => {
                cx.act(Action::Request {
                    req: ClientRequest::ProjectOpen {
                        root: path,
                        mode: OpenMode::Default,
                    },
                    then: Then::Open {
                        place: Place::Current,
                    },
                });
                self.load(cx);
            }
            (TermAction::RemoveWorktree { remove_project }, Some(0)) => {
                if let Some(project) = remove_project {
                    cx.request(ClientRequest::ProjectForget { project });
                }
                self.load(cx);
            }
            (_, Some(code)) => notice(
                cx,
                NoticeLevel::Warn,
                &format!("worktree command failed ({code})"),
            ),
            (_, None) => notice(
                cx,
                NoticeLevel::Warn,
                "worktree command exited without status",
            ),
        }
    }

    fn maybe_finish_term_from_overview(&mut self, term: &TermId, cx: &mut Cx) {
        let Some(code) = cx
            .overview()
            .terminals
            .iter()
            .find(|summary| &summary.id == term)
            .and_then(|summary| summary.exited)
        else {
            return;
        };
        if let Some(action) = self.pending_term.remove(term) {
            self.apply_term_result(action, Some(code), cx);
        }
    }

    fn branch_mutation(&mut self, argv: Vec<String>, cx: &mut Cx) {
        self.request(
            cx,
            ClientRequest::ProjectExec {
                project: self.project.clone(),
                argv,
                stdin: None,
            },
            Pending::BranchMutation,
        );
    }
}

impl View for GitLogView {
    fn spec(&self) -> ViewSpec {
        if let Some(oid) = &self.commit_oid {
            ViewSpec {
                kind: "git-commit".to_string(),
                arg: json!({ "project": self.project.as_str(), "oid": oid }),
            }
        } else {
            ViewSpec {
                kind: "git-log".to_string(),
                arg: json!({
                    "project": self.project.as_str(),
                    "mode": match self.mode {
                        Mode::Log => "log",
                        Mode::Branches => "branches",
                        Mode::Worktrees => "worktrees",
                    }
                }),
            }
        }
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        self.set_title_from_mode();
        self.load(cx);
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        if key.mods.ctrl || key.mods.alt || key.mods.logo {
            return Handled::No;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.move_selection(1);
                Handled::Yes
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.move_selection(-1);
                Handled::Yes
            }
            KeyCode::Char('r') => {
                self.load(cx);
                Handled::Yes
            }
            KeyCode::Enter => {
                if self.commit_oid.is_some() {
                    return Handled::No;
                }
                match self.mode {
                    Mode::Log => {
                        if let Some(commit) = self.commits.get(self.selected) {
                            cx.act(Action::Open {
                                spec: ViewSpec {
                                    kind: "git-commit".to_string(),
                                    arg: json!({
                                        "project": self.project.as_str(),
                                        "oid": commit.oid,
                                    }),
                                },
                                place: Place::Current,
                            });
                        }
                    }
                    Mode::Branches => {
                        if let Some(branch) = self.branch_or_notice(cx) {
                            self.switch_branch(branch, cx);
                        }
                    }
                    Mode::Worktrees => {
                        if let Some(worktree) = self.worktree_or_notice(cx) {
                            cx.act(Action::Request {
                                req: ClientRequest::ProjectOpen {
                                    root: worktree.path,
                                    mode: OpenMode::Default,
                                },
                                then: Then::Open {
                                    place: Place::Current,
                                },
                            });
                        }
                    }
                }
                Handled::Yes
            }
            KeyCode::Char('c') if self.mode == Mode::Branches => {
                cx.act(Action::Prompt {
                    label: "New branch".to_string(),
                    initial: String::new(),
                    run: Box::new(|branch| {
                        vec![Action::Message {
                            value: json!({ "type": "branch_create", "branch": branch }),
                        }]
                    }),
                });
                Handled::Yes
            }
            KeyCode::Char('a') if self.mode == Mode::Worktrees => {
                cx.act(Action::Prompt {
                    label: "Branch".to_string(),
                    initial: String::new(),
                    run: Box::new(|branch| {
                        vec![Action::Message {
                            value: json!({ "type": "worktree_add", "branch": branch }),
                        }]
                    }),
                });
                Handled::Yes
            }
            KeyCode::Char('d') if self.mode == Mode::Worktrees => {
                if let Some(worktree) = self.worktree_or_notice(cx) {
                    self.remove_worktree(worktree, cx);
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }

    fn message(&mut self, value: Value, cx: &mut Cx) {
        self.on_message(value, cx);
    }

    fn push(&mut self, push: &Push, cx: &mut Cx) {
        match push {
            Push::TermExited { term, code } => {
                if let Some(action) = self.pending_term.remove(term) {
                    self.apply_term_result(action, *code, cx);
                }
            }
            Push::Overview { overview } => {
                for summary in &overview.terminals {
                    if let Some(code) = summary.exited
                        && let Some(action) = self.pending_term.remove(&summary.id)
                    {
                        self.apply_term_result(action, Some(code), cx);
                    }
                }
            }
            _ => {}
        }
    }

    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) {
        let Some(pending) = self.pending.remove(&tag) else {
            return;
        };

        match pending {
            Pending::LoadLog => {
                self.commits.clear();
                self.selected = 0;
                self.viewport = 0;
                self.load_error = None;
                match exec_stdout(result) {
                    Ok(stdout) => match parse_log(&stdout) {
                        Ok(commits) => self.commits = commits,
                        Err(error) => {
                            let message = format!("Failed to parse git log output: {error}");
                            self.load_error = Some(message.clone());
                            notice(cx, NoticeLevel::Warn, &message);
                        }
                    },
                    Err(error) => {
                        let message = format!("git log failed: {}", service_error_text(&error));
                        self.load_error = Some(message.clone());
                        notice(cx, NoticeLevel::Warn, &message);
                    }
                }
            }
            Pending::LoadDiff => {
                self.commit_diff.clear();
                self.commit_highlight = DiffHighlight::default();
                self.selected = 0;
                self.viewport = 0;
                self.load_error = None;
                match exec_stdout(result) {
                    Ok(stdout) => {
                        if let Err(message) = self.apply_commit_diff(&stdout) {
                            self.load_error = Some(message.clone());
                            notice(cx, NoticeLevel::Warn, &message);
                        }
                    }
                    Err(error) => {
                        let message = format!("git show failed: {}", service_error_text(&error));
                        self.load_error = Some(message.clone());
                        notice(cx, NoticeLevel::Warn, &message);
                    }
                }
            }
            Pending::LoadBranches => {
                self.branches.clear();
                self.viewport = 0;
                self.load_error = None;
                match exec_stdout(result) {
                    Ok(stdout) => match parse_branches(&stdout) {
                        Ok(branches) => self.branches = branches,
                        Err(error) => {
                            let message = format!("Failed to parse git branch output: {error}");
                            self.load_error = Some(message.clone());
                            notice(cx, NoticeLevel::Warn, &message);
                        }
                    },
                    Err(error) => {
                        let message = format!("git branch failed: {}", service_error_text(&error));
                        self.load_error = Some(message.clone());
                        notice(cx, NoticeLevel::Warn, &message);
                    }
                }
                self.selected = self
                    .branches
                    .iter()
                    .position(|branch| branch.current)
                    .unwrap_or(0);
                self.sync_selection();
            }
            Pending::LoadWorktrees => {
                self.worktrees.clear();
                self.selected = 0;
                self.viewport = 0;
                self.load_error = None;
                match exec_stdout(result) {
                    Ok(stdout) => match parse_worktrees(&stdout) {
                        Ok(worktrees) => self.worktrees = worktrees,
                        Err(error) => {
                            let message = format!("Failed to parse git worktree output: {error}");
                            self.load_error = Some(message.clone());
                            notice(cx, NoticeLevel::Warn, &message);
                        }
                    },
                    Err(error) => {
                        let message =
                            format!("git worktree failed: {}", service_error_text(&error));
                        self.load_error = Some(message.clone());
                        notice(cx, NoticeLevel::Warn, &message);
                    }
                }
            }
            Pending::BranchMutation => match exec_stdout(result) {
                Ok(_) => {
                    self.load(cx);
                }
                Err(error) => {
                    let message = format!("Branch update failed: {}", service_error_text(&error));
                    notice(cx, NoticeLevel::Warn, &message);
                }
            },
            Pending::DirtyCheck {
                path,
                remove_project,
            } => match exec_stdout(result) {
                Ok(stdout) if stdout.trim().is_empty() => {
                    cx.act(Action::Confirm {
                        text: format!("Remove worktree {}?", path.to_string_lossy()),
                        yes: vec![Action::Message {
                            value: json!({
                                "type": "worktree_remove_confirmed",
                                "target": path.to_string_lossy(),
                                "remove_project": remove_project.as_ref().map(ProjectId::as_str),
                            }),
                        }],
                    });
                }
                Ok(_) => notice(cx, NoticeLevel::Warn, "Refusing to remove a dirty worktree"),
                Err(ServiceError::Failed { message })
                | Err(ServiceError::Invalid { message })
                | Err(ServiceError::Denied { message }) => notice(cx, NoticeLevel::Warn, &message),
                Err(ServiceError::Busy)
                | Err(ServiceError::EngineChange)
                | Err(ServiceError::NeedsConfirmation)
                | Err(ServiceError::NotFound) => {
                    notice(cx, NoticeLevel::Warn, "Cannot verify worktree status")
                }
            },
            Pending::Term(term_action) => {
                if let ClientResult::Ok {
                    value: ClientResponse::Term { id },
                } = result
                {
                    self.pending_term.insert(id.clone(), term_action);
                    self.maybe_finish_term_from_overview(id, cx);
                } else {
                    notice(
                        cx,
                        NoticeLevel::Warn,
                        "Failed to start worktree command terminal",
                    );
                }
            }
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let theme = cx.theme;
        let mut header_lines = Vec::new();

        if let Some(oid) = &self.commit_oid {
            header_lines.push(Line::styled(
                format!("commit {}", sanitize(oid)),
                Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
            ));
            if let Some(error) = &self.load_error {
                header_lines.push(Line::styled(
                    sanitize(error).into_owned(),
                    Style::default().fg(theme.red),
                ));
            }
            let diff_offset = header_lines.len();

            let rows = commit_lines(&self.commit_diff);
            self.sync_selection();
            let virtual_len = rows.len().max(1);
            let selected = self.selected;
            let selected_line = diff_offset + selected.min(virtual_len - 1);
            let empty_message = rows.is_empty().then(|| {
                render_item(
                    selected == 0,
                    "(no diff)".to_string(),
                    Style::default().fg(theme.muted),
                    theme,
                )
            });
            let highlight = &self.commit_highlight;
            let window = build_window(
                &mut self.viewport,
                area,
                &mut header_lines,
                diff_offset,
                virtual_len,
                Some(selected_line),
                empty_message,
                |idx| render_commit_row(&rows[idx], idx == selected, highlight, theme),
            );

            return finish_window(window, area, buf, theme);
        }

        if let Some(error) = &self.load_error {
            header_lines.push(Line::styled(
                sanitize(error).into_owned(),
                Style::default().fg(theme.red),
            ));
        }
        let diff_offset = header_lines.len();
        self.sync_selection();
        let selected = self.selected;

        let window = match self.mode {
            Mode::Log => {
                let virtual_len = self.commits.len().max(1);
                let is_empty = self.commits.is_empty();
                let selected_line = (!is_empty).then(|| diff_offset + selected);
                let empty_message = is_empty.then(|| {
                    Line::styled("No commits".to_string(), Style::default().fg(theme.muted))
                });
                let commits = &self.commits;
                build_window(
                    &mut self.viewport,
                    area,
                    &mut header_lines,
                    diff_offset,
                    virtual_len,
                    selected_line,
                    empty_message,
                    |idx| {
                        let commit = &commits[idx];
                        render_item(
                            idx == selected,
                            format!(
                                "{} {} ({})",
                                short_oid(&commit.oid),
                                sanitize(&commit.subject),
                                sanitize(&commit.author)
                            ),
                            Style::default().fg(theme.fg),
                            theme,
                        )
                    },
                )
            }
            Mode::Branches => {
                let virtual_len = self.branches.len().max(1);
                let is_empty = self.branches.is_empty();
                let selected_line = (!is_empty).then(|| diff_offset + selected);
                let empty_message = is_empty.then(|| {
                    Line::styled("No branches".to_string(), Style::default().fg(theme.muted))
                });
                let branches = &self.branches;
                build_window(
                    &mut self.viewport,
                    area,
                    &mut header_lines,
                    diff_offset,
                    virtual_len,
                    selected_line,
                    empty_message,
                    |idx| {
                        let branch = &branches[idx];
                        let mut text = if branch.current {
                            format!("{} *", sanitize(&branch.name))
                        } else {
                            sanitize(&branch.name).into_owned()
                        };
                        if let Some(upstream) = &branch.upstream {
                            text.push_str(&format!(" -> {}", sanitize(upstream)));
                        }
                        render_item(idx == selected, text, Style::default().fg(theme.fg), theme)
                    },
                )
            }
            Mode::Worktrees => {
                let virtual_len = self.worktrees.len().max(1);
                let is_empty = self.worktrees.is_empty();
                let selected_line = (!is_empty).then(|| diff_offset + selected);
                let empty_message = is_empty.then(|| {
                    Line::styled("No worktrees".to_string(), Style::default().fg(theme.muted))
                });
                let worktrees = &self.worktrees;
                build_window(
                    &mut self.viewport,
                    area,
                    &mut header_lines,
                    diff_offset,
                    virtual_len,
                    selected_line,
                    empty_message,
                    |idx| {
                        let worktree = &worktrees[idx];
                        let mut text = sanitize(&worktree.path.to_string_lossy()).into_owned();
                        if let Some(branch) = &worktree.branch {
                            text.push_str(&format!(" [{}]", sanitize(branch)));
                        }
                        if worktree.main {
                            text.push_str(" (main)");
                        }
                        render_item(idx == selected, text, Style::default().fg(theme.fg), theme)
                    },
                )
            }
        };
        finish_window(window, area, buf, theme)
    }
}

#[derive(Clone, Debug)]
struct CommitLine {
    text: String,
    kind: gakode_git::LineKind,
    at: Option<(usize, usize, usize)>,
}

fn commit_lines(diff: &[FileDiff]) -> Vec<CommitLine> {
    let mut lines = Vec::new();
    for (file_idx, file) in diff.iter().enumerate() {
        let name = file
            .new_path
            .as_ref()
            .or(file.old_path.as_ref())
            .cloned()
            .unwrap_or_else(|| "(unknown)".to_string());
        lines.push(CommitLine {
            text: format!("diff -- {}", sanitize(&name)),
            kind: gakode_git::LineKind::Context,
            at: None,
        });
        if file.binary {
            lines.push(CommitLine {
                text: "  (binary)".to_string(),
                kind: gakode_git::LineKind::NoNewline,
                at: None,
            });
        }
        for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
            lines.push(CommitLine {
                text: sanitize(&hunk.header).into_owned(),
                kind: gakode_git::LineKind::Context,
                at: None,
            });
            for (line_idx, line) in hunk.lines.iter().enumerate() {
                if line.kind == gakode_git::LineKind::NoNewline {
                    lines.push(CommitLine {
                        text: format!("\\{}", sanitize(&line.text)),
                        kind: line.kind,
                        at: None,
                    });
                } else {
                    lines.push(CommitLine {
                        text: sanitize(&line.text).into_owned(),
                        kind: line.kind,
                        at: Some((file_idx, hunk_idx, line_idx)),
                    });
                }
            }
        }
    }
    lines
}

fn commit_style(theme: &gakode_tui::Theme, line: &CommitLine) -> Style {
    match line.kind {
        gakode_git::LineKind::Added => Style::default().fg(theme.green),
        gakode_git::LineKind::Removed => Style::default().fg(theme.red),
        gakode_git::LineKind::NoNewline => Style::default().fg(theme.muted),
        gakode_git::LineKind::Context => {
            if line.text.starts_with("diff --") {
                Style::default().fg(theme.cyan)
            } else if line.text.starts_with("@@") {
                Style::default().fg(theme.yellow)
            } else {
                Style::default().fg(theme.fg)
            }
        }
    }
}

fn render_commit_row(
    row: &CommitLine,
    selected: bool,
    highlight: &DiffHighlight,
    theme: &gakode_tui::Theme,
) -> Line<'static> {
    let Some((file, hunk, line_idx)) = row.at else {
        return render_item(selected, row.text.clone(), commit_style(theme, row), theme);
    };
    let prefix = if selected { "> " } else { "  " };
    let code = highlight.line(file, hunk, line_idx);
    let mut line = diff_line(prefix, row.kind, &row.text, code, theme);
    if selected {
        line.spans = line
            .spans
            .into_iter()
            .map(|span| {
                Span::styled(
                    span.content,
                    Style::default()
                        .fg(theme.bg)
                        .bg(theme.blue)
                        .add_modifier(Modifier::BOLD),
                )
            })
            .collect();
    }
    line
}

fn update_viewport(viewport: &mut usize, height: u16, selected_line: Option<usize>) {
    let visible = usize::from(height);
    if visible == 0 {
        *viewport = 0;
        return;
    }
    let Some(selected_line) = selected_line else {
        return;
    };
    if selected_line < *viewport {
        *viewport = selected_line;
    }
    let bottom = *viewport + visible.saturating_sub(1);
    if selected_line > bottom {
        *viewport = selected_line + 1 - visible;
    }
}

/// Returns `(start, header_end, row_start, row_end)`: the absolute logical line to start
/// drawing at, how far into `header_len` that window still covers, and which row indices
/// (of up to `virtual_len`) fall in the rest of the window.
fn visible_window(
    viewport: usize,
    height: u16,
    header_len: usize,
    virtual_len: usize,
) -> (usize, usize, usize, usize) {
    let visible = usize::from(height);
    let total = header_len + virtual_len;
    let start = viewport.min(total.saturating_sub(1));
    let end = (start + visible).min(total);
    let header_end = header_len.min(end);
    let row_start = start.saturating_sub(header_len).min(virtual_len);
    let row_end = end.saturating_sub(header_len).min(virtual_len);
    (start, header_end, row_start, row_end)
}

/// Builds one frame's visible window: advances `viewport`, drains whichever header lines
/// are still in view, then either the empty-state line or `render_row` for each row index
/// in range. Shared by every mode in `GitLogView::render` so the window arithmetic and the
/// header/row stitching exist once.
#[allow(clippy::too_many_arguments)]
fn build_window(
    viewport: &mut usize,
    area: Rect,
    header_lines: &mut Vec<Line<'static>>,
    diff_offset: usize,
    virtual_len: usize,
    selected_line: Option<usize>,
    empty_message: Option<Line<'static>>,
    mut render_row: impl FnMut(usize) -> Line<'static>,
) -> Vec<Line<'static>> {
    update_viewport(viewport, area.height, selected_line);
    let (start, header_end, row_start, row_end) =
        visible_window(*viewport, area.height, diff_offset, virtual_len);
    let mut window: Vec<Line<'static>> = if start < header_end {
        header_lines.drain(start..header_end).collect()
    } else {
        Vec::new()
    };
    if let Some(empty_message) = empty_message {
        if row_start < row_end {
            window.push(empty_message);
        }
    } else {
        for idx in row_start..row_end {
            window.push(render_row(idx));
        }
    }
    window
}

fn finish_window(
    window: Vec<Line<'static>>,
    area: Rect,
    buf: &mut Buffer,
    theme: &gakode_tui::Theme,
) -> Option<(u16, u16)> {
    Paragraph::new(window).render(area, buf);
    extend_tint(area, buf, theme);
    None
}

fn render_item(
    selected: bool,
    text: String,
    base: Style,
    theme: &gakode_tui::Theme,
) -> Line<'static> {
    let marker = if selected { "> " } else { "  " };
    let style = if selected {
        base.bg(theme.blue)
            .fg(theme.bg)
            .add_modifier(Modifier::BOLD)
    } else {
        base
    };
    Line::from(vec![
        Span::styled(marker.to_string(), style),
        Span::styled(text, style),
    ])
}

fn current_project<'a>(overview: &'a Overview, id: &ProjectId) -> Option<&'a ProjectSummary> {
    overview.projects.iter().find(|p| &p.id == id)
}

fn project_for_root(overview: &Overview, root: &Path) -> Option<ProjectId> {
    overview
        .projects
        .iter()
        .find(|p| p.root == root)
        .map(|p| p.id.clone())
}

fn open_log(cx: &mut Cx) {
    open_mode(cx, Mode::Log);
}

fn open_branches(cx: &mut Cx) {
    open_mode(cx, Mode::Branches);
}

fn open_worktrees(cx: &mut Cx) {
    open_mode(cx, Mode::Worktrees);
}

fn open_mode(cx: &mut Cx, mode: Mode) {
    let Some(project) = cx.project().cloned() else {
        notice(cx, NoticeLevel::Warn, "No project selected");
        return;
    };
    let mode_name = match mode {
        Mode::Log => "log",
        Mode::Branches => "branches",
        Mode::Worktrees => "worktrees",
    };
    cx.act(Action::Open {
        spec: ViewSpec {
            kind: "git-log".to_string(),
            arg: json!({ "project": project.as_str(), "mode": mode_name }),
        },
        place: Place::Float,
    });
}

fn fetch(cx: &mut Cx) {
    let Some(project_id) = cx.project().cloned() else {
        notice(cx, NoticeLevel::Warn, "No project selected");
        return;
    };
    let Some(project) = current_project(cx.overview(), &project_id).cloned() else {
        notice(cx, NoticeLevel::Warn, "Project not found");
        return;
    };

    if project.jailed {
        cx.act(Action::Request {
            req: ClientRequest::ProjectTool {
                project: project_id,
                tool: "git__fetch".to_string(),
                args: json!({}),
            },
            then: Then::Nothing,
        });
        return;
    }

    open_command_terminal(
        cx,
        project.id,
        project.root,
        "git fetch".to_string(),
        vec![
            "git".to_string(),
            "fetch".to_string(),
            "--prune".to_string(),
        ],
    );
}

fn push(cx: &mut Cx) {
    let Some(project_id) = cx.project().cloned() else {
        notice(cx, NoticeLevel::Warn, "No project selected");
        return;
    };
    let Some(project) = current_project(cx.overview(), &project_id).cloned() else {
        notice(cx, NoticeLevel::Warn, "Project not found");
        return;
    };

    cx.act(Action::Prompt {
        label: "Branch to push".to_string(),
        initial: String::new(),
        run: Box::new(move |branch| {
            if !is_valid_branch_name(&branch) {
                return vec![Action::Notice {
                    level: NoticeLevel::Warn,
                    text: "Invalid branch name".to_string(),
                }];
            }

            let normal = push_action(&project, branch.clone(), false);
            let force = push_action(&project, branch, true);

            vec![Action::Pick {
                title: "Push mode".to_string(),
                items: vec![
                    PickItem {
                        label: "Push with upstream".to_string(),
                        detail: String::new(),
                        actions: vec![normal],
                    },
                    PickItem {
                        label: "Force push with lease".to_string(),
                        detail: "Requires confirmation".to_string(),
                        actions: vec![Action::Confirm {
                            text: "Force push with lease?".to_string(),
                            yes: vec![force],
                        }],
                    },
                ],
            }]
        }),
    });
}

fn push_action(project: &ProjectSummary, branch: String, force_with_lease: bool) -> Action {
    if project.jailed {
        return Action::Request {
            req: ClientRequest::ProjectTool {
                project: project.id.clone(),
                tool: "git__push".to_string(),
                args: json!({
                    "branch": branch,
                    "setUpstream": true,
                    "forceWithLease": force_with_lease,
                }),
            },
            then: Then::Nothing,
        };
    }

    let mut argv = vec![
        "git".to_string(),
        "push".to_string(),
        "--set-upstream".to_string(),
    ];
    if force_with_lease {
        argv.push("--force-with-lease".to_string());
    }
    argv.push("origin".to_string());
    argv.push(branch);

    Action::Request {
        req: ClientRequest::TermOpen {
            open: TermOpen {
                project: Some(project.id.clone()),
                cwd: project.root.clone(),
                kind: TermKind::Command { argv },
                title: Some("git push".to_string()),
                cols: 120,
                rows: 16,
            },
        },
        then: Then::Open {
            place: Place::Current,
        },
    }
}

fn open_command_terminal(
    cx: &mut Cx,
    project: ProjectId,
    cwd: PathBuf,
    title: String,
    argv: Vec<String>,
) {
    cx.act(Action::Request {
        req: ClientRequest::TermOpen {
            open: TermOpen {
                project: Some(project),
                cwd,
                kind: TermKind::Command { argv },
                title: Some(title),
                cols: 120,
                rows: 16,
            },
        },
        then: Then::Open {
            place: Place::Current,
        },
    });
}

fn validate_worktree_target(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Worktree target must be absolute".to_string());
    }
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err("Worktree target must not contain '..'".to_string());
    }
    let Some(home) = std::env::var_os("HOME") else {
        return Err("HOME is not set".to_string());
    };
    let root = PathBuf::from(home).join("Projects").join("worktrees");
    if !path.starts_with(&root) {
        return Err(format!(
            "Worktree target must be under {}",
            root.to_string_lossy()
        ));
    }
    if path == root {
        return Err("Worktree target must name a directory under worktrees".to_string());
    }
    Ok(())
}

fn worktree_target(project_root: &Path, branch: &str) -> Option<PathBuf> {
    let repo = project_root.file_name()?.to_str()?;
    let slug = branch.replace('/', "-");
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Projects")
            .join("worktrees")
            .join(format!("{repo}-{slug}")),
    )
}

fn is_valid_branch_name(branch: &str) -> bool {
    if branch.is_empty() {
        return false;
    }
    if branch.starts_with('-')
        || branch.starts_with('+')
        || branch.starts_with('.')
        || branch.ends_with('/')
    {
        return false;
    }
    if branch.contains(' ') || branch.contains("..") || branch.contains("@{") {
        return false;
    }
    if branch.contains(':') || branch.contains('?') || branch.contains('*') || branch.contains('[')
    {
        return false;
    }
    if branch.contains('\\') || branch.contains("//") {
        return false;
    }
    !branch
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == ".." || part.ends_with(".lock"))
}

fn exec_stdout(result: &ClientResult) -> Result<String, ServiceError> {
    match result {
        ClientResult::Ok {
            value: ClientResponse::Exec { output },
        } => {
            if output.truncated {
                return Err(ServiceError::Failed {
                    message: "Git command output was truncated".to_string(),
                });
            }
            if output.exit_code == Some(0) {
                return Ok(output.stdout.clone());
            }
            let detail = if !output.stderr.trim().is_empty() {
                output.stderr.trim().to_string()
            } else if !output.stdout.trim().is_empty() {
                output.stdout.trim().to_string()
            } else {
                "no output".to_string()
            };
            let code = output
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "signal".to_string());
            Err(ServiceError::Failed {
                message: format!("Git command failed ({code}): {detail}"),
            })
        }
        ClientResult::Err { error } => Err(error.clone()),
        _ => Err(ServiceError::Failed {
            message: "unexpected response".to_string(),
        }),
    }
}

fn service_error_text(error: &ServiceError) -> String {
    match error {
        ServiceError::Failed { message }
        | ServiceError::Invalid { message }
        | ServiceError::Denied { message } => message.clone(),
        ServiceError::Busy => "busy".to_string(),
        ServiceError::EngineChange => "engine changed".to_string(),
        ServiceError::NeedsConfirmation => "needs confirmation".to_string(),
        ServiceError::NotFound => "not found".to_string(),
    }
}

fn short_oid(oid: &str) -> String {
    oid.chars().take(12).collect()
}

fn notice(cx: &mut Cx, level: NoticeLevel, text: &str) {
    cx.act(Action::Notice {
        level,
        text: text.to_string(),
    });
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use gakode_contracts::{
        ClientRequest, ClientResponse, ClientResult, ExecOutput, NoticeLevel, Overview,
        ProjectState, ProjectSummary, Push, TermKind, TermSummary,
    };
    use gakode_core::{ProjectId, TermId};
    use gakode_git::{DiffLine, FileDiff, Hunk, LineKind, Worktree};
    use gakode_highlight::settle;
    use gakode_tui::{Action, Harness, Registry, RenderCx, Theme, View};
    use ratatui::{buffer::Buffer, layout::Rect, style::Modifier};

    use super::{
        Mode, create, is_valid_branch_name, push_action, validate_worktree_target, worktree_target,
    };

    fn project(jailed: bool) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId::from("p-1"),
            root: PathBuf::from("/tmp/repo"),
            name: "repo".to_string(),
            state: ProjectState::Ready,
            jailed,
            profile: "github".to_string(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }
    }

    #[test]
    fn register_has_unique_bindings() {
        let mut r = Registry::new();
        super::register(&mut r);
    }

    #[test]
    fn push_action_jailed_uses_git_tool_with_upstream_and_lease_flag() {
        let project = project(true);
        let action = push_action(&project, "main".to_string(), true);
        let Action::Request { req, .. } = action else {
            panic!("expected request action");
        };
        let gakode_contracts::ClientRequest::ProjectTool { tool, args, .. } = req else {
            panic!("expected project tool");
        };
        assert_eq!(tool, "git__push");
        assert_eq!(args["branch"], "main");
        assert_eq!(args["setUpstream"], true);
        assert_eq!(args["forceWithLease"], true);
    }

    #[test]
    fn push_action_unjailed_uses_terminal_fallback() {
        let project = project(false);
        let action = push_action(&project, "main".to_string(), false);
        let Action::Request { req, .. } = action else {
            panic!("expected request action");
        };
        let gakode_contracts::ClientRequest::TermOpen { open } = req else {
            panic!("expected terminal request");
        };
        let gakode_contracts::TermKind::Command { argv } = open.kind else {
            panic!("expected command terminal");
        };
        assert_eq!(
            argv,
            vec!["git", "push", "--set-upstream", "origin", "main"]
        );
    }

    #[test]
    fn validate_worktree_target_rejects_outside_projects_worktrees() {
        let home = std::env::var("HOME").expect("HOME");
        let ok = PathBuf::from(&home)
            .join("Projects")
            .join("worktrees")
            .join("repo-main");
        assert!(validate_worktree_target(&ok).is_ok());

        let bad = PathBuf::from(&home).join("tmp").join("repo-main");
        assert!(validate_worktree_target(&bad).is_err());
    }

    #[test]
    fn worktree_target_uses_home_projects_worktrees() {
        let target = worktree_target(PathBuf::from("/tmp/repo").as_path(), "feat/x").unwrap();
        assert!(
            target
                .to_string_lossy()
                .contains("Projects/worktrees/repo-feat-x")
        );
    }

    #[test]
    fn branch_name_validation_rejects_invalid_forms() {
        assert!(is_valid_branch_name("feat/x"));
        assert!(!is_valid_branch_name(""));
        assert!(!is_valid_branch_name("../x"));
        assert!(!is_valid_branch_name("has space"));
        assert!(!is_valid_branch_name("-bad"));
        assert!(!is_valid_branch_name("+main"));
        assert!(!is_valid_branch_name("main:other"));
        assert!(!is_valid_branch_name("a..b"));
    }

    fn exec_result(exit_code: Option<i32>, stdout: &str) -> ClientResult {
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code,
                    stdout: stdout.to_string(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        }
    }

    fn project_exec_argv(harness: &mut Harness) -> Vec<String> {
        let mut requests = harness.requests();
        assert_eq!(requests.len(), 1);
        let ClientRequest::ProjectExec {
            project,
            argv,
            stdin: None,
        } = requests.pop().unwrap().1
        else {
            panic!("expected project exec");
        };
        assert_eq!(project.as_str(), "p-1");
        argv
    }

    #[test]
    fn loads_execute_git_once_before_helper_arguments() {
        use serde_json::json;

        for (arg, first_arg) in [
            (json!({"project":"p-1"}), "log"),
            (json!({"project":"p-1","oid":"abc123"}), "-c"),
            (json!({"project":"p-1","mode":"branches"}), "branch"),
            (json!({"project":"p-1","mode":"worktrees"}), "worktree"),
        ] {
            let mut harness = Harness::new(create(&arg), 80, 20);
            let argv = project_exec_argv(&mut harness);
            assert_eq!(argv[..2], ["git", first_arg]);
            if first_arg == "-c" {
                assert_eq!(argv[3], "show");
                assert_eq!(argv.last().unwrap(), "abc123");
            }
        }
    }

    #[test]
    fn jailed_branch_selection_executes_git_switch() {
        let view = create(&serde_json::json!({"project":"p-1","mode":"branches"}));
        let mut harness = Harness::new(view, 80, 20);
        harness.overview(Overview {
            projects: vec![project(true)],
            ..Overview::default()
        });
        let tag = harness.requests()[0].0;
        harness.respond(tag, exec_result(Some(0), " \x1ffeat/x\x1f\x1f\n"));
        harness.key("RET");
        assert_eq!(project_exec_argv(&mut harness), ["git", "switch", "feat/x"]);
    }

    fn removal_actions(exit_code: Option<i32>, stdout: &str) -> Vec<Action> {
        let worktree_path = PathBuf::from(std::env::var("HOME").expect("HOME"))
            .join("Projects")
            .join("worktrees")
            .join("repo-main");

        let view = super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Worktrees,
            title: "Worktrees".to_string(),
            selected: 0,
            viewport: 0,
            commits: vec![],
            branches: vec![],
            worktrees: vec![Worktree {
                path: worktree_path.clone(),
                branch: Some("main".to_string()),
                main: false,
            }],
            commit_diff: vec![],
            commit_highlight: gakode_highlight::DiffHighlight::default(),
            commit_oid: None,
            load_error: None,
            pending: BTreeMap::new(),
            pending_term: BTreeMap::new(),
        };

        let mut worktree_project = project(true);
        worktree_project.id = ProjectId::from("p-2");
        worktree_project.root = worktree_path;

        let mut harness = Harness::new(Box::new(view), 80, 20);
        harness.overview(Overview {
            projects: vec![project(true), worktree_project],
            chats: vec![],
            attention: vec![],
            terminals: vec![],
        });
        let _ = harness.requests();
        harness.key("d");

        let requests = harness.requests();
        assert_eq!(requests.len(), 1);
        harness.respond(requests[0].0, exec_result(exit_code, stdout));
        harness.actions()
    }

    #[test]
    fn failed_or_missing_status_never_prompts_for_removal() {
        for code in [Some(128), None] {
            let actions = removal_actions(code, "");
            assert!(matches!(
                actions.as_slice(),
                [Action::Notice {
                    level: NoticeLevel::Warn,
                    ..
                }]
            ));
        }
    }

    #[test]
    fn clean_worktree_removal_requires_confirmation() {
        assert!(matches!(
            removal_actions(Some(0), "").as_slice(),
            [Action::Confirm { .. }]
        ));
    }

    #[test]
    fn dirty_worktree_removal_is_refused() {
        let actions = removal_actions(Some(0), " M src/lib.rs\n");
        assert!(actions.iter().any(|a| {
            matches!(
                a,
                Action::Notice {
                    level: gakode_contracts::NoticeLevel::Warn,
                    text,
                } if text.contains("dirty worktree")
            )
        }));
    }

    #[test]
    fn add_worktree_term_exit_opens_project() {
        let home = std::env::var("HOME").expect("HOME");
        let target = PathBuf::from(home)
            .join("Projects")
            .join("worktrees")
            .join("repo-main");

        let view = super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Worktrees,
            title: "Worktrees".to_string(),
            selected: 0,
            viewport: 0,
            commits: vec![],
            branches: vec![],
            worktrees: vec![],
            commit_diff: vec![],
            commit_highlight: gakode_highlight::DiffHighlight::default(),
            commit_oid: None,
            load_error: None,
            pending: BTreeMap::new(),
            pending_term: BTreeMap::from([(
                TermId::from("m-1"),
                super::TermAction::AddWorktree {
                    path: target.clone(),
                },
            )]),
        };
        let mut harness = Harness::new(Box::new(view), 80, 20);
        harness.overview(Overview {
            projects: vec![project(true)],
            chats: vec![],
            attention: vec![],
            terminals: vec![],
        });
        harness.push(Push::TermExited {
            term: TermId::from("m-1"),
            code: Some(0),
        });
        let actions = harness.actions();
        assert!(actions.iter().any(|a| {
            matches!(
                a,
                Action::Request {
                    req: gakode_contracts::ClientRequest::ProjectOpen { root, .. },
                    ..
                } if root == &target
            )
        }));
    }

    #[test]
    fn add_worktree_completion_uses_overview_fast_exit_once() {
        let home = std::env::var("HOME").expect("HOME");
        let target = PathBuf::from(home)
            .join("Projects")
            .join("worktrees")
            .join("repo-main");

        let mut harness = Harness::new(
            create(&serde_json::json!({"project":"p-1","mode":"worktrees"})),
            80,
            20,
        );
        harness.overview(Overview {
            projects: vec![project(true)],
            chats: vec![],
            attention: vec![],
            terminals: vec![TermSummary {
                id: TermId::from("m-1"),
                project: Some(ProjectId::from("p-1")),
                title: "git worktree add".to_string(),
                kind: TermKind::Command {
                    argv: vec!["git".to_string()],
                },
                exited: Some(0),
            }],
        });
        let _ = harness.requests();

        let view = super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Worktrees,
            title: "Worktrees".to_string(),
            selected: 0,
            viewport: 0,
            commits: vec![],
            branches: vec![],
            worktrees: vec![],
            commit_diff: vec![],
            commit_highlight: gakode_highlight::DiffHighlight::default(),
            commit_oid: None,
            load_error: None,
            pending: BTreeMap::from([(
                7,
                super::Pending::Term(super::TermAction::AddWorktree {
                    path: target.clone(),
                }),
            )]),
            pending_term: BTreeMap::new(),
        };
        let mut harness = Harness::new(Box::new(view), 80, 20);
        harness.overview(Overview {
            projects: vec![project(true)],
            chats: vec![],
            attention: vec![],
            terminals: vec![TermSummary {
                id: TermId::from("m-1"),
                project: Some(ProjectId::from("p-1")),
                title: "git worktree add".to_string(),
                kind: TermKind::Command {
                    argv: vec!["git".to_string()],
                },
                exited: Some(0),
            }],
        });
        harness.respond(
            7,
            ClientResult::Ok {
                value: ClientResponse::Term {
                    id: TermId::from("m-1"),
                },
            },
        );
        let actions = harness.actions();
        let opens = actions
            .iter()
            .filter(|action| {
                matches!(
                    action,
                    Action::Request {
                        req: ClientRequest::ProjectOpen { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(opens, 1);
    }

    #[test]
    fn add_worktree_duplicate_exit_events_complete_once() {
        let home = std::env::var("HOME").expect("HOME");
        let target = PathBuf::from(home)
            .join("Projects")
            .join("worktrees")
            .join("repo-main");

        let view = super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Worktrees,
            title: "Worktrees".to_string(),
            selected: 0,
            viewport: 0,
            commits: vec![],
            branches: vec![],
            worktrees: vec![],
            commit_diff: vec![],
            commit_highlight: gakode_highlight::DiffHighlight::default(),
            commit_oid: None,
            load_error: None,
            pending: BTreeMap::new(),
            pending_term: BTreeMap::from([(
                TermId::from("m-1"),
                super::TermAction::AddWorktree { path: target },
            )]),
        };
        let mut harness = Harness::new(Box::new(view), 80, 20);
        harness.overview(Overview {
            projects: vec![project(true)],
            chats: vec![],
            attention: vec![],
            terminals: vec![],
        });

        harness.push(Push::Overview {
            overview: Overview {
                projects: vec![project(true)],
                chats: vec![],
                attention: vec![],
                terminals: vec![TermSummary {
                    id: TermId::from("m-1"),
                    project: Some(ProjectId::from("p-1")),
                    title: "git worktree add".to_string(),
                    kind: TermKind::Command {
                        argv: vec!["git".to_string()],
                    },
                    exited: Some(0),
                }],
            },
        });
        harness.push(Push::TermExited {
            term: TermId::from("m-1"),
            code: Some(0),
        });

        let actions = harness.actions();
        let opens = actions
            .iter()
            .filter(|action| {
                matches!(
                    action,
                    Action::Request {
                        req: ClientRequest::ProjectOpen { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(opens, 1);
    }

    #[test]
    fn term_open_failure_warns_without_project_effects() {
        let home = std::env::var("HOME").expect("HOME");
        let target = PathBuf::from(home)
            .join("Projects")
            .join("worktrees")
            .join("repo-main");
        let view = super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Worktrees,
            title: "Worktrees".to_string(),
            selected: 0,
            viewport: 0,
            commits: vec![],
            branches: vec![],
            worktrees: vec![],
            commit_diff: vec![],
            commit_highlight: gakode_highlight::DiffHighlight::default(),
            commit_oid: None,
            load_error: None,
            pending: BTreeMap::from([(
                9,
                super::Pending::Term(super::TermAction::AddWorktree { path: target }),
            )]),
            pending_term: BTreeMap::new(),
        };
        let mut harness = Harness::new(Box::new(view), 80, 20);
        harness.overview(Overview {
            projects: vec![project(true)],
            chats: vec![],
            attention: vec![],
            terminals: vec![],
        });

        harness.respond(
            9,
            ClientResult::Err {
                error: gakode_contracts::ServiceError::Failed {
                    message: "open failed".to_string(),
                },
            },
        );

        let actions = harness.actions();
        assert!(actions.iter().any(|action| {
            matches!(
                action,
                Action::Notice {
                    level: NoticeLevel::Warn,
                    text,
                } if text.contains("Failed to start worktree command terminal")
            )
        }));
        assert!(!actions.iter().any(|action| {
            matches!(
                action,
                Action::Request {
                    req: ClientRequest::ProjectOpen { .. } | ClientRequest::ProjectForget { .. },
                    ..
                }
            )
        }));
    }

    #[test]
    fn commit_render_keeps_selected_line_visible_on_small_terminal() {
        let view = super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Log,
            title: "Commit".to_string(),
            selected: 5,
            viewport: 0,
            commits: vec![],
            branches: vec![],
            worktrees: vec![],
            commit_diff: vec![FileDiff {
                old_path: Some("src/lib.rs".to_string()),
                new_path: Some("src/lib.rs".to_string()),
                header: vec![],
                binary: false,
                hunks: vec![Hunk {
                    header: "@@ -1,4 +1,4 @@".to_string(),
                    lines: vec![
                        DiffLine {
                            kind: LineKind::Added,
                            old: None,
                            new: Some(1),
                            text: "line-01".to_string(),
                        },
                        DiffLine {
                            kind: LineKind::Added,
                            old: None,
                            new: Some(2),
                            text: "line-02".to_string(),
                        },
                        DiffLine {
                            kind: LineKind::Added,
                            old: None,
                            new: Some(3),
                            text: "line-03".to_string(),
                        },
                        DiffLine {
                            kind: LineKind::Added,
                            old: None,
                            new: Some(4),
                            text: "line-04".to_string(),
                        },
                    ],
                }],
            }],
            commit_highlight: gakode_highlight::DiffHighlight::default(),
            commit_oid: Some("1234567890abcdef".to_string()),
            load_error: None,
            pending: BTreeMap::new(),
            pending_term: BTreeMap::new(),
        };

        let mut harness = Harness::new(Box::new(view), 40, 4);
        let _ = harness.requests();
        let screen = harness.screen().join("\n");
        assert!(screen.contains("> +line-04"), "screen was:\n{screen}");
    }

    #[test]
    fn create_view_defaults_to_log_mode() {
        let view = create(&serde_json::json!({"project":"p-1"}));
        assert_eq!(view.title(), "Git log");
    }

    fn commit_view(diff: Vec<FileDiff>, selected: usize, viewport: usize) -> super::GitLogView {
        super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Log,
            title: "Commit".to_string(),
            selected,
            viewport,
            commits: vec![],
            branches: vec![],
            worktrees: vec![],
            commit_highlight: super::DiffHighlight::new(&diff),
            commit_diff: diff,
            commit_oid: Some("deadbeef".to_string()),
            load_error: None,
            pending: BTreeMap::new(),
            pending_term: BTreeMap::new(),
        }
    }

    fn render_to_buffer(view: &mut super::GitLogView, area: Rect) -> Buffer {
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
    fn highlight_git_log_commit_unselected_added_and_removed_rows_are_tinted_with_signed_colours() {
        let diff = vec![FileDiff {
            old_path: Some("f".to_string()),
            new_path: Some("f".to_string()),
            header: vec![],
            binary: false,
            hunks: vec![Hunk {
                header: "@@ -1,3 +1,3 @@".to_string(),
                lines: vec![
                    DiffLine {
                        kind: LineKind::Removed,
                        old: Some(1),
                        new: None,
                        text: "old".to_string(),
                    },
                    DiffLine {
                        kind: LineKind::Added,
                        old: None,
                        new: Some(1),
                        text: "new".to_string(),
                    },
                    DiffLine {
                        kind: LineKind::Context,
                        old: Some(2),
                        new: Some(2),
                        text: "keep".to_string(),
                    },
                ],
            }],
        }];
        // selecting the trailing context row leaves both the removed and the added row
        // unselected.
        let mut view = commit_view(diff, 4, 0);
        let theme = Theme::default();
        let buf = render_to_buffer(&mut view, Rect::new(0, 0, 40, 10));

        let removed_sign = buf.cell((2, 3)).expect("cell exists");
        assert_eq!(removed_sign.symbol(), "-");
        assert_eq!(removed_sign.fg, theme.red);
        assert_eq!(
            buf.cell((39, 3)).expect("cell exists").bg,
            theme.diff_removed_bg
        );

        let added_sign = buf.cell((2, 4)).expect("cell exists");
        assert_eq!(added_sign.symbol(), "+");
        assert_eq!(added_sign.fg, theme.green);
        assert_eq!(
            buf.cell((39, 4)).expect("cell exists").bg,
            theme.diff_added_bg
        );
    }

    #[test]
    fn highlight_git_log_commit_selected_added_row_has_no_diff_tint_in_any_cell() {
        let diff = vec![FileDiff {
            old_path: Some("f".to_string()),
            new_path: Some("f".to_string()),
            header: vec![],
            binary: false,
            hunks: vec![Hunk {
                header: "@@ -1,2 +1,2 @@".to_string(),
                lines: vec![
                    DiffLine {
                        kind: LineKind::Removed,
                        old: Some(1),
                        new: None,
                        text: "old".to_string(),
                    },
                    DiffLine {
                        kind: LineKind::Added,
                        old: None,
                        new: Some(1),
                        text: "new".to_string(),
                    },
                ],
            }],
        }];
        let mut view = commit_view(diff, 3, 0);
        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let buf = render_to_buffer(&mut view, area);

        for x in 0..area.width {
            let cell = buf.cell((x, 4)).expect("cell exists");
            assert_ne!(cell.bg, theme.diff_added_bg, "selected row is never tinted");
            assert_ne!(
                cell.bg, theme.diff_removed_bg,
                "selected row is never tinted"
            );
        }
        let selected_first = buf.cell((0, 4)).expect("cell exists");
        assert_eq!(selected_first.fg, theme.bg);
        assert_eq!(selected_first.bg, theme.blue);
        assert!(selected_first.modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn highlight_git_log_unselected_row_is_syntax_coloured_through_the_real_load_diff_handler() {
        let mut view = commit_view(vec![], 0, 0);
        let raw_diff = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,1 +1,1 @@\n",
            "-old\n",
            "+fn main() {}\n",
        );
        view.apply_commit_diff(raw_diff).expect("valid diff");
        settle();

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
    }

    #[test]
    fn highlight_git_log_commit_viewport_starting_inside_header_lines_still_renders() {
        let diff = vec![FileDiff {
            old_path: Some("f".to_string()),
            new_path: Some("f".to_string()),
            header: vec![],
            binary: false,
            hunks: vec![Hunk {
                header: "@@ -1,1 +1,1 @@".to_string(),
                lines: vec![DiffLine {
                    kind: LineKind::Added,
                    old: None,
                    new: Some(1),
                    text: "added-content".to_string(),
                }],
            }],
        }];
        let mut view = commit_view(diff, 2, 1);
        view.load_error = Some("git show failed: boom".to_string());
        let buf = render_to_buffer(&mut view, Rect::new(0, 0, 40, 4));

        let screen: String = (0..4u16)
            .map(|y| {
                (0..40u16)
                    .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !screen.contains("commit deadbeef"),
            "the first header line must have scrolled out:\n{screen}"
        );
        assert!(
            screen.contains("boom"),
            "the remaining header line must still show:\n{screen}"
        );
        assert!(
            screen.contains("added-content"),
            "diff rows stay visible too:\n{screen}"
        );
    }

    #[test]
    fn highlight_git_log_commit_diff_over_65535_rows_still_shows_selected_row() {
        let total = 65_537usize;
        let lines = (0..total)
            .map(|i| DiffLine {
                kind: LineKind::Context,
                old: Some(i as u32),
                new: Some(i as u32),
                text: format!("line-{i}"),
            })
            .collect();
        let diff = vec![FileDiff {
            old_path: Some("f".to_string()),
            new_path: Some("f".to_string()),
            header: vec![],
            binary: false,
            hunks: vec![Hunk {
                header: "@@ big @@".to_string(),
                lines,
            }],
        }];
        let mut view = super::GitLogView {
            project: ProjectId::from("p-1"),
            mode: Mode::Log,
            title: "Commit".to_string(),
            selected: usize::MAX,
            viewport: 0,
            commits: vec![],
            branches: vec![],
            worktrees: vec![],
            commit_highlight: super::DiffHighlight::default(),
            commit_diff: diff,
            commit_oid: Some("deadbeef".to_string()),
            load_error: None,
            pending: BTreeMap::new(),
            pending_term: BTreeMap::new(),
        };

        let theme = Theme::default();
        let overview = Overview::default();
        let cx = RenderCx {
            theme: &theme,
            focused: true,
            overview: &overview,
            now: 0,
        };
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        let bottom_row: String = (0..area.width)
            .filter_map(|x| {
                buf.cell((x, area.y + area.height - 1))
                    .map(|c| c.symbol().to_string())
            })
            .collect();
        assert!(
            bottom_row.contains(&format!("line-{}", total - 1)),
            "bottom row was: {bottom_row}"
        );
    }
}
