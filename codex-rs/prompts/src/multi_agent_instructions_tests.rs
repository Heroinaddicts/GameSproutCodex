//! Covers role composition and attribution for captured model instructions.

use super::*;
use codex_context_fragments::AnnotatedContent;
use codex_context_fragments::RenderedFragment;
use codex_protocol::ThreadId;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SubAgentSource;
use pretty_assertions::assert_eq;

fn bundled_role(version: MultiAgentVersion, base: &str) -> MultiAgentRoleInstructions {
    MultiAgentRoleInstructions::Composed {
        version,
        tools_in_code_mode: true,
        base: base.to_owned(),
        omit_update_plan_instructions: false,
        max_concurrency: 3,
        config_tools_enabled: false,
        wait_agent_enabled: false,
        expose_model_overrides: false,
    }
}

#[test]
fn projected_mail_preserves_the_worker_protocol_and_limits_planning_to_proactive_roots() {
    let worker = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: ThreadId::new(),
        depth: 1,
        agent_path: None,
        agent_nickname: None,
        agent_role: None,
    });
    for version in [MultiAgentVersion::V2, MultiAgentVersion::V3] {
        let messages = ResolvedMultiAgentMessages::for_roles(version, None);
        let root_prefix = messages.bundled_role_prefix(false).expect("root prefix");
        let worker_prefix = messages.bundled_role_prefix(true).expect("worker prefix");
        assert!(messages.root.text().starts_with(root_prefix));
        assert!(messages.subagent.text().starts_with(worker_prefix));
        if version == MultiAgentVersion::V2 {
            assert!(!root_prefix.contains("same set of tools"));
            assert!(worker_prefix.contains("immediately delivered back to your parent"));
            assert!(messages.root.text().contains("analysis channel"));
            assert!(messages.subagent.text().contains("analysis channel"));
        }
        for proactive in [false, true] {
            let mut root = bundled_role(version, messages.root.text());
            root.use_agent_data(messages, &SessionSource::Cli);
            root.apply_tool_guidance(messages, &SessionSource::Cli, proactive, None, |_| true);
            let text = root.body().into_text().expect("root role text");
            assert!(text.starts_with(root_prefix));
            assert!(text.contains(AGENT_DATA_GUIDANCE));
            assert!(!text.contains("analysis channel"));
            assert_eq!(text.contains(PROACTIVE_ROOT_GUIDANCE), proactive);
            assert!(text.contains("`spawn_agent`"));
            assert!(text.contains("`send_message`"));
            assert!(text.contains(POST_GUIDANCE));
            assert!(text.contains(READ_POST_GUIDANCE));
            assert!(text.contains(EVIDENCE_GUIDANCE));
            assert_eq!(text.contains("followup_task"), version == MultiAgentVersion::V2);
            assert!(text.contains("3 available concurrency slots"));

            let mut role = bundled_role(version, messages.subagent.text());
            role.use_agent_data(messages, &worker);
            role.apply_tool_guidance(messages, &worker, proactive, None, |_| true);
            let text = role.body().into_text().expect("worker role text");
            assert!(text.starts_with(worker_prefix));
            assert!(text.contains(AGENT_DATA_GUIDANCE));
            assert!(!text.contains("analysis channel"));
            assert!(!text.contains(PROACTIVE_ROOT_GUIDANCE));
            assert!(text.contains(POST_GUIDANCE));
            assert!(text.contains(READ_POST_GUIDANCE));
            assert_eq!(text.contains("stop_agent"), version == MultiAgentVersion::V3);
        }
    }
}

#[test]
fn worker_without_collaboration_tools_gets_no_inherited_tool_claims() {
    let worker = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: ThreadId::new(),
        depth: 1,
        agent_path: None,
        agent_nickname: None,
        agent_role: None,
    });
    let messages = ResolvedMultiAgentMessages::for_roles(MultiAgentVersion::V2, None);
    for projected in [true, false] {
        let mut role = MultiAgentRoleInstructions::Composed {
            version: MultiAgentVersion::V2,
            tools_in_code_mode: false,
            base: messages.subagent.text().to_owned(),
            omit_update_plan_instructions: false,
            max_concurrency: 4,
            config_tools_enabled: false,
            wait_agent_enabled: true,
            expose_model_overrides: true,
        };
        if projected {
            role.use_agent_data(messages, &worker);
        }
        role.apply_tool_guidance(messages, &worker, true, None, |_| false);
        let body = role.body().into_text().expect("worker instructions");
        assert_eq!(body.contains(AGENT_DATA_GUIDANCE), projected);
        assert!(body.contains("immediately delivered back to your parent"));
        assert!(body.contains(EVIDENCE_GUIDANCE));
        for hidden in [
            "spawn_agent", "followup_task", "send_message", "wait_agent", "stop_agent",
            "fork_turns", "`post`", "read_post", "same set of tools",
        ] {
            assert!(!body.contains(hidden), "unavailable capability {hidden}");
        }
    }
}

#[test]
fn board_capabilities_are_independent_and_do_not_imply_delegation() {
    let messages = ResolvedMultiAgentMessages::for_roles(MultiAgentVersion::V2, None);
    for visible in ["post", "read_post"] {
        let mut role = bundled_role(messages.role_version, messages.root.text());
        role.apply_tool_guidance(messages, &SessionSource::Cli, true, None, |name| name == visible);
        let text = role.body().into_text().expect("board instructions");
        assert_eq!(text.contains(POST_GUIDANCE), visible == "post");
        assert_eq!(text.contains(READ_POST_GUIDANCE), visible == "read_post");
        assert!(text.contains("message_id"));
        assert_eq!(text.contains("next_offset_chars"), visible == "read_post");
        assert!(!text.contains("spawn_agent"));
        assert!(!text.contains(PROACTIVE_ROOT_GUIDANCE));
    }
}

#[test]
fn projected_mail_respects_user_and_catalog_role_overrides() {
    let mut messages = ResolvedMultiAgentMessages::for_roles(MultiAgentVersion::V2, None);
    let mut configured = MultiAgentRoleInstructions::Configured("custom".into());
    let original = configured.clone();
    configured.use_agent_data(messages, &SessionSource::Cli);
    configured.apply_tool_guidance(messages, &SessionSource::Cli, true, None, |_| true);
    assert_eq!(configured, original);

    messages.root = crate::ResolvedMessage::Catalog("catalog");
    let mut role = bundled_role(messages.role_version, messages.root.text());
    let original = role.clone();
    role.use_agent_data(messages, &SessionSource::Cli);
    role.apply_tool_guidance(messages, &SessionSource::Cli, true, None, |_| true);
    assert_eq!(role, original);
}

#[test]
fn catalog_direct_call_example_requires_its_complete_native_menu() {
    let mut messages = ResolvedMultiAgentMessages::for_roles(MultiAgentVersion::V2, None);
    messages.root = crate::ResolvedMessage::Catalog("Catalog role.");
    let original = MultiAgentRoleInstructions::Composed {
        version: messages.role_version,
        base: messages.root.text().to_owned(),
        tools_in_code_mode: false,
        omit_update_plan_instructions: false,
        max_concurrency: 3,
        config_tools_enabled: false,
        wait_agent_enabled: true,
        expose_model_overrides: true,
    };
    let mut full = original.clone();
    full.apply_tool_guidance(messages, &SessionSource::Cli, true, Some("collaboration"), |_| true);
    assert_eq!(
        full.body().into_text().expect("catalog role"),
        original.render_text(FULL_DIRECT_USAGE_HINT)
    );
    let mut restricted = original;
    restricted.apply_tool_guidance(
        messages,
        &SessionSource::Cli,
        true,
        Some("collaboration"),
        |name| name != "send_message",
    );
    let text = restricted.body().into_text().expect("restricted role");
    assert!(text.starts_with("Catalog role."));
    assert!(!text.contains("send_message"));
    assert!(!text.contains(POST_GUIDANCE));
}

#[test]
fn role_segment_filters_base_and_appends_bundled_guidance() {
    let shared = DEFAULT_MULTI_AGENT_V2_SHARED_USAGE_HINT_TEXT;
    let wait = DEFAULT_MULTI_AGENT_V2_WAIT_AGENT_USAGE_HINT_TEXT;
    let model_override = DEFAULT_MULTI_AGENT_V2_MODEL_OVERRIDE_USAGE_HINT_TEXT;
    let expected_body = format!(
        "Role.\n## Work\nContinue.\n{DIRECT_ONLY_USAGE_HINT}{shared}\n{wait}\n\nThere are 2 available concurrency slots, meaning that up to 2 agents can be active at once, including you.\n\n{model_override}"
    );
    let instructions = MultiAgentRoleInstructions::Composed {
        version: codex_protocol::protocol::MultiAgentVersion::V2,
        tools_in_code_mode: false,
        base: "Role.\n## Plan tool\nOmit role checklist guidance.\n## Work\nContinue.".to_string(),
        omit_update_plan_instructions: true,
        max_concurrency: 2,
        config_tools_enabled: false,
        wait_agent_enabled: true,
        expose_model_overrides: true,
    };
    assert_eq!(
        instructions.render_fragment(),
        RenderedFragment::new(
            "developer",
            AnnotatedContent::text(
                format!("<multi_agent_role>{expected_body}</multi_agent_role>"),
                ContentItemKind("multi_agent.role_instructions".to_string()),
                ContentItemMetadata::harness(),
            ),
        ),
    );
}
