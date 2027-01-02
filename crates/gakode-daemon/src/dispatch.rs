use crate::shared::Shared;
use gakode_contracts::{
    ChatState, ClientRequest, ClientResponse, ClientResult, NoticeLevel, ServiceError, ToolCall,
    WorkerError, WorkerRequest, WorkerResponse,
};
use gakode_core::{CallId, ChatId, ProjectId, TermId};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const CHAT_HISTORY_PAGE: usize = 100;
const EXEC_TIMEOUT_MS: u64 = 60_000;

pub(crate) fn to_result(result: Result<ClientResponse, ServiceError>) -> ClientResult {
    match result {
        Ok(value) => ClientResult::Ok { value },
        Err(error) => ClientResult::Err { error },
    }
}

fn worker_err(err: WorkerError) -> ServiceError {
    match err {
        WorkerError::Cancelled => ServiceError::Failed {
            message: "cancelled".to_string(),
        },
        WorkerError::Timeout => ServiceError::Failed {
            message: "timed out".to_string(),
        },
        WorkerError::Crashed { message } => ServiceError::Failed { message },
        WorkerError::Invalid { message } => ServiceError::Invalid { message },
    }
}

pub(crate) fn is_running(state: &ChatState) -> bool {
    !matches!(
        state,
        ChatState::Idle | ChatState::Failed { .. } | ChatState::Interrupted
    )
}

/// Cancels every chat of `project` (sub-agents included), closes every one
/// of its terminals, then closes the project itself. `NotFound` for a
/// single chat or terminal is ignored; any other error there does not skip
/// the project close, but is returned in its place once that close
/// succeeds.
async fn close_project(
    shared: &Arc<Shared>,
    project: &ProjectId,
) -> Result<ClientResponse, ServiceError> {
    let chats: Vec<(ChatId, bool)> = {
        let rx = shared.parts.chats.watch();
        rx.borrow()
            .iter()
            .filter(|c| &c.project == project)
            .map(|c| (c.id.clone(), is_running(&c.state)))
            .collect()
    };
    let terminals: Vec<TermId> = {
        let rx = shared.parts.terminals.watch_list();
        rx.borrow()
            .iter()
            .filter(|t| t.project.as_ref() == Some(project))
            .map(|t| t.id.clone())
            .collect()
    };

    {
        let mut quiet = shared.quiet_chats.lock().unwrap();
        for (id, running) in &chats {
            if *running {
                quiet.insert(id.clone());
            }
        }
    }

    let mut first_error = None;
    for (id, _) in &chats {
        if let Err(err) = shared.parts.chats.cancel(id).await
            && !matches!(err, ServiceError::NotFound)
            && first_error.is_none()
        {
            first_error = Some(err);
        }
    }
    for term in &terminals {
        if let Err(err) = shared.parts.terminals.close(term).await
            && !matches!(err, ServiceError::NotFound)
            && first_error.is_none()
        {
            first_error = Some(err);
        }
        shared.forget_term(term);
    }

    match shared.parts.projects.close(project).await {
        Ok(()) => match first_error {
            Some(err) => Err(err),
            None => Ok(ClientResponse::Done),
        },
        Err(err) => Err(err),
    }
}

/// Handles every `ClientRequest` except the watch/unwatch/focus variants, which the
/// session loop manages directly because they own long-lived subscription tasks.
pub(crate) async fn dispatch(
    shared: &Arc<Shared>,
    client_id: u64,
    req: ClientRequest,
) -> Result<ClientResponse, ServiceError> {
    match req {
        ClientRequest::Status => Ok(status(shared)),
        ClientRequest::Reload => {
            reload(shared).await;
            Ok(ClientResponse::Done)
        }
        ClientRequest::Shutdown { force } => shutdown(shared, force),
        ClientRequest::Catalog => Ok(ClientResponse::Catalog {
            catalog: shared.parts.settings.current().catalog(),
        }),
        ClientRequest::ProjectOpen { root, mode } => shared
            .parts
            .projects
            .open(root, mode)
            .await
            .map(|id| ClientResponse::Project { id }),
        ClientRequest::ProjectClose { project } => close_project(shared, &project).await,
        ClientRequest::ProjectRestart { project } => shared
            .parts
            .projects
            .restart(&project)
            .await
            .map(|_| ClientResponse::Done),
        ClientRequest::ProjectForget { project } => shared
            .parts
            .projects
            .forget(&project)
            .await
            .map(|_| ClientResponse::Done),
        ClientRequest::ProjectDiscover => shared
            .parts
            .projects
            .discover()
            .await
            .map(|paths| ClientResponse::Paths { paths }),
        ClientRequest::ProjectExec {
            project,
            argv,
            stdin,
        } => {
            let max_bytes = shared
                .parts
                .settings
                .current()
                .config
                .limits
                .tool_output_bytes as usize;
            let req = WorkerRequest::Exec {
                argv,
                stdin,
                timeout_ms: EXEC_TIMEOUT_MS,
                max_bytes,
            };
            match shared
                .parts
                .projects
                .worker(&project, req, None, CancellationToken::new())
                .await
            {
                Ok(WorkerResponse::Exec { output }) => Ok(ClientResponse::Exec { output }),
                Ok(_) => Err(ServiceError::Failed {
                    message: "unexpected worker response".to_string(),
                }),
                Err(err) => Err(worker_err(err)),
            }
        }
        ClientRequest::ProjectTool {
            project,
            tool,
            args,
        } => {
            let call = ToolCall {
                id: CallId::new(),
                provider_id: String::new(),
                name: tool,
                args,
            };
            let req = WorkerRequest::Tool {
                chat: ChatId::from("c-user"),
                call,
                confine: false,
            };
            match shared
                .parts
                .projects
                .worker(&project, req, None, CancellationToken::new())
                .await
            {
                Ok(WorkerResponse::Tool { result }) => Ok(ClientResponse::Tool { result }),
                Ok(_) => Err(ServiceError::Failed {
                    message: "unexpected worker response".to_string(),
                }),
                Err(err) => Err(worker_err(err)),
            }
        }
        ClientRequest::ChatCreate { new } => shared
            .parts
            .chats
            .create(new)
            .await
            .map(|id| ClientResponse::Chat { id }),
        ClientRequest::ChatHistory { chat, before } => shared
            .parts
            .chats
            .history(&chat, before, CHAT_HISTORY_PAGE)
            .await
            .map(|records| ClientResponse::Records { records }),
        ClientRequest::ChatSend { chat, input } => {
            shared.quiet_chats.lock().unwrap().remove(&chat);
            shared
                .parts
                .chats
                .send(&chat, input)
                .await
                .map(|_| ClientResponse::Done)
        }
        ClientRequest::ChatCancel { chat } => shared
            .parts
            .chats
            .stop(&chat)
            .await
            .map(|_| ClientResponse::Done),
        ClientRequest::ChatTakeQueued { chat, id } => shared
            .parts
            .chats
            .take_queued(&chat, id)
            .await
            .map(|parts| ClientResponse::Parts { parts }),
        ClientRequest::ChatUpdate { chat, change } => shared
            .parts
            .chats
            .update(&chat, change)
            .await
            .map(|_| ClientResponse::Done),
        ClientRequest::ChatCompact { chat } => shared
            .parts
            .chats
            .compact(&chat)
            .await
            .map(|_| ClientResponse::Done),
        ClientRequest::ChatDelete { chat } => shared
            .parts
            .chats
            .delete(&chat)
            .await
            .map(|_| ClientResponse::Done),
        ClientRequest::Decide { id, decision } => {
            let outcome = shared.parts.attention.decide(&id, decision).await;
            Ok(ClientResponse::Decided { outcome })
        }
        ClientRequest::TermOpen { open } => {
            let env = shared.env.lock().unwrap().clone();
            shared
                .parts
                .terminals
                .open(open, env)
                .await
                .map(|id| ClientResponse::Term { id })
        }
        ClientRequest::TermInput { term, event } => {
            shared
                .term_last_input
                .lock()
                .unwrap()
                .insert(term.clone(), client_id);
            // The size follows the client that last sent input: becoming the
            // leader applies its last known size, if any (Required behaviour,
            // "Several clients, one terminal").
            if let Some((cols, rows)) = shared.term_size.lock().unwrap().input(&term, client_id) {
                let _ = shared.parts.terminals.resize(&term, cols, rows);
            }
            shared
                .parts
                .terminals
                .input(&term, event)
                .await
                .map(|_| ClientResponse::Done)
        }
        ClientRequest::TermResize { term, cols, rows } => {
            // Always remembered; only applied when this client currently leads.
            match shared
                .term_size
                .lock()
                .unwrap()
                .resize(&term, client_id, cols, rows)
            {
                Some((cols, rows)) => shared
                    .parts
                    .terminals
                    .resize(&term, cols, rows)
                    .map(|_| ClientResponse::Done),
                None => Ok(ClientResponse::Done),
            }
        }
        ClientRequest::TermScrollback { term, from, count } => shared
            .parts
            .terminals
            .scrollback(&term, from, count)
            .map(|rows| ClientResponse::Rows { rows }),
        ClientRequest::TermRename { term, title } => shared
            .parts
            .terminals
            .rename(&term, title)
            .map(|_| ClientResponse::Done),
        ClientRequest::TermClose { term } => {
            let result = shared
                .parts
                .terminals
                .close(&term)
                .await
                .map(|_| ClientResponse::Done);
            shared.forget_term(&term);
            result
        }
        ClientRequest::WatchOverview
        | ClientRequest::ChatWatch { .. }
        | ClientRequest::ChatUnwatch { .. }
        | ClientRequest::TermWatch { .. }
        | ClientRequest::TermUnwatch { .. }
        | ClientRequest::Focus { .. } => unreachable!("handled by the session loop"),
    }
}

fn status(shared: &Arc<Shared>) -> ClientResponse {
    let overview = shared.overview_rx.borrow();
    let running_turns = overview
        .chats
        .iter()
        .filter(|c| is_running(&c.state))
        .count() as u32;
    ClientResponse::Status {
        build: crate::session::BUILD.to_string(),
        running_turns,
        terminals: overview.terminals.len() as u32,
        clients: shared.clients.lock().unwrap().len() as u32,
    }
}

async fn reload(shared: &Arc<Shared>) {
    if let Err(message) = shared.parts.settings.reload() {
        crate::session::notify_all(
            shared,
            NoticeLevel::Warn,
            &format!("reload failed: {message}"),
        );
    } else {
        shared.parts.models.refresh();
    }
}

fn shutdown(shared: &Arc<Shared>, force: bool) -> Result<ClientResponse, ServiceError> {
    let busy = shared
        .overview_rx
        .borrow()
        .chats
        .iter()
        .any(|c| is_running(&c.state));
    if busy && !force {
        return Err(ServiceError::Busy);
    }
    shared.shutdown.cancel();
    Ok(ClientResponse::Done)
}
