use super::*;

#[tokio::test]
async fn batch_setup_sends_smaller_schemas_with_the_same_grants() {
    use crate::tool::discovery::{DiscoveryMode, ToolDiscovery};
    use crate::tool::registry_assembly::{build_tool_registries, tests::fixture};

    let db = crate::storage::test_utils::TestStorage::new().await;
    let mut deps = fixture(&db);
    deps.subagent_provider_factory = Some(factory());
    let (_, planner, _, runner) = build_tool_registries(deps);
    let writer = writing_registry(runner.unwrap().full_registry());
    let estimator =
        PromptEstimator::for_tests("gpt-4o", crate::provider::TokenCounterKind::Tiktoken, None);
    let tokens = |registry: &ToolRegistry| {
        let bytes = serde_json::to_vec(&registry.to_openai_tools()).unwrap();
        estimator.estimate_tool_schema_tokens_for_report_from_bytes(&bytes)
    };
    for (role, registry) in [("planner", planner), ("writer", writer)] {
        let (_, standard) = ToolDiscovery::default().project(registry.clone()).unwrap();
        let mode = if role == "planner" {
            DiscoveryMode::BatchDraft
        } else {
            DiscoveryMode::BatchWriter
        };
        let mut discovery = ToolDiscovery::new(mode);
        let (dispatch, initial) = discovery.project(registry.clone()).unwrap();
        let (before, after) = (tokens(&standard), tokens(&initial));
        eprintln!("{role} schema tokens: {before} -> {after}");
        assert!(
            after * 4 < before * 3,
            "{role} schema tokens: {before} -> {after}"
        );
        for name in registry.names() {
            assert!(Arc::ptr_eq(
                &registry.get(&name).unwrap(),
                &dispatch.get(&name).unwrap()
            ));
        }
        assert!(initial.get("read").is_some());
        assert!(initial.get("read_files").is_some());
        assert!(standard.get("read_files").is_none());
        assert!(initial.get("git").is_none());
        dispatch
            .get("discover_tools")
            .unwrap()
            .execute(serde_json::json!({"query":"git"}))
            .await
            .unwrap();
        let (_, updated) = discovery.project(registry).unwrap();
        assert!(updated.get("git").is_some());
        assert!(updated.get("read_symbol").is_none());
    }
}

#[tokio::test]
async fn batch_writer_shortens_only_builtin_help_without_another_turn() {
    use crate::tool::discovery::{DiscoveryMode, ToolDiscovery};
    use crate::tool::registry_assembly::{build_tool_registries, tests::fixture};

    fn regular_help(dispatch: &ToolRegistry, advertised: &ToolRegistry) -> Vec<ChatCompletionTool> {
        let names = advertised.names().collect::<Vec<_>>();
        dispatch
            .to_openai_tools()
            .into_iter()
            .filter(|tool| names.contains(&tool.function.name))
            .collect()
    }

    fn remove_help(schema: &mut serde_json::Value) {
        if let Some(object) = schema.as_object_mut() {
            object.remove("description");
            for child in object.values_mut() {
                remove_help(child);
            }
        }
    }

    let db = crate::storage::test_utils::TestStorage::new().await;
    let mut deps = fixture(&db);
    deps.subagent_provider_factory = Some(factory());
    let (_, planner, _, runner) = build_tool_registries(deps);
    let writer = writing_registry(runner.unwrap().full_registry());
    let original = writer.to_openai_tools();
    let mut discovery = ToolDiscovery::new(DiscoveryMode::BatchWriter);
    let (dispatch, initial) = discovery.project(writer.clone()).unwrap();
    let before = regular_help(&dispatch, &initial);
    let after = initial.to_openai_tools();
    let estimator = PromptEstimator::for_tests(
        "codex/gpt-6.1-terra",
        crate::provider::TokenCounterKind::Tiktoken,
        None,
    );
    let size = |tools: &[ChatCompletionTool]| {
        let bytes = serde_json::to_vec(tools).unwrap();
        (
            bytes.len(),
            estimator.estimate_tool_schema_tokens_for_report_from_bytes(&bytes),
        )
    };
    let (full, compact) = (size(&before), size(&after));
    eprintln!("writer schema (bytes, local tokens) {full:?} -> {compact:?}");
    assert!(
        compact.1 + 200 <= full.1,
        "full {full:?}, compact {compact:?}"
    );
    assert_eq!(before.len(), after.len());
    let shortened = ["read", "glob", "grep", "write", "edit", "bash", "skill"];
    for name in shortened {
        assert!(
            initial.get(name).is_some(),
            "{name} must remain immediately available"
        );
        assert!(Arc::ptr_eq(
            &dispatch.get(name).unwrap(),
            &writer.get(name).unwrap()
        ));
    }
    for (old, new) in before.iter().zip(&after) {
        assert_eq!(old.function.name, new.function.name);
        if shortened.contains(&old.function.name.as_str()) {
            assert_ne!(old.function.description, new.function.description);
            if old.function.name == "bash" {
                let previous = &old.function.parameters.as_ref().unwrap()["properties"];
                let current = &new.function.parameters.as_ref().unwrap()["properties"];
                for field in ["escape_sandbox", "interactive", "parallel"] {
                    assert!(previous[field].is_object());
                    assert_eq!(previous[field], current[field]);
                }
                let summary = new.function.description.as_deref().unwrap();
                for term in ["workdir", "pipefail", "head", "approval"] {
                    assert!(summary.contains(term), "missing {term}");
                }
            } else if old.function.name == "skill" {
                let summary = new.function.description.as_deref().unwrap();
                assert!(summary.contains("trusted") && summary.contains("relevant"));
            }
            let mut a = serde_json::to_value(old).unwrap();
            let mut b = serde_json::to_value(new).unwrap();
            remove_help(&mut a);
            remove_help(&mut b);
            assert_eq!(a, b);
        } else {
            assert_eq!(old, new);
        }
    }
    // Discovery refreshes the projection, preserving writer help and dispatch.
    dispatch
        .get("discover_tools")
        .unwrap()
        .execute(serde_json::json!({"query":"git"}))
        .await
        .unwrap();
    let (_, updated) = discovery.project(writer.clone()).unwrap();
    let expanded = updated.to_openai_tools();
    for tool in &after {
        if shortened.contains(&tool.function.name.as_str()) {
            assert!(expanded.contains(tool));
        }
    }
    assert!(updated.get("git").is_some());
    assert_eq!(initial.to_openai_tools(), after);
    assert_eq!(writer.to_openai_tools(), original);
    // Neither name matches nor shared builtin handles opt another role in.
    let custom = sub_registry_with(&[
        "read", "glob", "grep", "write", "edit", "bash", "skill", "git",
    ]);
    for (mode, registry) in [
        (DiscoveryMode::BatchWriter, custom),
        (DiscoveryMode::Standard, writer),
        (DiscoveryMode::Standard, planner.clone()),
        (DiscoveryMode::BatchDraft, planner),
    ] {
        let (dispatch, advertised) = ToolDiscovery::new(mode).project(registry).unwrap();
        let mut tools = advertised.to_openai_tools();
        if mode == DiscoveryMode::BatchDraft {
            // Compare the same set of fields, excluding the draft-only review flag.
            let draft = tools
                .iter_mut()
                .find(|tool| tool.function.name == "plan_replace_draft")
                .unwrap();
            let flag = draft.function.parameters.as_mut().unwrap()["properties"]
                .as_object_mut()
                .unwrap()
                .remove("request_review")
                .unwrap();
            assert_eq!(flag["type"], "boolean");
            let compact_phase = size(std::slice::from_ref(draft));
            let original = dispatch
                .get("plan_replace_draft")
                .unwrap()
                .parameters_schema();
            crate::tool::plan::restore_phase_task_help(
                draft.function.parameters.as_mut().unwrap(),
                &original,
            );
            let full_phase = size(std::slice::from_ref(draft));
            eprintln!("draft phase help (bytes, local tokens) {full_phase:?} -> {compact_phase:?}");
            assert!(compact_phase.0 + 400 <= full_phase.0);
            assert!(compact_phase.1 + 75 <= full_phase.1);
            let ordinary = regular_help(&dispatch, &advertised);
            let (full, compact) = (size(&ordinary), size(&tools));
            assert!(compact.1 + 100 <= full.1);
            // Compare against the previous split projection with compact file
            // help. Keep every field and all the same tools on the first turn.
            for name in ["bash", "plan_replace_draft", "skill"] {
                let t = tools.iter_mut().find(|t| t.function.name == name).unwrap();
                let old = ordinary.iter().find(|t| t.function.name == name).unwrap();
                if name == "skill" {
                    assert!(after.contains(t));
                } else {
                    assert_eq!(t.function.parameters, old.function.parameters);
                    if name == "bash" {
                        let summary = t.function.description.as_deref().unwrap();
                        for term in ["approved", "gh/glab", "Foreground", "sandbox", "mutation"] {
                            assert!(summary.contains(term), "missing {term}");
                        }
                    }
                }
                *t = old.clone();
            }
            let previous = size(&tools);
            eprintln!("planner help (bytes, local tokens) {full:?} -> {previous:?} -> {compact:?}");
            assert!(compact.0 + 500 <= previous.0);
            assert!(compact.1 < previous.1);
            assert!(advertised.get("read_files").is_some());
            let single = advertised.filtered(|name| name != "read_files");
            let read = single
                .to_openai_tools()
                .into_iter()
                .find(|tool| tool.function.name == "read")
                .unwrap();
            assert!(
                !read
                    .function
                    .description
                    .as_deref()
                    .unwrap()
                    .contains("read_files")
            );
            for name in ["read", "glob", "grep"] {
                let t = tools.iter_mut().find(|t| t.function.name == name).unwrap();
                let writer = after.iter().find(|t| t.function.name == name).unwrap();
                assert_eq!(t.function.parameters, writer.function.parameters);
                if name == "read" {
                    assert!(
                        t.function
                            .description
                            .as_deref()
                            .unwrap()
                            .contains("read_files")
                    );
                } else {
                    assert_eq!(&*t, writer);
                }
                // Restore only the help fields for the comparison with dispatch.
                let old = ordinary.iter().find(|t| t.function.name == name).unwrap();
                let mut a = serde_json::to_value(&*t).unwrap();
                let mut b = serde_json::to_value(old).unwrap();
                remove_help(&mut a);
                remove_help(&mut b);
                assert_eq!(a, b);
                *t = old.clone();
            }
        }
        assert_eq!(tools, regular_help(&dispatch, &advertised));
    }
}

#[test]
fn delegated_capabilities_default_to_serializing_external_and_internal_effects() {
    let read_only = sub_registry_with(&["read"]);
    assert!(!registry_grants_mutation(&read_only));
    assert!(registry_is_read_only(&read_only));
    for name in [
        "terminal",
        "future_effect",
        "future_delegate",
        "mcp__server__tool",
    ] {
        let registry = sub_registry_with(&[name]);
        assert!(registry_grants_mutation(&registry), "{name}");
        assert!(!registry_is_read_only(&registry), "{name}");
    }
    let question = sub_registry_with(&["question"]);
    assert!(!registry_grants_mutation(&question));
    assert!(registry_is_read_only(&question));
}

#[test]
fn grantable_agent_tool_resolves_builtins_and_mcp_names_only() {
    let registry = sub_registry_with(&["read", "set_session_title", "mcp__github__create_issue"]);

    assert!(
        grantable_agent_tool(&registry, "Read").is_some(),
        "built-in aliases normalize before lookup"
    );
    assert!(grantable_agent_tool(&registry, "mcp__github__create_issue").is_some());
    assert!(
        grantable_agent_tool(&registry, " mcp.github.create_issue ").is_some(),
        "the dotted display id resolves to the same tool"
    );
    // Session-internal and unknown names stay ungrantable.
    assert!(grantable_agent_tool(&registry, "set_session_title").is_none());
    assert!(grantable_agent_tool(&registry, "agent").is_none());
    assert!(grantable_agent_tool(&registry, "bogus_tool").is_none());
    assert!(grantable_agent_tool(&registry, "mcp.github.close_issue").is_none());
}

#[test]
fn builtins_and_custom_agents_have_distinct_budgets() {
    assert_eq!(
        builtin_agent("explore").map(|spec| spec.budget.limits()),
        Some(SubagentRunLimits {
            max_iterations: EXPLORE_MAX_ITERATIONS,
            timeout: Duration::from_secs(450),
            conclude_timeout: Duration::from_secs(180),
        })
    );
    assert_eq!(
        builtin_agent("review").map(|spec| spec.budget.limits()),
        builtin_agent("security-review").map(|spec| spec.budget.limits())
    );
    assert_eq!(
        builtin_agent("review").map(|spec| spec.budget.limits().max_iterations),
        Some(40)
    );
    assert_eq!(
        builtin_agent("research").map(|spec| spec.budget.limits().max_iterations),
        Some(40)
    );
    assert_eq!(
        custom_subagent_limits(None).max_iterations,
        CUSTOM_SUBAGENT_DEFAULT_MAX_ITERATIONS
    );
    assert_eq!(custom_subagent_limits(Some(72)).max_iterations, 72);
    assert_eq!(
        custom_subagent_limits(Some(usize::MAX)).max_iterations,
        crate::resource::agent::CUSTOM_AGENT_MAX_TURNS
    );
}

#[test]
fn batch_writer_groups_compatible_test_targets_without_chaining_checks() {
    let batch = builtin_agent("batch").expect("batch builtin exists");
    let prompt = batch.instructions();
    let guidance = "Group compatible targets in one test invocation";
    assert!(prompt.contains(guidance));
    assert!(prompt.contains("separate bash calls"));
    assert!(prompt.contains("Avoid chaining checks with ; or &&"));
    for other in builtin_agents().iter().filter(|spec| spec.id != batch.id) {
        assert!(!other.instructions().contains(guidance), "{}", other.name);
    }
}

#[test]
fn batch_writer_checks_new_regressions_before_the_fix() {
    let batch = builtin_agent("batch").expect("batch builtin exists");
    let prompt = batch.instructions();
    let guidance = "If feasible, run new regression tests before the fix";
    assert!(prompt.contains(guidance));
    assert!(prompt.contains("Confirm each exposes the bug."));
    assert!(prompt.contains("Separate crash cases so wrong results still reach assertions."));
    assert!(prompt.contains("run available targeted checks"));
    for other in builtin_agents().iter().filter(|spec| spec.id != batch.id) {
        assert!(!other.instructions().contains(guidance), "{}", other.name);
    }
}

#[test]
fn review_subagent_keeps_the_caller_scope_authoritative() {
    let review = builtin_agent("review").expect("review builtin exists");
    let instructions = review.instructions();

    assert!(instructions.contains("caller's requested scope is authoritative"));
    assert!(instructions.contains("review only the supplied files, subsystem, or diff"));
    assert!(instructions.contains("inspect that scope directly"));
    assert!(instructions.contains("only when the caller explicitly requests"));
    assert!(instructions.contains("never silently broaden"));
}

#[test]
fn frontmatter_model_effort_becomes_an_override() {
    let custom = custom_registry(&[(
        "fast",
        "---\nname: fast\ndescription: d\nmodel: f\neffort: low\n---\nprompt",
    )]);
    let tool = agent_tool_with(sub_registry_with(&["read"]), custom);
    let resolved = tool.resolve("fast").unwrap();
    let over = resolved
        .model_chain
        .primary
        .expect("frontmatter model -> override");
    assert_eq!(over.model, "f");
    assert_ne!(over.reasoning, ReasoningSelection::Default);
}

#[test]
fn frontmatter_full_model_becomes_an_override() {
    let custom = custom_registry(&[(
        "full",
        "---\nname: full\ndescription: d\nmodel: codex:openai/gpt-5.5\n---\nprompt",
    )]);
    let tool = agent_tool_with(sub_registry_with(&["read"]), custom);
    let resolved = tool.resolve("full").unwrap();
    let over = resolved
        .model_chain
        .primary
        .expect("frontmatter model -> override");
    assert_eq!(over.model, "codex:openai/gpt-5.5");
    assert_eq!(over.reasoning, ReasoningSelection::Default);
}

#[test]
fn frontmatter_backup_becomes_ordered_model_chain() {
    let custom = custom_registry(&[(
        "resilient",
        "---\nname: resilient\ndescription: d\nmodel: codex:openai/gpt-5.5\neffort: high\nfallback_model: anthropic:anthropic/claude-sonnet-4-6\nfallback_effort: medium\n---\nprompt",
    )]);
    let tool = agent_tool_with(sub_registry_with(&["read"]), custom);
    let resolved = tool.resolve("resilient").unwrap();

    assert_eq!(
        resolved
            .model_chain
            .primary
            .as_ref()
            .map(|over| over.model.as_str()),
        Some("codex:openai/gpt-5.5")
    );
    assert_eq!(
        resolved
            .model_chain
            .backup
            .as_ref()
            .map(|over| over.model.as_str()),
        Some("anthropic:anthropic/claude-sonnet-4-6")
    );
    assert_eq!(
        resolved
            .model_chain
            .backup
            .as_ref()
            .map(|over| over.reasoning),
        Some(ReasoningSelection::Medium)
    );
}

#[test]
fn reserved_builtin_keeps_compiled_limits_and_legacy_model_assignment() {
    let custom = custom_registry(&[(
        "explore",
        "---\nname: explore\ndescription: edited\nmodel: f\neffort: low\nmax_turns: 44\n---\nCUSTOM PROMPT",
    )]);
    let resolved = agent_tool_with(sub_registry_with(&["read"]), custom)
        .resolve("explore")
        .unwrap();

    assert_eq!(resolved.limits.max_iterations, EXPLORE_MAX_ITERATIONS);
    assert_eq!(resolved.limits.timeout, Duration::from_secs(450));
    assert_eq!(resolved.limits.conclude_timeout, Duration::from_secs(180));
    assert!(resolved.instructions.contains("read-only exploration"));
    assert!(!resolved.instructions.contains("CUSTOM PROMPT"));
    let model = resolved
        .model_chain
        .primary
        .expect("legacy model assignment remains active");
    assert_eq!(model.model, "f");
    assert_eq!(model.reasoning, ReasoningSelection::Low);
}

#[test]
fn agents_index_merges_custom_subagents_without_shadowing_builtins() {
    let custom = custom_registry(&[
        (
            "mapper",
            "---\nname: mapper\ndescription: maps routes\n---\np",
        ),
        (
            "explore",
            "---\nname: explore\ndescription: overridden explore\n---\np",
        ),
        (
            "interactive",
            "---\nname: interactive\ndescription: mode only\nsurface: [mode]\n---\np",
        ),
    ]);
    let section = agents_index_section(&custom);
    assert!(section.starts_with("## Subagents"));
    assert!(section.contains("- explore — Read-only codebase exploration"));
    assert!(!section.contains("overridden explore"));
    assert!(section.contains("- review —")); // built-in still present
    assert!(section.contains("- mapper — maps routes")); // custom added
    assert!(!section.contains("interactive")); // mode-only custom excluded
}

#[test]
fn agents_index_excludes_disabled_agents() {
    let custom = custom_registry(&[
        (
            "mapper",
            "---\nname: mapper\ndescription: maps routes\nenabled: false\n---\np",
        ),
        (
            "explore",
            "---\nname: explore\ndescription: disabled override\nenabled: false\n---\np",
        ),
    ]);
    let section = agents_index_section(&custom);
    assert!(
        !section.contains("mapper"),
        "disabled custom excluded: {section}"
    );
    // Legacy same-name files retain only the built-in's enable setting.
    assert!(
        !section.contains("- explore"),
        "disabled built-in excluded: {section}"
    );
    assert!(!section.contains("disabled override"), "{section}");
}

#[test]
fn agents_index_applies_persisted_builtin_enabled_setting_before_legacy_file() {
    let custom = custom_registry(&[(
        "explore",
        "---\nname: explore\ndescription: legacy\nenabled: false\n---\np",
    )]);
    let settings = crate::subagent::BuiltinSubagentSettingsRegistry::from([(
        crate::subagent::BuiltinSubagentId::Explore,
        crate::subagent::BuiltinSubagentSettings::default(),
    )]);

    let section = agents_index_section_with_settings(&custom, &settings);

    assert!(section.contains("- explore — Read-only codebase exploration"));
    assert!(!section.contains("legacy"));
}

#[test]
fn agents_index_reserves_slots_for_builtins() {
    let dir = tempfile::TempDir::new().unwrap();
    let agents_dir = dir.path().join(".bonsai/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    for index in 0..AGENTS_INDEX_MAX {
        let name = format!("a{index:02}");
        let contents = format!("---\nname: {name}\ndescription: custom {index}\n---\np");
        std::fs::write(agents_dir.join(format!("{name}.md")), contents).unwrap();
    }
    let custom = AgentRegistry::load_from(dir.path(), &dir.path().join("home"));

    let section = agents_index_section(&custom);

    assert!(section.contains("- explore —"), "{section}");
    assert!(section.contains("- research —"), "{section}");
    assert!(section.contains("- review —"), "{section}");
    assert!(section.contains("- security-review —"), "{section}");
    assert!(section.contains("- …and 4 more"), "{section}");
}

#[test]
fn agents_index_has_builtins_when_no_custom() {
    let section = agents_index_section(&AgentRegistry::empty());
    assert!(section.contains("- explore —"));
    assert!(section.contains("- research —"));
    assert!(section.contains("- review —"));
    assert!(section.contains("- security-review —"));
}

#[cfg(unix)]
#[tokio::test]
async fn read_docs_schema_follows_live_attachments_in_both_planning_modes() {
    use crate::tool::discovery::{DiscoveryMode, ToolDiscovery};
    use crate::tool::read_docs::{attach, during_turn};
    use crate::tool::registry_assembly::{build_tool_registries, tests::fixture};

    let db = crate::storage::test_utils::TestStorage::new().await;
    let (_, planner, _, _) = build_tool_registries(fixture(&db));
    let docs = tempfile::tempdir().unwrap();
    let reader = planner.get("read_docs").unwrap();
    let minimal =
        Arc::new(planner.filtered(|name| matches!(name, "read_docs" | "plan_replace_draft")));
    let (dispatch, advertised) = ToolDiscovery::default().project(minimal).unwrap();
    assert!(Arc::ptr_eq(&reader, &dispatch.get("read_docs").unwrap()));
    assert!(advertised.get("read_docs").is_none());
    assert!(advertised.get("plan_replace_draft").is_some());
    for mode in [DiscoveryMode::Standard, DiscoveryMode::BatchDraft] {
        let mut discovery = ToolDiscovery::new(mode);
        let (dispatch, plain) = discovery.project(planner.clone()).unwrap();
        assert!(Arc::ptr_eq(&reader, &dispatch.get("read_docs").unwrap()));
        assert!(plain.get("read_docs").is_none());
        let search = dispatch.get("discover_tools").unwrap();
        assert!(!search.description().contains("read_docs"));
        during_turn(async {
            let missing = docs.path().join("missing");
            assert!(attach(&[missing]).await[0].contains("Could not attach"));
            let (_, failed) = discovery.project(planner.clone()).unwrap();
            assert!(Arc::ptr_eq(&plain, &failed));

            // A steering message can attach a directory after the first request.
            assert!(attach(&[docs.path().to_owned()]).await[0].contains("Attached documentation"));
            let (_, attached) = discovery.project(planner.clone()).unwrap();
            assert!(Arc::ptr_eq(&reader, &attached.get("read_docs").unwrap()));
            let without_docs = attached.filtered(|name| name != "read_docs");
            let schema =
                |registry: &ToolRegistry| serde_json::to_vec(&registry.to_openai_tools()).unwrap();
            assert_eq!(schema(&without_docs), schema(&plain));
            eprintln!(
                "{mode:?} schema bytes with and without attached docs: {} -> {}",
                schema(&attached).len(),
                schema(&plain).len()
            );

            let child = planner.clone();
            tokio::spawn(async move {
                let (_, advertised) = ToolDiscovery::new(mode).project(child).unwrap();
                assert!(advertised.get("read_docs").is_none());
            })
            .await
            .unwrap();
            let (_, same) = discovery.project(planner.clone()).unwrap();
            assert!(Arc::ptr_eq(&attached, &same));
        })
        .await;
        let (dispatch, expired) = discovery.project(planner.clone()).unwrap();
        assert!(expired.get("read_docs").is_none());
        assert!(Arc::ptr_eq(&reader, &dispatch.get("read_docs").unwrap()));
    }
}
