mod common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gakode_chats::ChatService;
use gakode_contracts::testing::*;
use gakode_contracts::*;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Waits on the cancellation token it is given, so the test can observe that a
/// token handed to `run_subagent` reaches the token actually passed to the engine.
struct SpyEngine {
    started: Mutex<Option<oneshot::Sender<()>>>,
}

#[async_trait]
impl TurnEngine for SpyEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        _events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        if let Some(tx) = self.started.lock().await.take() {
            let _ = tx.send(());
        }
        cancel.cancelled().await;
        TurnOutcome::Cancelled
    }

    async fn compact(
        &self,
        _input: TurnInput,
        _cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        Ok(String::new())
    }
}

#[tokio::test]
async fn cancel_reaches_subagent_turn() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("cancel-subagent");

    let (started_tx, started_rx) = oneshot::channel();
    let spy: Arc<dyn TurnEngine> = Arc::new(SpyEngine {
        started: Mutex::new(Some(started_tx)),
    });

    let mut deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    deps.engines = Engines {
        native: spy,
        claude: deps.engines.claude.clone(),
    };
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let root_id = svc.create(new).await.expect("create root chat");

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = root_id.clone();
    ctx.root_chat = root_id.clone();
    ctx.profile = "test".into();

    let call_cancel = CancellationToken::new();
    let svc2 = svc.clone();
    let ctx2 = ctx.clone();
    let cancel2 = call_cancel.clone();
    let fut = tokio::spawn(async move {
        svc2.run_subagent(
            &ctx2,
            SpawnAgent {
                agent: "helper".into(),
                task: "long task".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            cancel2,
        )
        .await
    });

    started_rx.await.expect("sub-agent turn started");
    call_cancel.cancel();

    let report = tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .expect("sub-agent settles after cancel")
        .unwrap()
        .expect("run_subagent returns a report even when cancelled");

    assert_eq!(report.status, ToolStatus::Cancelled);
}
