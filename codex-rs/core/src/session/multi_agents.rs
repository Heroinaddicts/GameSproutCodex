use crate::agent::types::ResolvedMultiAgentV2UsageHints;
use crate::config::MultiAgentV2Config;
use crate::context::MultiAgentRoleInstructions;
use crate::session::step_context::StepContext;
use codex_features::Feature;
use codex_prompts::ResolvedMessage;
use codex_prompts::ResolvedModelMessages;
use codex_prompts::ResolvedMultiAgentMessages;
use codex_protocol::config_types::MultiAgentMode;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_tools::ToolName;

const HOSTED_MULTI_AGENT_SKILL_GUIDANCE: &str = "Before calling any multi-agent tool, read the full multi-agent skill using its listed package locator. Skip the read only if the full skill text is already in your current context. If the read fails, make note of the blocker.";

pub(super) fn usage_hint_text(
    step_context: &StepContext,
    subagent_limit: Option<usize>,
) -> Option<MultiAgentRoleInstructions> {
    let turn_context = step_context.turn.as_ref();
    if !turn_context.multi_agent_version.uses_v2_runtime() {
        return None;
    }

    let multi_agent_messages = ResolvedMultiAgentMessages::for_roles(
        turn_context.multi_agent_version,
        Some(&step_context.settings.model_info),
    );
    let snapshot = resolve_usage_hints(
        &turn_context.config.multi_agent_v2,
        multi_agent_messages,
        !turn_context.config.update_plan_enabled && turn_context.config.model_catalog.is_none(),
        subagent_limit,
        turn_context.config.features.enabled(Feature::ConfigTools),
    );
    let source = &turn_context.session_source;
    let mut role = match source {
        SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. }) => snapshot.subagent,
        SessionSource::Cli
        | SessionSource::VSCode
        | SessionSource::Exec
        | SessionSource::Mcp
        | SessionSource::Custom(_)
        | SessionSource::Unknown => snapshot.root,
        SessionSource::Internal(_) | SessionSource::SubAgent(_) => None,
    }?;
    if turn_context.provider.info().uses_plaintext_agent_messages() {
        role.use_agent_data(multi_agent_messages, source);
    }
    let proactive = !source.is_non_root_agent()
        && matches!(
            effective_multi_agent_mode(step_context),
            Some(MultiAgentMode::Proactive)
        );
    role.apply_tool_guidance(
        multi_agent_messages,
        source,
        proactive,
        turn_context.config.multi_agent_v2.tool_namespace.as_deref(),
        |name| exposes_native_tool(step_context, name),
    );
    Some(role)
}

// The board is a built-in extension on the collaboration namespace. A client
// dynamic tool or MCP server can use the same names without exposing the board.
fn exposes_native_tool(step: &StepContext, name: &str) -> bool {
    let config = &step.turn.config.multi_agent_v2;
    let name = ToolName::new(config.tool_namespace.clone(), name);
    step.tool_router
        .registered_tool(&name)
        .is_some_and(|tool| !tool.runtime.is_third_party_tool())
        && step.tool_router.exposes_tool(&name)
}

pub(crate) fn resolve_usage_hints(
    config: &MultiAgentV2Config,
    multi_agent_messages: ResolvedMultiAgentMessages<'_>,
    omit_update_plan_instructions: bool,
    subagent_limit: Option<usize>,
    config_tools_enabled: bool,
) -> ResolvedMultiAgentV2UsageHints {
    // The role describes all slots, including the root.
    let max_concurrency = subagent_limit
        .map_or(config.max_concurrent_threads_per_session, |limit| {
            limit.saturating_add(1)
        });
    let resolve_role = |configured: Option<&str>, message: ResolvedMessage<'_>| {
        // Configured roles take precedence; empty configured or catalog roles suppress fallback.
        if let Some(configured) = configured {
            return (!configured.is_empty())
                .then(|| MultiAgentRoleInstructions::Configured(configured.to_owned()));
        }

        let base = message.text();
        if base.is_empty() {
            return None;
        }
        if config.disable_native_tools {
            return Some(MultiAgentRoleInstructions::concurrency_only(
                max_concurrency,
                config_tools_enabled,
            ));
        }
        Some(MultiAgentRoleInstructions::Composed {
            version: multi_agent_messages.role_version,
            base: base.to_owned(),
            omit_update_plan_instructions,
            max_concurrency,
            config_tools_enabled,
            tools_in_code_mode: multi_agent_messages
                .tools_in_code_mode
                .unwrap_or(!config.non_code_mode_only),
            wait_agent_enabled: config.wait_agent_enabled,
            expose_model_overrides: config.expose_spawn_agent_model_overrides,
        })
    };

    ResolvedMultiAgentV2UsageHints {
        root: resolve_role(
            config.root_agent_usage_hint_text.as_deref(),
            multi_agent_messages.root,
        ),
        subagent: resolve_role(
            config.subagent_usage_hint_text.as_deref(),
            multi_agent_messages.subagent,
        ),
    }
}

pub(crate) fn effective_multi_agent_mode(step_context: &StepContext) -> Option<MultiAgentMode> {
    let turn_context = step_context.turn.as_ref();
    let settings = &step_context.settings;
    if !turn_context.multi_agent_version.uses_v2_runtime() {
        return None;
    }

    let config = &turn_context.config.multi_agent_v2;
    let model_messages = if config.disable_native_tools {
        ResolvedModelMessages::bundled()
    } else {
        ResolvedModelMessages::from_model(&settings.model_info)
    };
    let mode = resolve_mode(
        config,
        model_messages.multi_agent(),
        &turn_context.session_source,
        settings.effective_reasoning_effort(),
        turn_context.provider.info().prefers_proactive_delegation(),
    )?;
    // A worker can inherit V2 without inheriting its parent's tool plan.
    // Keep explicit policy text but never suggest unavailable delegation.
    if mode == MultiAgentMode::Proactive && !exposes_native_tool(step_context, "spawn_agent") {
        return None;
    }
    Some(mode)
}

fn resolve_mode(
    config: &MultiAgentV2Config,
    multi_agent_messages: ResolvedMultiAgentMessages<'_>,
    source: &SessionSource,
    effort: Option<ReasoningEffort>,
    prefers_proactive: bool,
) -> Option<MultiAgentMode> {
    let hint = config
        .multi_agent_mode_hint_text
        .as_deref()
        .or(multi_agent_messages.hint);
    let mut multi_agent_mode = match hint {
        Some(text) => MultiAgentMode::Custom(text.to_owned()),
        None => {
            // The provider changes only the bundled root default. A catalog
            // with effort-specific instructions keeps its own selection rule.
            let provider_default = prefers_proactive
                && !config.disable_native_tools
                && !source.is_non_root_agent()
                && multi_agent_messages.explicit.catalog_override().is_none()
                && multi_agent_messages.proactive.catalog_override().is_none();
            let (message, builtin) = if effort == Some(ReasoningEffort::Ultra) || provider_default {
                (multi_agent_messages.proactive, MultiAgentMode::Proactive)
            } else {
                (
                    multi_agent_messages.explicit,
                    MultiAgentMode::ExplicitRequestOnly,
                )
            };
            if config.disable_native_tools {
                let policy = message
                    .text()
                    .replace("collaboration tools", "multi-agent tools");
                MultiAgentMode::Custom(format!("\n{policy}"))
            } else {
                match message {
                    ResolvedMessage::Catalog(text) => MultiAgentMode::Custom(text.to_owned()),
                    ResolvedMessage::Bundled(_) => builtin,
                }
            }
        }
    };

    if config.disable_native_tools
        && let MultiAgentMode::Custom(text) = &mut multi_agent_mode
        && !text.contains(HOSTED_MULTI_AGENT_SKILL_GUIDANCE)
    {
        text.push_str(if text.is_empty() { "\n" } else { "\n\n" });
        text.push_str(HOSTED_MULTI_AGENT_SKILL_GUIDANCE);
        text.push('\n');
    }

    match source {
        SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. })
        | SessionSource::Cli
        | SessionSource::VSCode
        | SessionSource::Exec
        | SessionSource::Mcp
        | SessionSource::Custom(_)
        | SessionSource::Unknown => Some(multi_agent_mode),
        SessionSource::Internal(_) | SessionSource::SubAgent(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::ContextualUserFragment;
    use crate::session::tests::make_session_and_context;
    use crate::session::tests::update_turn_settings_for_test;
    use codex_protocol::ThreadId;
    use codex_protocol::protocol::MultiAgentVersion;
    use pretty_assertions::assert_eq;
    use std::sync::Arc;

    #[tokio::test]
    async fn worker_with_no_exposed_tools_does_not_inherit_delegation_or_board_access() {
        let (_session, mut turn) = make_session_and_context().await;
        turn.multi_agent_version = MultiAgentVersion::V2;
        turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: ThreadId::new(),
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        });
        Arc::make_mut(&mut turn.config).multi_agent_v2 = MultiAgentV2Config::default();
        update_turn_settings_for_test(&mut turn, |settings| {
            *settings = settings.with_effort(&ReasoningEffort::Ultra);
            Arc::make_mut(&mut settings.model_info).model_messages = None;
        });
        // This fixture has a real empty router, independent of configuration.
        let step = StepContext::for_test(Arc::new(turn));
        assert_eq!(effective_multi_agent_mode(&step), None);
        let role = usage_hint_text(&step, None)
            .expect("worker role")
            .body()
            .into_text()
            .expect("role text");
        assert!(role.contains("parent agent"));
        for name in ["spawn_agent", "send_message", "wait_agent", "read_post", "fork_turns"] {
            assert!(!role.contains(name), "unavailable tool guidance for {name}");
        }
    }

    #[test]
    fn provider_default_only_changes_the_native_root() {
        let config = MultiAgentV2Config::default();
        let messages = ResolvedModelMessages::bundled().multi_agent();
        let worker = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: ThreadId::new(),
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        });
        let mode = |source: &SessionSource, effort, preferred| {
            resolve_mode(&config, messages, source, effort, preferred)
        };
        for effort in [None, Some(ReasoningEffort::Medium)] {
            assert_eq!(
                mode(&SessionSource::Exec, effort.clone(), true),
                Some(MultiAgentMode::Proactive)
            );
            assert_eq!(
                mode(&SessionSource::Exec, effort.clone(), false),
                Some(MultiAgentMode::ExplicitRequestOnly)
            );
            assert_eq!(
                mode(&worker, effort, true),
                Some(MultiAgentMode::ExplicitRequestOnly)
            );
        }
        assert_eq!(
            mode(&worker, Some(ReasoningEffort::Ultra), true),
            Some(MultiAgentMode::Proactive)
        );
        assert_eq!(
            mode(&SessionSource::SubAgent(SubAgentSource::Review), None, true),
            None
        );
        let hosted = MultiAgentV2Config {
            disable_native_tools: true,
            ..config
        };
        let source = &SessionSource::Cli;
        assert_eq!(
            resolve_mode(&hosted, messages, source, None, true),
            resolve_mode(&hosted, messages, source, None, false)
        );
    }

    #[test]
    fn configured_and_catalog_modes_precede_provider_defaults() {
        let source = &SessionSource::Cli;
        let mut config = MultiAgentV2Config::default();
        let mut messages = ResolvedModelMessages::bundled().multi_agent();
        messages.explicit = ResolvedMessage::Catalog("explicit");
        messages.proactive = ResolvedMessage::Catalog("proactive");
        assert_eq!(
            resolve_mode(&config, messages, source, None, true),
            Some(MultiAgentMode::Custom("explicit".into()))
        );
        assert_eq!(
            resolve_mode(&config, messages, source, Some(ReasoningEffort::Ultra), true),
            Some(MultiAgentMode::Custom("proactive".into()))
        );
        messages.hint = Some("catalog");
        assert_eq!(
            resolve_mode(&config, messages, source, None, true),
            Some(MultiAgentMode::Custom("catalog".into()))
        );
        config.multi_agent_mode_hint_text = Some(String::new());
        assert_eq!(
            resolve_mode(&config, messages, source, None, true),
            Some(MultiAgentMode::Custom(String::new()))
        );
    }
}
