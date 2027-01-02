mod attention;
mod decision;
mod hooks;
mod own_tools;
mod remember;

use async_trait::async_trait;
use attention::{AttentionState, Resolution};
use decision::Decided;
use gakode_contracts::{
    AgentDef, Attention, AttentionBody, AttentionItem, ChatKind, Chats, DecideOutcome, Decision,
    HookOutcome, LiveEvent, Phase, Projects, QuestionOption, ServiceError, Settings, ToolCall,
    ToolCtx, ToolDisplay, ToolGateway, ToolProgress, ToolResult, ToolSpec, WorkerError,
    WorkerRequest, WorkerResponse, tool_label,
};
use gakode_core::config::{ApprovalMode, HookKind};
use gakode_core::{AttentionId, ChatId, ProjectId};
use remember::RememberedStore;
use serde_json::Value;
use std::sync::{Arc, RwLock, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub struct Gateway {
    projects: Arc<dyn Projects>,
    chats: RwLock<Option<Weak<dyn Chats>>>,
    attention: AttentionState,
    remembered: RememberedStore,
}

enum ApprovalOutcome {
    Allow { confine: bool },
    AllowAndRemember,
    Deny(Option<String>),
    Cancelled,
}

impl Gateway {
    pub fn new(projects: Arc<dyn Projects>) -> Arc<Self> {
        Arc::new(Self {
            projects,
            chats: RwLock::new(None),
            attention: AttentionState::new(),
            remembered: RememberedStore::new(),
        })
    }

    pub fn set_chats(&self, chats: Weak<dyn Chats>) {
        *self.chats.write().unwrap() = Some(chats);
    }

    fn chats(&self) -> Option<Arc<dyn Chats>> {
        self.chats.read().unwrap().as_ref().and_then(Weak::upgrade)
    }

    fn auto_edit_confine(&self, ctx: &ToolCtx, call: &ToolCall) -> bool {
        decision::is_edit_tool(&call.name)
            && self
                .chats()
                .is_some_and(|chats| chats.auto_edit(&ctx.root_chat))
            && gakode_policy::inside(&ctx.root, &call.args)
    }

    fn allow_all(&self, root_chat: &ChatId) -> bool {
        self.chats().is_some_and(|chats| chats.allow_all(root_chat))
    }

    async fn decide_call(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        agent: &AgentDef,
        cancel: &CancellationToken,
    ) -> Decided {
        if decision::is_disabled(agent, &call.name) {
            return Decided::Deny {
                reason: Some("tool disabled for this agent".into()),
            };
        }
        let rule = match gakode_policy::Approvals::new(&ctx.settings.config.approval) {
            Ok(a) => a.rule(&call.name, &call.args),
            Err(e) => {
                return Decided::Deny {
                    reason: Some(format!("approval config error: {e:?}")),
                };
            }
        };
        if matches!(rule, gakode_policy::Rule::Deny) {
            return Decided::Deny { reason: None };
        }
        let pre = hooks::pre_input(ctx, call);
        match self
            .run_hook(&ctx.project, HookKind::PreToolCall, pre, cancel)
            .await
        {
            Some(outcome) => {
                self.emit_hook_messages(&ctx.chat, &outcome);
                if let Some(reason) = outcome.reject {
                    return Decided::Deny {
                        reason: Some(reason),
                    };
                }
                match outcome.approval {
                    Some(ApprovalMode::Deny) => return Decided::Deny { reason: None },
                    Some(ApprovalMode::Ask) => return Decided::Ask { reason: None },
                    Some(ApprovalMode::Allow) => return Decided::Run { confine: false },
                    None => {}
                }
            }
            None => self.emit_notice(
                &ctx.chat,
                format!("hook check unavailable for {}", call.name),
            ),
        }
        if self
            .remembered
            .contains(&ctx.root_chat, &call.name, &call.args)
        {
            return Decided::Run { confine: false };
        }
        if self.auto_edit_confine(ctx, call) {
            return Decided::Run { confine: true };
        }
        match rule {
            gakode_policy::Rule::Ask => return Decided::Ask { reason: None },
            gakode_policy::Rule::Allow => return Decided::Run { confine: false },
            _ => {}
        }
        if decision::default_allow_contains(&call.name) {
            return if gakode_policy::inside(&ctx.root, &call.args) {
                Decided::Run { confine: true }
            } else {
                Decided::Ask { reason: None }
            };
        }
        decision::by_default(&ctx.settings.config.approval.by_default)
    }

    async fn run_hook(
        &self,
        project: &ProjectId,
        kind: HookKind,
        input: gakode_contracts::HookInput,
        cancel: &CancellationToken,
    ) -> Option<gakode_contracts::HookOutcome> {
        match self
            .projects
            .worker(
                project,
                WorkerRequest::Hooks { kind, input },
                None,
                cancel.clone(),
            )
            .await
        {
            Ok(WorkerResponse::Hooks { outcome }) => Some(outcome),
            _ => None,
        }
    }

    fn emit_notice(&self, chat: &ChatId, text: String) {
        if let Some(chats) = self.chats() {
            chats.notice(chat, text);
        }
    }

    /// Both a hook's notices and its system messages are shown to the user the same way: there
    /// is no separate channel for either on the `Chats` trait.
    fn emit_hook_messages(&self, chat: &ChatId, outcome: &HookOutcome) {
        if let Some(chats) = self.chats() {
            for text in outcome.notices.iter().chain(outcome.system_messages.iter()) {
                chats.notice(chat, text.clone());
            }
        }
    }

    async fn fetch_preview(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        cancel: &CancellationToken,
    ) -> Option<ToolDisplay> {
        if !matches!(decision::bare_name(&call.name), "write_file" | "edit_file") {
            return None;
        }
        match self
            .projects
            .worker(
                &ctx.project,
                WorkerRequest::Preview { call: call.clone() },
                None,
                cancel.clone(),
            )
            .await
        {
            Ok(WorkerResponse::Preview { display }) => display,
            _ => None,
        }
    }

    async fn ask_approval(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        reason: Option<String>,
        preview: Option<ToolDisplay>,
        cancel: &CancellationToken,
    ) -> ApprovalOutcome {
        let id = AttentionId::new();
        let item = AttentionItem {
            id: id.clone(),
            project: ctx.project.clone(),
            chat: ctx.chat.clone(),
            root_chat: ctx.root_chat.clone(),
            agent: ctx.agent.clone(),
            call: call.id.clone(),
            at: now_ms(),
            body: AttentionBody::Approval {
                tool: call.name.clone(),
                args: call.args.clone(),
                preview,
                reason,
            },
        };
        let rx = self.attention.push(item, ctx.root.clone());
        // Allow-all may have been turned on after this call was checked but before it became
        // visible to `reevaluate`.
        if self.allow_all(&ctx.root_chat) {
            Attention::reevaluate(self, &ctx.root_chat);
        }
        tokio::select! {
            res = rx => match res {
                Ok(Resolution::AutoEdit) => ApprovalOutcome::Allow { confine: true },
                Ok(Resolution::Remembered | Resolution::Explicit(Decision::Allow)) => {
                    ApprovalOutcome::Allow { confine: false }
                }
                Ok(Resolution::Explicit(Decision::AllowAndRemember)) => ApprovalOutcome::AllowAndRemember,
                Ok(Resolution::Explicit(Decision::Deny { reason })) => ApprovalOutcome::Deny(reason),
                Ok(Resolution::Explicit(Decision::Answer { .. })) | Err(_) => ApprovalOutcome::Cancelled,
            },
            _ = cancel.cancelled() => {
                self.resolve_cancelled(&id);
                ApprovalOutcome::Cancelled
            }
        }
    }

    async fn ask_user(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        cancel: &CancellationToken,
    ) -> ToolResult {
        let Some(question) = call
            .args
            .get("question")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return ToolResult::error("missing question");
        };
        let options = call
            .args
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|o| {
                        let label = o.get("label")?.as_str()?.to_string();
                        let description = o
                            .get("description")
                            .and_then(Value::as_str)
                            .map(String::from);
                        Some(QuestionOption { label, description })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let allow_freeform = call
            .args
            .get("allowFreeform")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let multiple = call
            .args
            .get("multiple")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let id = AttentionId::new();
        let item = AttentionItem {
            id: id.clone(),
            project: ctx.project.clone(),
            chat: ctx.chat.clone(),
            root_chat: ctx.root_chat.clone(),
            agent: ctx.agent.clone(),
            call: call.id.clone(),
            at: now_ms(),
            body: AttentionBody::Question {
                question,
                options,
                allow_freeform,
                multiple,
            },
        };
        let rx = self.attention.push(item, ctx.root.clone());
        tokio::select! {
            res = rx => match res {
                Ok(Resolution::Explicit(Decision::Answer { text })) => ToolResult::text(text),
                Ok(Resolution::Explicit(Decision::Deny { reason })) => own_tools::denied(reason),
                _ => own_tools::cancelled(),
            },
            _ = cancel.cancelled() => {
                self.resolve_cancelled(&id);
                own_tools::cancelled()
            }
        }
    }

    fn resolve_cancelled(&self, id: &AttentionId) {
        if let Some((_, item)) = self.attention.take(id) {
            let tool = match &item.body {
                AttentionBody::Approval { tool, .. } => Some(tool.clone()),
                AttentionBody::Question { .. } => None,
            };
            if let Some(chats) = self.chats() {
                chats.attention_resolved(
                    &item.chat,
                    id.clone(),
                    tool,
                    Decision::Deny {
                        reason: Some("cancelled".into()),
                    },
                );
            }
        }
    }

    async fn execute(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        confine: bool,
        cancel: &CancellationToken,
    ) -> ToolResult {
        match decision::bare_name(&call.name) {
            "skill" => own_tools::skill(ctx, call),
            "spawn_agent" => own_tools::spawn_agent(ctx, call, self.chats(), cancel.clone()).await,
            "ask_user" => self.ask_user(ctx, call, cancel).await,
            "task" => own_tools::task(ctx, call, self.chats()).await,
            "compact_chat" => own_tools::compact_chat(ctx, call, self.chats()).await,
            _ => self.forward_to_worker(ctx, call, confine, cancel).await,
        }
    }

    async fn forward_to_worker(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        confine: bool,
        cancel: &CancellationToken,
    ) -> ToolResult {
        let req = WorkerRequest::Tool {
            chat: ctx.chat.clone(),
            call: call.clone(),
            confine,
        };
        let (tx, mut rx) = mpsc::channel::<ToolProgress>(32);
        let chats = self.chats();
        let chat = ctx.chat.clone();
        let call_id = call.id.clone();
        let progress_task = tokio::spawn(async move {
            while let Some(progress) = rx.recv().await {
                if let Some(chats) = &chats {
                    chats.publish(
                        &chat,
                        LiveEvent::ToolProgress {
                            call: call_id.clone(),
                            text: progress.text,
                        },
                    );
                }
            }
        });
        let outcome = self
            .projects
            .worker(&ctx.project, req, Some(tx), cancel.clone())
            .await;
        let _ = progress_task.await;
        match outcome {
            Ok(WorkerResponse::Tool { result }) => result,
            Ok(_) => ToolResult::error("unexpected worker response"),
            Err(e) => ToolResult::error(format!("worker error: {e:?}")),
        }
    }

    async fn run_post_hook(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        result: &ToolResult,
        cancel: &CancellationToken,
    ) {
        let input = hooks::post_input(ctx, call, result);
        if let Some(outcome) = self
            .run_hook(&ctx.project, HookKind::PostToolCall, input, cancel)
            .await
        {
            self.emit_hook_messages(&ctx.chat, &outcome);
        }
    }

    fn publish_tool_running(&self, ctx: &ToolCtx, call: &ToolCall) {
        if let Some(chats) = self.chats() {
            chats.publish(
                &ctx.chat,
                LiveEvent::ToolRunning {
                    call: call.id.clone(),
                    name: call.name.clone(),
                    detail: tool_label(call, Phase::Calling),
                },
            );
        }
    }

    fn publish_tool_done(
        &self,
        ctx: &ToolCtx,
        call: &ToolCall,
        result: &ToolResult,
        duration_ms: u64,
    ) {
        if let Some(chats) = self.chats() {
            chats.publish(
                &ctx.chat,
                LiveEvent::ToolDone {
                    call: call.id.clone(),
                    status: result.status,
                    duration_ms,
                },
            );
        }
    }
}

#[async_trait]
impl ToolGateway for Gateway {
    async fn call(&self, ctx: &ToolCtx, call: ToolCall, cancel: CancellationToken) -> ToolResult {
        if let Some(raw) = call.args.get("_invalid").and_then(Value::as_str) {
            return ToolResult::error(format!("invalid arguments: {raw}"));
        }
        let Some(agent) = ctx.settings.assets.agents.get(&ctx.agent) else {
            return ToolResult::error(format!("unknown agent: {}", ctx.agent));
        };
        let confine = match self.decide_call(ctx, &call, agent, &cancel).await {
            Decided::Deny { reason } => return own_tools::denied(reason),
            Decided::Run { confine } => confine,
            Decided::Ask { .. } if self.allow_all(&ctx.root_chat) => false,
            Decided::Ask { reason } => {
                let preview = self.fetch_preview(ctx, &call, &cancel).await;
                match self
                    .ask_approval(ctx, &call, reason, preview, &cancel)
                    .await
                {
                    ApprovalOutcome::Allow { confine } => confine,
                    ApprovalOutcome::AllowAndRemember => {
                        self.remembered
                            .remember(&ctx.root_chat, &call.name, &call.args);
                        Attention::reevaluate(self, &ctx.root_chat);
                        false
                    }
                    ApprovalOutcome::Deny(reason) => return own_tools::denied(reason),
                    ApprovalOutcome::Cancelled => return own_tools::cancelled(),
                }
            }
        };
        self.publish_tool_running(ctx, &call);
        let started = Instant::now();
        let result = self.execute(ctx, &call, confine, &cancel).await;
        let duration_ms = started.elapsed().as_millis() as u64;
        self.run_post_hook(ctx, &call, &result, &cancel).await;
        self.publish_tool_done(ctx, &call, &result, duration_ms);
        result
    }

    async fn tools(
        &self,
        project: &ProjectId,
        settings: &Settings,
        agent: &AgentDef,
        kind: ChatKind,
    ) -> Result<Arc<[ToolSpec]>, ServiceError> {
        let ready = self
            .projects
            .ready(project)
            .await
            .map_err(worker_err_to_service)?;
        let mut specs = ready.tools;
        specs.extend(own_tools::specs(settings, agent));
        specs.retain(|s| !decision::is_disabled(agent, &s.name));
        if matches!(kind, ChatKind::Sub) {
            specs.retain(|s| s.name.as_str() != "gakode__spawn_agent");
        }
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(specs.into())
    }
}

#[async_trait]
impl Attention for Gateway {
    fn watch(&self) -> tokio::sync::watch::Receiver<Vec<AttentionItem>> {
        self.attention.watch()
    }

    async fn decide(&self, id: &AttentionId, d: Decision) -> DecideOutcome {
        match self.attention.take(id) {
            Some((tx, item)) => {
                let tool = match &item.body {
                    AttentionBody::Approval { tool, .. } => Some(tool.clone()),
                    AttentionBody::Question { .. } => None,
                };
                if let Some(chats) = self.chats() {
                    chats.attention_resolved(&item.chat, id.clone(), tool, clone_decision(&d));
                }
                let _ = tx.send(Resolution::Explicit(d));
                DecideOutcome::Applied
            }
            None => DecideOutcome::AlreadyResolved,
        }
    }

    fn reevaluate(&self, root_chat: &ChatId) {
        let Some(chats) = self.chats() else { return };
        let auto_edit = chats.auto_edit(root_chat);
        let allow_all = chats.allow_all(root_chat);
        let matching: Vec<_> = self
            .attention
            .snapshot()
            .into_iter()
            .filter(|item| &item.root_chat == root_chat)
            .filter_map(|item| {
                let AttentionBody::Approval { tool, args, .. } = &item.body else {
                    return None;
                };
                if allow_all {
                    return Some((item.id, Resolution::Explicit(Decision::Allow)));
                }
                if self.remembered.contains(root_chat, tool, args) {
                    return Some((item.id, Resolution::Remembered));
                }
                let root = self.attention.root_of(&item.id)?;
                (auto_edit && decision::is_edit_tool(tool) && gakode_policy::inside(&root, args))
                    .then_some((item.id, Resolution::AutoEdit))
            })
            .collect();
        for (id, resolution) in matching {
            if let Some((tx, item)) = self.attention.take(&id) {
                let tool = match &item.body {
                    AttentionBody::Approval { tool, .. } => Some(tool.clone()),
                    AttentionBody::Question { .. } => None,
                };
                chats.attention_resolved(&item.chat, id, tool, Decision::Allow);
                let _ = tx.send(resolution);
            }
        }
    }
}

fn clone_decision(d: &Decision) -> Decision {
    match d {
        Decision::Allow => Decision::Allow,
        Decision::AllowAndRemember => Decision::AllowAndRemember,
        Decision::Deny { reason } => Decision::Deny {
            reason: reason.clone(),
        },
        Decision::Answer { text } => Decision::Answer { text: text.clone() },
    }
}

fn worker_err_to_service(e: WorkerError) -> ServiceError {
    match e {
        WorkerError::Invalid { message } => ServiceError::Invalid { message },
        WorkerError::Crashed { message } => ServiceError::Failed { message },
        WorkerError::Timeout => ServiceError::Failed {
            message: "worker timeout".into(),
        },
        WorkerError::Cancelled => ServiceError::Failed {
            message: "cancelled".into(),
        },
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
