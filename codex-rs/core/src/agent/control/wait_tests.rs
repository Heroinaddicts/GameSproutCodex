//! Real local slots and mailbox delivery, with no model request or tool executor loop.

use crate::StartThreadOptions;
use crate::ThreadManager;
use crate::agent::types::AgentMetadata;
use crate::codex_thread::CodexThread;
use crate::config::test_config;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnContext;
use crate::thread_input::InputWaitOutcome;
use crate::thread_input::wait_for_input_activity;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::handlers::multi_agents_v2::WaitAgentHandler;
use crate::tools::registry::ToolExecutor;
use crate::turn_diff_tracker::TurnDiffTracker;
use codex_code_mode::CodeModeToolResult;
use codex_features::Feature;
use codex_login::CodexAuth;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSource;
use codex_protocol::protocol::TurnCompleteEvent;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

async fn wait(thread: &CodexThread, turn: &Arc<TurnContext>) -> CodeModeToolResult {
    let payload = ToolPayload::Function {
        arguments: json!({"timeout_ms": 30_000}).to_string(),
    };
    let output = WaitAgentHandler::default()
        .handle(ToolInvocation {
            session: Arc::clone(&thread.session),
            step_context: StepContext::for_test(Arc::clone(turn)),
            cancellation_token: CancellationToken::new(),
            tracker: Arc::new(Mutex::new(TurnDiffTracker::default())),
            call_id: "wait".into(),
            tool_name: codex_tools::ToolName::plain("wait_agent"),
            source: ToolCallSource::Direct,
            payload: payload.clone(),
            native_call: None,
            environments: Default::default(),
        })
        .await
        .expect("wait_agent");
    output.code_mode_result(&payload)
}

#[tokio::test]
async fn wait_agent_after_recorded_results_does_not_wait_for_repeated_delivery() {
    let home = tempfile::tempdir().unwrap();
    let mut config = test_config().await;
    config.codex_home = home.path().to_path_buf().try_into().unwrap();
    config.cwd = home.path().to_path_buf().try_into().unwrap();
    config.features.enable(Feature::MultiAgentV2).unwrap();
    config.features.disable(Feature::WakeOnAgentMessages).unwrap();
    // Root, two workers and one spare slot for the cancelled reservation below.
    config.multi_agent_v2.max_concurrent_threads_per_session = 4;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let root = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .unwrap();
    let session = &root.thread.session;
    let turn = session.new_default_turn().await;
    let runtime = &session.services.local_agent_runtime;
    let control = runtime.control(session.session_id());
    let state = runtime.upgrade().unwrap();
    let membership = runtime.admit_start().unwrap();
    runtime.register_session_root(root.thread_id, None);
    let counts = || runtime.settled_worker_counts(root.thread_id);
    assert_eq!(counts().await, None);

    let mut workers = Vec::new();
    for path in ["/root/first", "/root/second"] {
        let path = AgentPath::try_from(path).unwrap();
        let id = ThreadId::new();
        let slot = control
            .reserve_v2_residency_slot(&state, &config, &membership, id)
            .await
            .unwrap();
        let reservation = runtime.registry.reserve_spawn_slot(None).unwrap();
        let worker = state
            .spawn_child_thread(
                StartThreadOptions {
                    session_source: Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                        parent_thread_id: root.thread_id,
                        depth: 1,
                        agent_path: Some(path.clone()),
                        agent_nickname: None,
                        agent_role: None,
                    })),
                    thread_source: Some(ThreadSource::Subagent),
                    reserved_thread_id: Some(id),
                    ..StartThreadOptions::new(config.clone())
                },
                control.clone(),
                Some(root.thread_id),
                None,
                None,
            )
            .await
            .unwrap();
        reservation.commit(AgentMetadata {
            agent_id: Some(id),
            agent_path: Some(path),
            ..Default::default()
        });
        slot.commit();
        workers.push(worker.thread);
    }

    for worker in &workers {
        // A pending sibling still has work, even after the first report is recorded.
        assert_eq!(counts().await, None);
        let child = worker.session.new_default_turn().await;
        worker
            .session
            .send_event(
                &child,
                EventMsg::TurnComplete(TurnCompleteEvent {
                    root_turn_id: None,
                    turn_id: child.sub_id.clone(),
                    client_turn_id: None,
                    started_at: None,
                    last_agent_message: Some("must never be replayed".into()),
                    error: None,
                    completed_at: None,
                    duration_ms: None,
                    time_to_first_token_ms: None,
                }),
            )
            .await;
        assert_eq!(counts().await, None);
        assert_eq!(
            wait_for_input_activity(session, &turn.sub_id, Duration::from_secs(5)).await,
            InputWaitOutcome::MailboxActivity
        );
        assert_eq!(
            wait(&root.thread, &turn).await,
            CodeModeToolResult::Json(json!({"message":"Wait completed.", "timed_out":false}))
        );
        let mut mail = session.input_queue.drain_mailbox();
        assert_eq!(mail.len(), 1);
        // Dequeuing does not confirm the history append.
        assert_eq!(counts().await, None);
        session
            .record_inter_agent_communication(
                &turn,
                turn.model_info(),
                mail.pop().unwrap().communication,
            )
            .await;
    }
    assert_eq!(counts().await, Some((2, 0)));
    let output = tokio::time::timeout(Duration::from_secs(5), wait(&root.thread, &turn))
        .await
        .expect("already recorded results cannot wake a new wait");
    assert_eq!(
        output,
        CodeModeToolResult::Json(json!({
            "message":"No active agents remain to wait for. Completed: 2, failed: 0. Check prior messages for results.",
            "timed_out":false,
        }))
    );
    assert!(!session.input_queue.has_pending_mailbox_items());
    assert_eq!(
        runtime
            .settled_worker_counts(workers[0].session.thread_id)
            .await,
        None
    );
    // The next turn owns a slot before its TurnStarted changes the old status.
    *workers[0].session.active_turn.lock().await = Some(Default::default());
    assert_eq!(counts().await, None);
    *workers[0].session.active_turn.lock().await = None;
    let delivery = workers[0].residency_gate.read().await;
    assert_eq!(counts().await, None);
    drop(delivery);
    let slot = control
        .reserve_v2_residency_slot(&state, &config, &membership, ThreadId::new())
        .await
        .unwrap();
    assert_eq!(counts().await, None);
    drop(slot);
    assert_eq!(counts().await, Some((2, 0)));

    // Hold the membership read until after a message reaches the subscriber.
    // Native input wins, and waiting does not consume the message.
    {
        let registry = state.threads.write().await;
        let mut waiting = std::pin::pin!(wait(&root.thread, &turn));
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        session.input_queue.enqueue_mailbox_communication(
            InterAgentCommunication::new(
                AgentPath::try_from("/root/first").unwrap(),
                AgentPath::root(),
                Vec::new(),
                "private message".to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        );
        drop(registry);
        assert_eq!(
            waiting.await,
            CodeModeToolResult::Json(json!({"message":"Wait completed.", "timed_out":false}))
        );
        assert_eq!(session.input_queue.drain_mailbox().len(), 1);
    }

    let reservation = runtime.registry.reserve_spawn_slot(None).unwrap();
    assert_eq!(counts().await, None);
    let unloaded = ThreadId::new();
    reservation.commit(AgentMetadata {
        agent_id: Some(unloaded),
        agent_path: Some(AgentPath::try_from("/root/unloaded").unwrap()),
        ..Default::default()
    });
    assert_eq!(counts().await, None);
    runtime.registry.release_spawned_thread(unloaded);
    assert_eq!(counts().await, Some((2, 0)));

    // At capacity the reservation evicts an idle worker. Dropping it frees
    // the slot but cannot restore the evicted runtime or prove its status.
    runtime.set_subagent_limit(/*limit*/ 2).unwrap();
    let replacement = control
        .reserve_v2_residency_slot(&state, &config, &membership, ThreadId::new())
        .await
        .unwrap();
    assert_eq!(counts().await, None);
    drop(replacement);
    let first = workers[0].session.thread_id;
    assert!(runtime.registry.evicted_environments(first).is_some());
    assert!(!state.threads.read().await.contains_key(&first));
    assert!(state.threads.read().await.contains_key(&workers[1].session.thread_id));
    assert_eq!(counts().await, None);
}
