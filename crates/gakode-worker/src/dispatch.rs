use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use gakode_contracts::{
    FromWorker, HookInput, ToolSpec, WorkerError, WorkerRequest, WorkerResponse,
};
use gakode_core::config::HookKind;
use gakode_exec::{Exec, Hooks};
use gakode_tools::Tools;

use crate::context::read_context;
use crate::mcp::{CallEvent, McpPool};

pub struct Worker {
    tools: Tools,
    exec: Exec,
    hooks: Hooks,
    mcp: McpPool,
    root: PathBuf,
    calls: Mutex<HashMap<u64, CancellationToken>>,
}

impl Worker {
    pub fn new(tools: Tools, exec: Exec, hooks: Hooks, mcp: McpPool, root: PathBuf) -> Self {
        Self {
            tools,
            exec,
            hooks,
            mcp,
            root,
            calls: Mutex::new(HashMap::new()),
        }
    }

    pub async fn catalog(&self) -> Vec<ToolSpec> {
        let mut tools = self.tools.specs();
        tools.extend(self.exec.specs());
        tools.extend(self.mcp.all_tools().await);
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        tools
    }

    pub async fn register_call(&self, id: u64) -> CancellationToken {
        let cancel = CancellationToken::new();
        self.calls.lock().await.insert(id, cancel.clone());
        cancel
    }

    pub async fn end_call(&self, id: u64) {
        self.calls.lock().await.remove(&id);
    }

    pub async fn cancel_call(&self, id: u64) {
        if let Some(token) = self.calls.lock().await.get(&id) {
            token.cancel();
        }
    }

    pub async fn handle(
        &self,
        id: u64,
        req: WorkerRequest,
        cancel: CancellationToken,
        out: mpsc::UnboundedSender<FromWorker>,
    ) -> Result<WorkerResponse, WorkerError> {
        match req {
            WorkerRequest::Tool {
                chat,
                call,
                confine,
            } => {
                if self.tools.handles(&call.name) {
                    Ok(WorkerResponse::Tool {
                        result: self.tools.call(&call, confine, cancel).await,
                    })
                } else if self.exec.handles(&call.name) {
                    let (progress_tx, mut progress_rx) = mpsc::channel(16);
                    let forward_out = out.clone();
                    let forward = tokio::spawn(async move {
                        while let Some(progress) = progress_rx.recv().await {
                            let _ = forward_out.send(FromWorker::Progress { id, progress });
                        }
                    });
                    let result = self.exec.call(&chat, &call, progress_tx, cancel).await;
                    let _ = forward.await;
                    Ok(WorkerResponse::Tool { result })
                } else {
                    match self
                        .mcp
                        .call(&call.name, call.args.clone(), call.id.as_str(), cancel)
                        .await
                    {
                        None => Err(WorkerError::Invalid {
                            message: format!("unknown tool {}", call.name),
                        }),
                        Some(CallEvent::Result(result)) => {
                            result.map(|result| WorkerResponse::Tool { result })
                        }
                        Some(CallEvent::Reconnected {
                            result,
                            tools,
                            notice,
                        }) => {
                            let mut catalog = self.tools.specs();
                            catalog.extend(self.exec.specs());
                            catalog.extend(tools);
                            catalog.sort_by(|a, b| a.name.cmp(&b.name));
                            let _ = out.send(FromWorker::ToolsChanged { tools: catalog });
                            let _ = out.send(FromWorker::Notice { text: notice });
                            result.map(|result| WorkerResponse::Tool { result })
                        }
                    }
                }
            }
            WorkerRequest::Preview { call } => {
                let display = if self.tools.handles(&call.name) {
                    self.tools.preview(&call).await
                } else {
                    None
                };
                Ok(WorkerResponse::Preview { display })
            }
            WorkerRequest::Hooks { kind, input } => Ok(WorkerResponse::Hooks {
                outcome: self.run_hook(kind, input).await,
            }),
            WorkerRequest::Exec {
                argv,
                stdin,
                timeout_ms,
                max_bytes,
            } => self
                .exec
                .run(
                    &argv,
                    stdin,
                    Duration::from_millis(timeout_ms),
                    max_bytes,
                    cancel,
                )
                .await
                .map(|output| WorkerResponse::Exec { output }),
            WorkerRequest::Context => Ok(WorkerResponse::Context {
                files: read_context(&self.root),
            }),
            WorkerRequest::EndChat { chat } => {
                self.exec.end_chat(&chat).await;
                Ok(WorkerResponse::Done)
            }
        }
    }

    async fn run_hook(&self, kind: HookKind, input: HookInput) -> gakode_contracts::HookOutcome {
        self.hooks.run(kind, input).await
    }
}
