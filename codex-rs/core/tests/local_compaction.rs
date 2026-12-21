#![recursion_limit = "256"]

use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use anyhow::Result;
use codex_core::compact::SUMMARIZATION_PROMPT;
use codex_model_provider_info::built_in_model_providers;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::EventMsg;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed_with_tokens;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::mount_response_handler;
use core_test_support::responses::sse;
use core_test_support::responses::sse_response;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use serde_json::json;
use wiremock::ResponseTemplate;

const CALL: &str = "local-compact-exec";
const OLD_CALL: &str = "previous-exec";
const SUMMARY: &str = "Continue with the next check.";
const RECEIPT: &str = "LOCAL_EXEC_ONCE";

#[test_case::test_case(true; "summary fits after repeated rejection")]
#[test_case::test_case(false; "tool evidence cannot fit")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_overflow_preserves_tool_evidence(fits: bool) -> Result<()> {
    let server = start_mock_server().await;
    let counter = AtomicUsize::new(0);
    let log = mount_response_handler(&server, move |request| {
        let step = counter.fetch_add(1, Ordering::SeqCst);
        let answer = |id: &str, text: &str| {
            sse_response(sse(vec![
                ev_assistant_message(id, text),
                ev_completed_with_tokens(id, 50),
            ]))
        };
        match step {
            0 => sse_response(sse(vec![
                ev_function_call(OLD_CALL, "exec_command", r#"{"cmd":"echo OLD_RESULT"}"#),
                ev_completed_with_tokens("previous-tool", 50),
            ])),
            1 => answer("seed", "old answer"),
            2 => sse_response(sse(vec![
                ev_function_call(CALL, "exec_command", r#"{"cmd":"echo LOCAL_EXEC_ONCE"}"#),
                ev_completed_with_tokens("tool", 50),
            ])),
            // Reject the continuation and at least two local summary attempts.
            // On the failure path a lossy retry would appear to succeed.
            _ if !request.has_function_call(CALL) || (fits && step >= 6) => {
                if request.body_contains_text(SUMMARIZATION_PROMPT) {
                    answer("summary", SUMMARY)
                } else {
                    answer("done", "done")
                }
            }
            _ => ResponseTemplate::new(400).set_body_json(json!({
                "error":{"type":"invalid_request_error","code":"context_length_exceeded",
                    "message":"Your input exceeds the context window of this model. Please adjust your input and try again.",
                    "param":"input"}
            })),
        }
    }).await;
    let mut provider = built_in_model_providers(None)["openai"].clone();
    provider.name = "OpenAI (test)".into();
    provider.base_url = Some(format!("{}/v1", server.uri()));
    provider.supports_websockets = false;
    let test = test_codex()
        .with_pre_build_hook(|home| {
            let rules = home.join("rules");
            std::fs::create_dir_all(&rules).unwrap();
            std::fs::write(
                rules.join("default.rules"),
                r#"prefix_rule(pattern=["echo"], decision="allow")"#,
            )
            .unwrap();
        })
        .with_config(move |config| {
            config.model_provider = provider;
            config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
            config.model_context_window = Some(128_000);
            config.model_auto_compact_token_limit = Some(100_000);
            config.model_post_turn_compact_threshold_percent = 0;
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_turn("seed history").await?;
    test.start_text_turn("run the check once").await?;
    let mut executions = 0;
    let mut completions = 0;
    let result = wait_for_event(&test.codex, |event| {
        match event {
            EventMsg::ExecCommandBegin(begin) if begin.call_id == CALL => executions += 1,
            EventMsg::ExecCommandEnd(end) if end.call_id == CALL => completions += 1,
            _ => {}
        }
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let EventMsg::TurnComplete(turn) = result else {
        unreachable!()
    };
    assert_eq!((executions, completions), (1, 1));
    let requests = log.requests();
    assert!(requests.len() >= 6);
    assert!(
        requests[1]
            .function_call_output(OLD_CALL)
            .to_string()
            .contains("OLD_RESULT")
    );
    let output = requests[3].function_call_output(CALL);
    assert!(output.to_string().contains(RECEIPT));
    for request in &requests[3..] {
        let input = request.input();
        for kind in ["function_call", "function_call_output"] {
            assert_eq!(
                input
                    .iter()
                    .filter(|item| item["type"] == kind && item["call_id"] == CALL)
                    .count(),
                1
            );
        }
        assert_eq!(request.function_call_output(CALL), output);
    }
    let last = requests.last().unwrap();
    if fits {
        assert_eq!(requests.len(), 8);
        assert!(
            requests[4..7]
                .iter()
                .all(|r| r.body_contains_text(SUMMARIZATION_PROMPT))
        );
        assert!(last.body_contains_text(SUMMARY));
        assert!(!last.body_contains_text(SUMMARIZATION_PROMPT));
        let input = last.input();
        let summary = input
            .iter()
            .rposition(|item| item["role"] == "user")
            .unwrap();
        assert!(input[summary].to_string().contains(SUMMARY));
        let pair = input
            .iter()
            .enumerate()
            .filter(|(_, item)| item["call_id"] == CALL)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        assert_eq!(pair.len(), 2);
        assert!(summary < pair[0] && pair[0] < pair[1]);
        assert_eq!(input[pair[0]]["type"], "function_call");
        assert_eq!(input[pair[1]]["type"], "function_call_output");
        assert!(!last.has_function_call(OLD_CALL));
        assert!(!last.body_contains_text("OLD_RESULT"));
        assert_eq!(turn.last_agent_message.as_deref(), Some("done"));
        assert!(turn.error.is_none());
    } else {
        assert!(last.body_contains_text(SUMMARIZATION_PROMPT));
        assert_eq!(
            turn.error.and_then(|e| e.codex_error_info),
            Some(CodexErrorInfo::ContextWindowExceeded)
        );
    }
    Ok(())
}
