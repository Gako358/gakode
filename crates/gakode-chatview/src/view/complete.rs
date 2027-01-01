//! TAB completion and built-in slash commands in the chat prompt.

use gakode_tui::{CompletionItem, CompletionList};

use crate::completion::{self, Kind, Target};
use crate::slash::{self, Arg};

use super::*;

pub(super) struct Completion {
    target: Target,
    files: Vec<String>,
    all_files: bool,
    list: CompletionList,
}

pub(super) struct PendingFiles {
    pub(super) tag: u64,
    text: String,
    cursor: Pos,
    first: bool,
}

impl ChatView {
    /// First thing in `handle_prompt_key`. `None` means "not handled", so the caller falls
    /// through to its own ctrl block and to `TextBuffer::handle` (which inserts a literal tab
    /// when nothing here applies).
    pub(super) fn completion_key(&mut self, key: &Key, cx: &mut Cx) -> Option<Handled> {
        // Any key cancels an in-flight request; `first` tells whether it was the very first
        // one for this session (no list shown yet) or a refinement of an already-open list.
        let refining = matches!(self.pending_files.take(), Some(pending) if !pending.first);

        if self.prompt.buffer.mode() != VimMode::Insert {
            self.close_completion();
            return None;
        }

        if self.completion.is_none() && !refining {
            if matches!(key.code, KeyCode::Tab) && no_mods(&key.mods) {
                return if self.start_completion(cx) {
                    Some(Handled::Yes)
                } else {
                    None
                };
            }
            return None;
        }

        if self.completion.is_some() {
            if no_mods(&key.mods) {
                match key.code {
                    KeyCode::Tab | KeyCode::Enter => {
                        self.accept(cx);
                        return Some(Handled::Yes);
                    }
                    KeyCode::Down => {
                        self.move_completion_selection(true);
                        return Some(Handled::Yes);
                    }
                    KeyCode::Up => {
                        self.move_completion_selection(false);
                        return Some(Handled::Yes);
                    }
                    KeyCode::Esc => {
                        self.close_completion();
                        return Some(Handled::Yes);
                    }
                    _ => {}
                }
            } else if ctrl_only(&key.mods) {
                match key.code {
                    KeyCode::Char('n') => {
                        self.move_completion_selection(true);
                        return Some(Handled::Yes);
                    }
                    KeyCode::Char('p') => {
                        self.move_completion_selection(false);
                        return Some(Handled::Yes);
                    }
                    _ => {}
                }
            }
        }

        let is_typing = (matches!(key.code, KeyCode::Char(_)) && no_ctrl_alt_logo(&key.mods))
            || (matches!(key.code, KeyCode::Backspace) && no_mods(&key.mods));
        if is_typing {
            let handled = match self.prompt.buffer.handle(*key, self.prompt_rows) {
                VimEvent::Unhandled { .. } => Handled::No,
                _ => Handled::Yes,
            };
            self.refine(cx);
            return Some(handled);
        }

        if matches!(key.code, KeyCode::Tab) && no_mods(&key.mods) && self.completion.is_none() {
            return if self.start_completion(cx) {
                Some(Handled::Yes)
            } else {
                None
            };
        }

        self.close_completion();
        None
    }

    fn move_completion_selection(&mut self, down: bool) {
        if let Some(completion) = self.completion.as_mut() {
            completion.list.move_selection(down);
        }
    }

    /// `target() == None` means there is nothing to complete at the cursor (TAB is a literal
    /// tab); everything else is either offered right away or, for a path, first requested.
    fn start_completion(&mut self, cx: &mut Cx) -> bool {
        let Some(target) = completion::target(
            self.prompt.buffer.lines(),
            self.prompt.buffer.cursor(),
            cx.catalog(),
        ) else {
            return false;
        };
        if target.kind == Kind::Path {
            self.request_files(&target, cx, true);
        } else {
            let items = completion::items(&target, cx.catalog(), &[]);
            self.offer(target, Vec::new(), true, items, true, cx);
        }
        true
    }

    fn request_files(&mut self, target: &Target, cx: &mut Cx, first: bool) {
        let Some(project) = self.project.clone() else {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "no project for this chat".into(),
            });
            return;
        };
        let tag = cx.request(completion::files_request(project, &target.word));
        self.pending_files = Some(PendingFiles {
            tag,
            text: self.prompt.buffer.text(),
            cursor: self.prompt.buffer.cursor(),
            first,
        });
    }

    /// Called after the buffer handles a typing or backspace key while a list is open or a
    /// refinement request is in flight; recomputes the target fresh each time.
    fn refine(&mut self, cx: &mut Cx) {
        let previous_kind = self.completion.as_ref().map(|c| c.target.kind);
        let target = completion::target(
            self.prompt.buffer.lines(),
            self.prompt.buffer.cursor(),
            cx.catalog(),
        );
        let Some(target) = target.filter(|t| previous_kind.is_none_or(|kind| kind == t.kind))
        else {
            self.completion = None;
            return;
        };
        if target.kind == Kind::Path {
            let (files, all_files) = self
                .completion
                .as_ref()
                .map(|c| (c.files.clone(), c.all_files))
                .unwrap_or_default();
            if !all_files {
                self.request_files(&target, cx, false);
            }
            let items = completion::items(&target, cx.catalog(), &files);
            self.offer(target, files, all_files, items, false, cx);
        } else {
            let items = completion::items(&target, cx.catalog(), &[]);
            self.offer(target, Vec::new(), true, items, false, cx);
        }
    }

    /// `first` is only set for the very first offer of a session: a single match auto-inserts
    /// then, and an empty result shows a notice then, but not on every later keystroke.
    fn offer(
        &mut self,
        target: Target,
        files: Vec<String>,
        all_files: bool,
        items: Vec<CompletionItem>,
        first: bool,
        cx: &mut Cx,
    ) {
        if first && items.len() == 1 {
            let insert = items.into_iter().next().expect("checked len == 1").insert;
            self.prompt
                .buffer
                .replace_before_cursor(target.replace, &insert);
            self.completion = None;
            return;
        }
        let Some(list) = CompletionList::new(items) else {
            self.completion = None;
            if first {
                cx.act(Action::Notice {
                    level: NoticeLevel::Info,
                    text: "No completions".into(),
                });
            }
            return;
        };
        self.completion = Some(Completion {
            target,
            files,
            all_files,
            list,
        });
    }

    fn accept(&mut self, cx: &mut Cx) {
        let Some(completion) = self.completion.take() else {
            return;
        };
        let target = completion::target(
            self.prompt.buffer.lines(),
            self.prompt.buffer.cursor(),
            cx.catalog(),
        );
        if target.as_ref() == Some(&completion.target) {
            self.prompt.buffer.replace_before_cursor(
                completion.target.replace,
                &completion.list.selected().insert,
            );
        }
    }

    pub(super) fn files_response(&mut self, result: &ClientResult, cx: &mut Cx) {
        let Some(pending) = self.pending_files.take() else {
            return;
        };
        if !self.editing
            || self.prompt.buffer.mode() != VimMode::Insert
            || self.prompt.buffer.text() != pending.text
            || self.prompt.buffer.cursor() != pending.cursor
        {
            return;
        }
        let output = match result {
            ClientResult::Ok {
                value: ClientResponse::Exec { output },
            } => output,
            ClientResult::Err { error } => {
                cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: error.to_string(),
                });
                return;
            }
            ClientResult::Ok { .. } => {
                cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: "could not list files".into(),
                });
                return;
            }
        };
        if output.stdout.trim().is_empty() && !output.stderr.trim().is_empty() {
            let line = output
                .stderr
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or_default();
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: gakode_core::sanitize(line).to_string(),
            });
            return;
        }
        let (files, all_files) = completion::parse_files(output);
        let Some(target) = completion::target(
            self.prompt.buffer.lines(),
            self.prompt.buffer.cursor(),
            cx.catalog(),
        ) else {
            return;
        };
        let items = completion::items(&target, cx.catalog(), &files);
        self.offer(target, files, all_files, items, pending.first, cx);
    }

    pub(super) fn close_completion(&mut self) {
        self.completion = None;
        self.pending_files = None;
    }

    pub(super) fn render_completion(&self, above: Rect, buf: &mut Buffer, theme: &Theme) {
        if let Some(completion) = &self.completion {
            completion.list.render(above, buf, theme);
        }
    }

    /// Top of `send_prompt`. Returns `true` when `text` was a built-in (possibly a warning
    /// kept the draft), so the caller must not also try to send it.
    pub(super) fn run_builtin(&mut self, cx: &mut Cx) -> bool {
        let text = self.prompt.buffer.text();
        let Some((builtin, rest)) = slash::parse(text.trim(), cx.catalog()) else {
            return false;
        };
        let arg = rest.trim();
        if matches!(builtin.arg, Arg::None) && !arg.is_empty() {
            self.warn_builtin(cx, format!("/{} takes no argument", builtin.name));
            return true;
        }
        if arg.contains('\n') {
            self.warn_builtin(cx, format!("/{} takes one line", builtin.name));
            return true;
        }
        if arg.is_empty() {
            self.clear_draft();
            self.run_command_or_global(builtin.command, cx);
            return true;
        }
        match builtin.command {
            "chat.agent" => self.run_builtin_agent(arg, cx),
            "chat.profile" => self.run_builtin_profile(arg, cx),
            "chat.rename" => self.run_builtin_rename(arg, cx),
            "chat.add-file" => self.run_builtin_add_file(arg, cx),
            "chat.attach-image" => self.run_builtin_attach_image(arg, cx),
            _ => {}
        }
        true
    }

    fn clear_draft(&mut self) {
        self.prompt.buffer.set_text("");
    }

    fn warn_builtin(&self, cx: &mut Cx, text: String) {
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text,
        });
    }

    fn run_command_or_global(&mut self, id: &str, cx: &mut Cx) {
        if self.command(id, cx) == Handled::No {
            cx.act(Action::Command { id: id.to_string() });
        }
    }

    fn run_builtin_agent(&mut self, arg: &str, cx: &mut Cx) {
        let known = cx
            .catalog()
            .agents
            .iter()
            .any(|a| a.mode == AgentMode::Primary && a.name == arg);
        if !known {
            self.warn_builtin(cx, format!("unknown agent: {arg}"));
            return;
        }
        self.clear_draft();
        cx.act(Action::Request {
            req: ClientRequest::ChatUpdate {
                chat: self.chat.clone(),
                change: ChatChange::Agent {
                    agent: arg.to_string(),
                },
            },
            then: Then::Nothing,
        });
    }

    fn run_builtin_profile(&mut self, arg: &str, cx: &mut Cx) {
        let known = cx.catalog().profiles.iter().any(|p| p.as_str() == arg);
        if !known {
            self.warn_builtin(cx, format!("unknown profile: {arg}"));
            return;
        }
        self.clear_draft();
        self.set_profile(arg.to_string(), cx);
    }

    fn run_builtin_rename(&mut self, arg: &str, cx: &mut Cx) {
        self.clear_draft();
        cx.act(Action::Request {
            req: ClientRequest::ChatUpdate {
                chat: self.chat.clone(),
                change: ChatChange::Title {
                    title: arg.to_string(),
                },
            },
            then: Then::Nothing,
        });
    }

    fn run_builtin_add_file(&mut self, arg: &str, cx: &mut Cx) {
        if self.project.is_none() {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "no project for this chat".into(),
            });
            return;
        }
        self.clear_draft();
        self.request_add_file(cx, arg.to_string());
    }

    fn run_builtin_attach_image(&mut self, arg: &str, cx: &mut Cx) {
        if self.image_slot_occupied() {
            Self::remove_first_notice(cx);
            return;
        }
        self.clear_draft();
        let path = self.project_root(cx).join(arg);
        self.request_attach_image_path(cx, path.to_string_lossy().into_owned());
    }
}
