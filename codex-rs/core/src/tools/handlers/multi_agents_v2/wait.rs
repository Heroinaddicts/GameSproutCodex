use super::*;
use crate::agent::host::AgentRuntimeServices;
use crate::thread_input::InputWaitOutcome;
use crate::thread_input::subscribe_input_activity;
use crate::thread_input::wait_for_activity;
use crate::tools::handlers::multi_agents_spec::WaitAgentTimeoutOptions;
use crate::tools::handlers::multi_agents_spec::create_wait_agent_tool_v2;
use codex_protocol::protocol::MultiAgentVersion;
use codex_tools::ToolSpec;
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Default)]
pub(crate) struct Handler {
    options: WaitAgentTimeoutOptions,
}

impl Handler {
    pub(crate) fn new(options: WaitAgentTimeoutOptions) -> Self {
        Self { options }
    }
}

impl ToolExecutor<ToolInvocation> for Handler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("wait_agent")
    }

    fn spec(&self) -> ToolSpec {
        create_wait_agent_tool_v2(self.options)
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(self.handle_call(invocation))
    }
}

impl Handler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            session,
            step_context,
            payload,
            call_id,
            ..
        } = invocation;
        let turn = step_context.turn.clone();
        let arguments = function_arguments(payload)?;
        let args: WaitArgs = parse_arguments(&arguments)?;
        let min_timeout_ms = turn.config.multi_agent_v2.min_wait_timeout_ms;
        let max_timeout_ms = turn.config.multi_agent_v2.max_wait_timeout_ms;
        let default_timeout_ms = turn.config.multi_agent_v2.default_wait_timeout_ms;
        let requested_timeout_ms = args.timeout_ms;
        let timeout_ms = match requested_timeout_ms {
            Some(ms) if ms > max_timeout_ms => {
                return Err(FunctionCallError::RespondToModel(format!(
                    "timeout_ms must be at most {max_timeout_ms}"
                )));
            }
            Some(ms) => ms.max(min_timeout_ms),
            None => default_timeout_ms,
        };

        let (activity_rx, pending_activity) =
            subscribe_input_activity(&session, &turn.sub_id).await;

        session
            .emit_turn_item_started(
                &turn,
                &TurnItem::CollabAgentToolCall(CollabAgentToolCallItem {
                    id: call_id.to_string(),
                    tool: CollabAgentTool::Wait,
                    status: CollabAgentToolCallStatus::InProgress,
                    sender_thread_id: session.thread_id,
                    receiver_thread_ids: Vec::new(),
                    receiver_agents: Vec::new(),
                    prompt: None,
                    model: None,
                    reasoning_effort: None,
                    agents_states: Default::default(),
                }),
            )
            .await;

        let wait_started = Instant::now();
        // Workers can still hear from parents and siblings. V3 workers report
        // results explicitly, so their terminal status is not a delivery fence.
        let check_tree = turn.multi_agent_version == MultiAgentVersion::V2
            && turn.parent_thread_id.is_none()
            && !turn.session_source.is_non_root_agent()
            && matches!(session.agent_runtime, AgentRuntimeServices::Controller);
        let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms as u64), async {
            let settled = async {
                let counts = session
                    .services
                    .local_agent_runtime
                    .settled_worker_counts(session.thread_id)
                    .await?;
                // A notification may have arrived during the snapshot itself.
                (!session.input_queue.has_pending_mailbox_items()
                    && matches!(activity_rx.has_changed(), Ok(false)))
                .then_some(counts)
            };
            tokio::select! {
                biased;
                // Keep input live even while acquiring the manager's read lock.
                input = wait_for_activity(activity_rx.clone(), pending_activity) => WaitOutcome::Input(input),
                Some((completed, failed)) = settled, if check_tree => {
                    WaitOutcome::Settled { completed, failed }
                }
            }
        })
        .await
        .unwrap_or(WaitOutcome::Input(InputWaitOutcome::TimedOut));
        // Dropped waits do not have an observed outcome and are not included.
        turn.session_telemetry.record_duration(
            "codex.multi_agent.wait.duration_ms",
            wait_started.elapsed(),
            &[(
                "outcome",
                match outcome {
                    WaitOutcome::Input(InputWaitOutcome::MailboxActivity) => "mailbox",
                    WaitOutcome::Input(InputWaitOutcome::Steered) => "steered",
                    WaitOutcome::Input(InputWaitOutcome::TimedOut) => "timed_out",
                    WaitOutcome::Settled { .. } => "settled",
                },
            )],
        );
        let result = WaitAgentResult::from_outcome(outcome, requested_timeout_ms, timeout_ms);

        session
            .emit_turn_item_completed(
                &turn,
                TurnItem::CollabAgentToolCall(CollabAgentToolCallItem {
                    id: call_id.into(),
                    tool: CollabAgentTool::Wait,
                    status: CollabAgentToolCallStatus::Completed,
                    sender_thread_id: session.thread_id,
                    receiver_thread_ids: Vec::new(),
                    receiver_agents: Vec::new(),
                    prompt: None,
                    model: None,
                    reasoning_effort: None,
                    agents_states: HashMap::new(),
                }),
            )
            .await;

        Ok(wait_agent_output(result))
    }
}

impl CoreToolRuntime for Handler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    timeout_ms: Option<i64>,
}

enum WaitOutcome {
    Input(InputWaitOutcome),
    Settled { completed: usize, failed: usize },
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct WaitAgentResult {
    pub(crate) message: String,
    pub(crate) timed_out: bool,
}

impl WaitAgentResult {
    fn from_outcome(
        outcome: WaitOutcome,
        requested_timeout_ms: Option<i64>,
        timeout_ms: i64,
    ) -> Self {
        let message = match outcome {
            WaitOutcome::Input(InputWaitOutcome::MailboxActivity) => "Wait completed.".to_string(),
            WaitOutcome::Input(InputWaitOutcome::Steered) => {
                "Wait interrupted by new input.".to_string()
            }
            WaitOutcome::Input(InputWaitOutcome::TimedOut) => "Wait timed out.".to_string(),
            WaitOutcome::Settled { completed, failed } => format!(
                "No active agents remain to wait for. Completed: {completed}, failed: {failed}. Check prior messages for results."
            ),
        };
        let message = match requested_timeout_ms {
            Some(requested_timeout_ms) if requested_timeout_ms < timeout_ms => format!(
                "{message}\n\nRequested timeout of {requested_timeout_ms}ms was clamped to the minimum of {timeout_ms}ms."
            ),
            Some(_) | None => message,
        };
        Self {
            message,
            timed_out: matches!(outcome, WaitOutcome::Input(InputWaitOutcome::TimedOut)),
        }
    }
}
