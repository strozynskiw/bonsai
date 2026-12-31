//! A terminal-size sweep over the complete popup inventory, including
//! transitional and empty states that cannot be reached with a static catalog.
use super::invariants::fixture_kinds;
use super::*;
// Exhaustive by design. New surfaces need a fixture before the sweep passes.
fn surface_name(kind: &ModalKind) -> &'static str {
    use crate::tui::event::{ConfirmModal, DetailModal, ManagerModal, PickerModal, WizardModal};
    match kind {
        ModalKind::Picker(PickerModal::AuthorizeProviderPicker { .. }) => "AuthorizeProviderPicker",
        ModalKind::Picker(PickerModal::UnauthorizeProviderPicker { .. }) => {
            "UnauthorizeProviderPicker"
        }
        ModalKind::Picker(PickerModal::ModelPicker { .. }) => "ModelPicker",
        ModalKind::Picker(PickerModal::History(..)) => "History",
        ModalKind::Picker(PickerModal::PromptHistory { .. }) => "PromptHistory",
        ModalKind::Picker(PickerModal::SessionPicker(..)) => "SessionPicker",
        ModalKind::Picker(PickerModal::PlanPicker { .. }) => "PlanPicker",
        ModalKind::Picker(PickerModal::PlanOpenChoice { .. }) => "PlanOpenChoice",
        ModalKind::Picker(PickerModal::StartPlanChoice { .. }) => "StartPlanChoice",
        ModalKind::Picker(PickerModal::BudgetWarning { .. }) => "BudgetWarning",
        ModalKind::Picker(PickerModal::ReviewScopePicker { .. }) => "ReviewScopePicker",
        ModalKind::Picker(PickerModal::Finish(_)) => "Finish",
        #[cfg(unix)]
        ModalKind::Picker(PickerModal::RewindPicker { .. }) => "RewindPicker",
        #[cfg(unix)]
        ModalKind::Picker(PickerModal::ForkPicker { .. }) => "ForkPicker",
        ModalKind::Picker(PickerModal::ThemePicker { .. }) => "ThemePicker",
        ModalKind::Picker(PickerModal::ModePicker { .. }) => "ModePicker",
        ModalKind::Manager(ManagerModal::AgentBrowser { .. }) => "AgentBrowser",
        ModalKind::Manager(ManagerModal::ProviderManager { .. }) => "ProviderManager",
        ModalKind::Manager(ManagerModal::ProviderDetail { .. }) => "ProviderDetail",
        ModalKind::Manager(ManagerModal::SkillManager { .. }) => "SkillManager",
        ModalKind::Manager(ManagerModal::MemoryManager { .. }) => "MemoryManager",
        ModalKind::Manager(ManagerModal::PermissionsManager { .. }) => "PermissionsManager",
        ModalKind::Manager(ManagerModal::Settings { .. }) => "Settings",
        ModalKind::Manager(ManagerModal::McpServers { .. }) => "McpServers",
        ModalKind::Manager(ManagerModal::SandboxStatus { .. }) => "SandboxStatus",
        ModalKind::Manager(ManagerModal::Doctor { .. }) => "Doctor",
        ModalKind::Manager(ManagerModal::TaskList { .. }) => "TaskList",
        ModalKind::Manager(ManagerModal::PeerList { .. }) => "PeerList",
        ModalKind::Manager(ManagerModal::SubtaskList { .. }) => "SubtaskList",
        ModalKind::Wizard(WizardModal::Onboarding { .. }) => "Onboarding",
        ModalKind::Wizard(WizardModal::LocalModelWizard { .. }) => "LocalModelWizard",
        ModalKind::Wizard(WizardModal::MemoryAddWizard { .. }) => "MemoryAddWizard",
        ModalKind::Wizard(WizardModal::AgentComposer { .. }) => "AgentComposer",
        ModalKind::Confirm(ConfirmModal::Unauthorize { .. }) => "Unauthorize",
        ModalKind::Confirm(ConfirmModal::PlanDelete { .. }) => "PlanDelete",
        ModalKind::Confirm(ConfirmModal::SessionDelete { .. }) => "SessionDelete",
        ModalKind::Confirm(ConfirmModal::PlanDiscard { .. }) => "PlanDiscard",
        ModalKind::Confirm(ConfirmModal::ProviderRemove { .. }) => "ProviderRemove",
        ModalKind::Confirm(ConfirmModal::AgentDelete { .. }) => "AgentDelete",
        ModalKind::Detail(DetailModal::PlainText { .. }) => "PlainText",
        ModalKind::Detail(DetailModal::WhatsNew { .. }) => "WhatsNew",
        ModalKind::Detail(DetailModal::Help) => "Help",
        ModalKind::Detail(DetailModal::SavedSearch(_)) => "SavedSearch",
        ModalKind::Detail(DetailModal::CommandHelp) => "CommandHelp",
        ModalKind::Detail(DetailModal::ToolDetail { .. }) => "ToolDetail",
        ModalKind::Detail(DetailModal::BlockDetail { .. }) => "BlockDetail",
        ModalKind::Detail(DetailModal::PlanFindingDetail { .. }) => "PlanFindingDetail",
        ModalKind::Detail(DetailModal::Inspect(_)) => "Inspect",
        ModalKind::Detail(DetailModal::DiffPreview { .. }) => "DiffPreview",
        ModalKind::Detail(DetailModal::ApiKeyPrompt { .. }) => "ApiKeyPrompt",
        ModalKind::Detail(DetailModal::BusyCommand { .. }) => "BusyCommand",
        ModalKind::Detail(DetailModal::PermissionPrompt { .. }) => "PermissionPrompt",
        ModalKind::Detail(DetailModal::SandboxEscalationPrompt { .. }) => "SandboxEscalationPrompt",
        ModalKind::Detail(DetailModal::WebDomainPrompt { .. }) => "WebDomainPrompt",
        ModalKind::Detail(DetailModal::ExtensionToolPrompt { .. }) => "ExtensionToolPrompt",
        ModalKind::Detail(DetailModal::HookTrustPrompt { .. }) => "HookTrustPrompt",
        ModalKind::Detail(DetailModal::QuestionPrompt { .. }) => "QuestionPrompt",
        ModalKind::Detail(DetailModal::Context(..)) => "Context",
        ModalKind::Detail(DetailModal::Episodes { .. }) => "Episodes",
        ModalKind::Detail(DetailModal::PerfReport { .. }) => "PerfReport",
        ModalKind::Detail(DetailModal::UsageDashboard { .. }) => "UsageDashboard",
        ModalKind::Detail(DetailModal::Refresh { .. }) => "Refresh",
    }
}

#[test]
fn all_surface_states_fit_and_keep_an_exit() {
    use crate::commands::inventory::{ProviderEntry, ProviderOrigin};
    use crate::model_catalog::DiscoveryKind;
    use crate::onboarding::FirstRunStep as O;
    use crate::tui::agent_composer::{AgentComposerState, AgentComposerStep as A};
    use crate::tui::event::{
        BusyCommandRow, ConfirmModal as C, DetailModal as D, ManagerModal as M, PickerModal as P,
        ResolvedSubmission, SubmissionRoute, UsageTab, WizardModal as W,
    };
    use crate::tui::local_model_wizard::{LocalModelWizardState, LocalModelWizardStep as L};
    use crate::tui::memory_manager::{MemoryAddWizardState, MemoryWizardStep as Y};
    let base = AppState::new("codex", "m".into(), ".".into(), None);
    let mut cases: Vec<(String, ModalKind)> = fixture_kinds()
        .into_iter()
        .map(|k| (surface_name(&k).to_owned(), k))
        .collect();
    let row = ProviderEntry {
        connection_id: "work".into(),
        display_name: "Work".into(),
        origin: ProviderOrigin::BuiltIn,
        enabled: true,
        authorized: false,
        current: false,
        model_count: 2,
        discovery: DiscoveryKind::Generic,
        base_url: "https://example.com/v1".into(),
        credential_label: None,
        auth_hint: None,
    };
    let auth = ProviderOption {
        provider_id: "codex".into(),
        provider_label: "Codex".into(),
        authorized: true,
        current: false,
        uses_endpoint_auth_form: false,
    };
    let mut add = |name: &str, kind: ModalKind| cases.push((name.to_string(), kind));
    add(
        "UnauthorizeProviderPicker",
        ModalKind::Picker(P::UnauthorizeProviderPicker {
            offset: Default::default(),
            providers: vec![auth],
            query: String::new(),
            cursor: 0,
        }),
    );
    add("History", ModalKind::Picker(P::History(Default::default())));
    add(
        "PromptHistory",
        ModalKind::Picker(P::PromptHistory {
            query: Default::default(),
            cursor: 0,
        }),
    );
    #[cfg(unix)]
    add(
        "RewindPicker",
        ModalKind::Picker(P::RewindPicker {
            checkpoints: vec![
                (31, "Fix tabs in the parser".into()),
                (28, "Check the parser".into()),
            ],
            cursor: 0,
        }),
    );
    #[cfg(unix)]
    add(
        "ForkPicker",
        ModalKind::Picker(P::ForkPicker {
            checkpoints: vec![
                (31, "Fix tabs in the parser".into()),
                (28, "Check the parser".into()),
            ],
            cursor: 0,
            isolated: false,
        }),
    );
    add(
        "BudgetWarning",
        ModalKind::Picker(P::BudgetWarning {
            submission: Box::new(ResolvedSubmission {
                route: SubmissionRoute::Composer("Run tests".into()),
                content: base.composer.submission(),
            }),
            usage: crate::run_budget::SessionBudgetUsage {
                turns: 9,
                turn_limit: Some(10),
                ..Default::default()
            },
            cursor: 0,
        }),
    );
    for (name, m) in [
        (
            "AgentBrowser",
            M::AgentBrowser {
                rows: vec![],
                cursor: 0,
            },
        ),
        (
            "ProviderManager",
            M::ProviderManager {
                rows: vec![row.clone()],
                cursor: 0,
                filter: String::new(),
                searching: false,
                offset: Default::default(),
            },
        ),
        (
            "ProviderDetail",
            M::ProviderDetail {
                detail: Box::new(crate::tui::provider_manager::build_provider_detail(
                    &row,
                    None,
                    vec!["parser-small".into(), "parser-large".into()],
                    vec![row.clone()],
                    0,
                    String::new(),
                )),
            },
        ),
        (
            "SkillManager",
            M::SkillManager {
                rows: vec![],
                cursor: 0,
            },
        ),
        (
            "MemoryManager",
            M::MemoryManager {
                rows: vec![crate::memory::entry::MemoryEntry {
                    tier: MemoryAddWizardState::default().tier,
                    entry_type: MemoryAddWizardState::default().entry_type,
                    enabled: true,
                    name: "parser-tests".into(),
                    description: "Parser tests".into(),
                    body: "Run cargo test parser before submitting an edit.".into(),
                    created: "2026-12-22".into(),
                    updated: "2026-12-22".into(),
                    path: "parser-tests.md".into(),
                    content_hash: String::new(),
                }],
                cursor: 0,
            },
        ),
        (
            "PermissionsManager",
            M::PermissionsManager {
                rows: vec![crate::tui::permissions_manager::PermissionRuleRow {
                    lane: crate::tui::permissions_manager::RuleLane::Bash,
                    source: crate::permissions::RuleSource::Project,
                    pattern: "cargo test --locked".into(),
                    permission: crate::permissions::Permission::Allow,
                    id: Some(3),
                }],
                cursor: 0,
                filter: String::new(),
                searching: false,
            },
        ),
        (
            "Settings",
            M::Settings {
                rows: vec![],
                cursor: 0,
            },
        ),
        (
            "McpServers",
            M::McpServers {
                rows: vec![crate::tui::mcp::McpServerRow {
                    name: "tracker".into(),
                    state: crate::tui::mcp::McpServerStateKind::Enabled,
                    state_label: "enabled".into(),
                    state_detail: None,
                    source: "project".into(),
                    capabilities: vec!["read".into()],
                    batching: "serial".into(),
                    risk: "read".into(),
                    detail: "Issue tracker".into(),
                    tools: vec![crate::tui::mcp::McpToolRow {
                        name: "list_issues".into(),
                        description: "Show open project issues".into(),
                    }],
                }],
                cursor: 0,
            },
        ),
        ("SandboxStatus", M::SandboxStatus { cursor: 0 }),
        (
            "Doctor",
            M::Doctor {
                report: Box::new(crate::doctor::DoctorReport {
                    schema_version: 1,
                    bonsai_version: "0.9.1",
                    os: "macos",
                    arch: "aarch64",
                    summary: crate::doctor::DoctorSummary {
                        passed: 1,
                        warnings: 1,
                        failed: 0,
                    },
                    checks: vec![
                        crate::doctor::DoctorCheck {
                            id: "workspace",
                            label: "Workspace",
                            status: crate::doctor::DoctorStatus::Pass,
                            summary: "Project available".into(),
                            next_action: None,
                        },
                        crate::doctor::DoctorCheck {
                            id: "provider",
                            label: "Provider",
                            status: crate::doctor::DoctorStatus::Warning,
                            summary: "No provider is authorized".into(),
                            next_action: Some("Open /authorize".into()),
                        },
                    ],
                }),
                cursor: 0,
            },
        ),
        (
            "PeerList",
            M::PeerList {
                peers: vec![crate::peer::PeerOverview {
                    id: crate::storage::SessionId::from_raw(42),
                    title: "Audit parser".into(),
                    working: true,
                    execution_space: Default::default(),
                    waiting_on_peer: false,
                    peer_waiting_on_you: false,
                    claims: vec!["src/parser.rs".into()],
                    changed_files: vec![],
                }],
                cursor: 0,
            },
        ),
        (
            "SubtaskList",
            M::SubtaskList {
                subtasks: vec![subagent_snapshot("sub-1", "reviewer", 4)],
                cursor: 0,
                pane: crate::tui::event::SubtaskListPane::List,
            },
        ),
        (
            "SubtaskList-Detail",
            M::SubtaskList {
                subtasks: vec![subagent_snapshot("sub-1", "reviewer", 4)],
                cursor: 0,
                pane: crate::tui::event::SubtaskListPane::Detail,
            },
        ),
    ] {
        add(name, ModalKind::Manager(m));
    }
    for step in [O::Provider, O::Safety] {
        add(
            &format!("Onboarding-{step:?}"),
            ModalKind::Wizard(W::Onboarding { step, cursor: 0 }),
        );
    }
    for step in [L::Setup, L::SelectModels, L::Metadata, L::Review] {
        let state = LocalModelWizardState {
            step,
            provider_id: "grove".into(),
            display_name: "Grove".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            models: vec![crate::tui::local_model_wizard::LocalModelWizardModel {
                remote_model: "parser-small".into(),
                display_name: None,
                selected: true,
                context_window: "32768".into(),
                output_limit: "4096".into(),
                tool_call: true,
            }],
            ..Default::default()
        };
        add(
            &format!("LocalModelWizard-{step:?}"),
            ModalKind::Wizard(W::LocalModelWizard {
                state: Box::new(state),
            }),
        );
    }
    for step in [A::Details, A::Tools, A::Prompt, A::Review] {
        let mut state = AgentComposerState::new();
        state.step = step;
        state.name.set_text("parser-review".into());
        state
            .description
            .set_text("Review parser changes and report failing tests.".into());
        state
            .prompt
            .set_text("Read the diff. Check spaces, tabs and empty values.".into());
        add(
            &format!("AgentComposer-{step:?}"),
            ModalKind::Wizard(W::AgentComposer {
                state: Box::new(state),
            }),
        );
    }
    for step in [Y::Details, Y::Body, Y::Review] {
        let mut state = MemoryAddWizardState {
            step,
            description: "Parser tests".into(),
            ..Default::default()
        };
        state
            .body
            .set_text("Run cargo test parser before submitting an edit.".into());
        add(
            &format!("MemoryAddWizard-{step:?}"),
            ModalKind::Wizard(W::MemoryAddWizard {
                state: Box::new(state),
            }),
        );
    }
    add(
        "ProviderRemove",
        ModalKind::Confirm(C::ProviderRemove {
            connection_id: "work".into(),
            display_name: "Work".into(),
            disable_builtin: false,
        }),
    );
    add(
        "ProviderRemove-disable",
        ModalKind::Confirm(C::ProviderRemove {
            connection_id: "work".into(),
            display_name: "Work".into(),
            disable_builtin: true,
        }),
    );
    for (name, d) in [
        (
            "PlainText",
            D::PlainText {
                title: "Report",
                lines: vec!["Parser tests passed.".into()],
            },
        ),
        ("SavedSearch", D::SavedSearch(Default::default())),
        ("PlanFindingDetail", D::PlanFindingDetail { index: 0 }),
        (
            "BusyCommand",
            D::BusyCommand {
                input: "/model".into(),
                rows: vec![
                    BusyCommandRow::queue(),
                    BusyCommandRow::open_read_only(),
                    BusyCommandRow::cancel_current_run(),
                    BusyCommandRow::dismiss(),
                ],
                cursor: 0,
            },
        ),
        (
            "SandboxEscalationPrompt",
            D::SandboxEscalationPrompt {
                request_id: 7,
                command: "cargo test --locked".into(),
                origin: None,
                kind: crate::interaction::SandboxEscalationKind::SandboxOnly,
            },
        ),
        (
            "ExtensionToolPrompt",
            D::ExtensionToolPrompt {
                request_id: 7,
                id: "list_issues".into(),
                server: "tracker".into(),
                capabilities: vec!["read".into()],
                args_preview: r#"{"project":"grove"}"#.into(),
            },
        ),
        (
            "HookTrustPrompt",
            D::HookTrustPrompt {
                request_id: 7,
                name: "lint".into(),
                event: "after_edit".into(),
                action_kind: "command".into(),
                action_preview: "cargo fmt --check".into(),
            },
        ),
        (
            "Refresh",
            D::Refresh {
                sources: vec![],
                cursor: 0,
                generation: 1,
            },
        ),
    ] {
        add(name, ModalKind::Detail(d));
    }
    let hist = crate::storage::HistoryEntry {
        project: 1,
        path: "/work/grove".into(),
        agent: crate::storage::HistoryAgent {
            id: 12,
            title: "Fix the tab case".into(),
            model: "mock-model".into(),
            working: false,
            completion_status: Some("incomplete".into()),
            task_ended_at_ms: None,
            checks_failed: true,
            updated_at_ms: current_time_ms(),
        },
    };
    for (name, project, confirming) in [
        ("History-Projects", None, false),
        ("History-Tasks", Some(0), false),
        ("History-Confirm", Some(0), true),
        ("History-Clear", None, true),
    ] {
        add(
            name,
            ModalKind::Picker(P::History(crate::tui::event::HistoryPicker {
                projects: crate::tui::session_picker::history_projects(vec![hist.clone()]),
                project,
                confirming,
                ..Default::default()
            })),
        );
    }
    add(
        "QuestionPrompt-Multi",
        ModalKind::Detail(D::QuestionPrompt {
            reveal_cursor: true,
            request_id: 77,
            prompt: "Which inputs must keep their spacing?".into(),
            header: Some("Parser rules".into()),
            options: ["Quoted strings", "File names", "Markdown blocks"]
                .into_iter()
                .map(|label| crate::interaction::QuestionOption {
                    label: label.into(),
                    description: "Preserve all whitespace".into(),
                    preselected: false,
                })
                .collect(),
            multiple: true,
            origin: None,
            cursor: 1,
            selected: vec![true, false, false],
        }),
    );
    for tab in UsageTab::ALL {
        let d = usage_fixture();
        add(
            &format!("UsageDashboard-{tab:?}"),
            ModalKind::Detail(D::UsageDashboard {
                dashboard: Box::new(d),
                tab,
            }),
        );
    }
    let session = app_with_modal(ModalKind::Detail(D::Help));
    for (name, start) in [
        ("Work", crate::tui::inspect::Start::Work),
        ("Find", crate::tui::inspect::Start::Find),
    ] {
        add(
            name,
            ModalKind::Detail(D::Inspect(Box::new(crate::tui::inspect::Inspection::new(
                &session, start, None,
            )))),
        );
    }
    let mut surfaces = cases
        .iter()
        .map(|(_, k)| surface_name(k))
        .collect::<std::collections::BTreeSet<_>>();
    // These have their own fixtures with backing transcript data below.
    surfaces.extend(["BlockDetail", "ToolDetail", "DiffPreview"]);
    assert_eq!(
        surfaces.len(),
        60 + 2 * usize::from(cfg!(unix)),
        "{surfaces:?}"
    );
    let mut missing = Vec::new();
    for (width, height) in [(50, 16), (64, 16), (80, 24), (104, 26), (140, 40), (40, 10)] {
        let area = Rect::new(0, 0, width, height);
        let mut dump = |name: &str, b: ratatui::buffer::Buffer| {
            let text = (0..height)
                .map(|y| row_text(&b, y))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!text.trim().is_empty(), "{name} {width}x{height}");
            if name != "PlanView" && !text.contains("Esc") {
                missing.push(format!("{name}@{width}"));
            }
            if std::env::var_os("BONSAI_CAPTURE_TEST_GRIDS").is_some() {
                let folder = std::path::Path::new("target/tui-review");
                std::fs::create_dir_all(folder).unwrap();
                std::fs::write(folder.join(format!("{name}-{width}.txt")), text).unwrap();
            }
        };
        for (name, k) in &cases {
            dump(name, render_kind_to_buffer(area, k.clone()));
        }
        let mut app = AppState::new(
            "codex",
            "mock-model".into(),
            "grove".into(),
            Some("main".into()),
        );
        app.plan.edit().set_title("Fix parser whitespace");
        app.plan.edit().add_phase("Reproduce");
        app.plan.edit().add_phase("Correct");
        app.plan
            .edit()
            .add_task_to_phase("Reproduce", "Cover spaces and tabs")
            .unwrap();
        app.plan
            .edit()
            .add_task_to_phase("Correct", "Update parse_name")
            .unwrap();
        app.plan.edit().add_finding(crate::plan::Finding {
            severity: crate::plan::Severity::Major,
            file: Some("src/parser.rs".into()),
            line: Some(42),
            issue: "Trailing tabs stay in the name".into(),
            required_fix: "Remove surrounding whitespace".into(),
            acceptance_tests: vec!["Keep spaces inside names".into()],
            source_ids: vec!["call-1".into()],
            task: None,
            resolved: false,
        });
        app.reduce(crate::tui::event::AppAction::Core(
            crate::tui::event::CoreAction::SetView(crate::tui::event::View::Plan),
        ));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| crate::tui::view::draw(f, &app)).unwrap();
        dump("PlanView", terminal.backend().buffer().clone());
        app.modal = Some(ModalKind::Detail(D::PlanFindingDetail { index: 0 }));
        dump("PlanFindingDetail-Full", render_app_to_buffer(area, &app));
        dump(
            "Context-Wire",
            render_context_wire_expanded_to_buffer(area, context_report_with_wire_preview(), &[]),
        );
        dump(
            "Context-Turns",
            render_context_turns_expanded_to_buffer(area, context_report_with_usage_turns(), &[]),
        );
        dump(
            "BlockDetail",
            render_block_detail_to_buffer(
                area,
                "The parser accepts spaces but fails when a name ends in a tab.",
                0,
            ),
        );
        dump(
            "ToolDetail",
            render_tool_detail_to_buffer(
                area,
                "1: fn parse_name(value: &str) -> &str {\n2:     value.trim()\n3: }",
                0,
            ),
        );
        dump(
            "DiffPreview",
            render_diff_preview_to_buffer(area, file_diff_with_wide_line("last", 72), 0),
        );
    }
    assert!(missing.is_empty(), "Missing escape hint: {missing:?}");
}

#[test]
fn edit_approval_shows_the_change_and_requires_a_visible_fresh_decision() {
    use crate::tui::event::{PendingConfirmation, PromptDecision, PromptFamily};
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = app_with_modal(ModalKind::Detail(DetailModal::PermissionPrompt{
        scope:crate::interaction::ApprovalScope::Files,
        request_id:23,
        origin:None,
        command:"edit: src/parser.rs [workspace-write]\n\n[Diff preview] +1 -1\ndiff --bonsai modified src/parser.rs\n--- src/parser.rs\n+++ src/parser.rs\n@@ -1 +1 @@\n-old value\n+new value".into(),
    }));
    let area = Rect::new(0, 0, 64, 16);
    let frame = |app: &AppState, area: Rect| {
        let b = render_app_to_buffer(area, app);
        (0..area.height)
            .map(|y| row_text(&b, y))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let text = frame(&app, area);
    for marker in [
        "-old value",
        "+new value",
        "src/parser.rs",
        "A/Enter",
        "D/Esc",
        "P always allow in this project",
        "N always deny in this project",
    ] {
        assert!(text.contains(marker), "missing {marker}: {text}");
    }
    app.modal_ui.confirmation = Some(PendingConfirmation::Project {
        family: PromptFamily::Permission,
        decision: PromptDecision::AllowProject,
        request: 23,
    });
    let short = Rect::new(0, 0, 40, 8);
    app.modal_ui.decision_obscured = decision_obscured(&app, short);
    assert!(frame(&app, short).contains("Esc back"));
    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(matches!(map_key(y, &app), KeyIntent::Noop));
    app.modal_ui.decision_obscured = decision_obscured(&app, area);
    let text = frame(&app, area);
    assert!(text.contains("Y save project allow rule") && text.contains("Esc back"));
    assert!(!text.contains("A/Enter"));
    assert!(matches!(map_key(y, &app), KeyIntent::Action(_)));
}

#[test]
fn soft_breaks_preserve_text_and_pointer_positions() {
    let output = Line::from("1: 01 | 012345678901234567890123456789");
    let digits = prewrap_body(std::slice::from_ref(&output), None, 20);
    assert!(digits[0].to_string().contains("01 | 0123456789"));
    assert_eq!(
        digits.iter().map(ToString::to_string).collect::<String>(),
        output.to_string()
    );
    let line = Line::from("one two 三四");
    let wrapped = prewrap_body(std::slice::from_ref(&line), None, 6);
    assert_eq!(wrapped[0].to_string(), "one ");
    assert_eq!(
        wrapped.iter().map(ToString::to_string).collect::<String>(),
        line.to_string()
    );
    let body = Rect::new(0, 0, 6, 5);
    assert_eq!(
        modal_resolve_position(0, 1, std::slice::from_ref(&line), 0, body),
        Some(4)
    );
    assert_eq!(modal_resolve_position(1, 1, &[line], 1, body), Some(8));
}

fn usage_fixture() -> crate::storage::UsageDashboard {
    crate::storage::UsageDashboard {
        today: crate::storage::LocalToday {
            day: "2026-12-22".into(),
            julian_day: 2461397,
            weekday: 2,
        },
        days: vec![],
        models: vec![],
        top_sessions: vec![],
        session_stats: Default::default(),
        projects: vec![],
        status_counts: vec![],
        task_outcome_counts: vec![],
        tools: vec![],
        self_review: Default::default(),
        quality_evidence: Default::default(),
        inspection: Default::default(),
        runtime: Default::default(),
        lifetime: Default::default(),
    }
}

#[test]
fn usage_keeps_each_tab_position_without_inventing_a_total() {
    use crate::tui::event::{AppAction, ModalAction, UsageTab};
    let mut dashboard = usage_fixture();
    dashboard.lifetime.unknown_cost_sessions = 1;
    dashboard.lifetime.cost_micros = 1_000_000;
    let mut app = app_with_modal(ModalKind::Detail(DetailModal::UsageDashboard {
        tab: UsageTab::Cost,
        dashboard: Box::new(dashboard),
    }));
    let area = Rect::new(0, 0, 64, 16);
    let b = render_app_to_buffer(area, &app);
    let text = (0..area.height)
        .map(|row| row_text(&b, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("unknown") && text.contains("Priced subtotal"),
        "{text}"
    );
    assert!(text.contains("Unpriced sessions 1"), "{text}");
    assert_eq!(approximate_cost(0, 0), "$0");
    assert_eq!(approximate_cost(0, 1), "unknown");
    app.modal_ui.modal_scroll = 8;
    app.reduce(AppAction::Modal(ModalAction::UsageDashboardCycleTab(1)));
    assert_eq!(app.modal_ui.modal_scroll, 0);
    app.modal_ui.modal_scroll = 2;
    app.reduce(AppAction::Modal(ModalAction::UsageDashboardSelectTab(
        UsageTab::Cost,
    )));
    assert_eq!(app.modal_ui.modal_scroll, 8);
}

#[test]
fn long_wizard_review_keeps_the_last_line_reachable() {
    use crate::tui::memory_manager::{MemoryAddWizardState, MemoryWizardStep};
    let mut state = MemoryAddWizardState {
        step: MemoryWizardStep::Review,
        ..Default::default()
    };
    state
        .body
        .set_text(format!("{}END OF REVIEW", "wide 界字 line\n".repeat(36)));
    let mut app = app_with_modal(ModalKind::Wizard(WizardModal::MemoryAddWizard {
        state: Box::new(state),
    }));
    for (width, height) in [(50, 16), (104, 26), (140, 40)] {
        let area = Rect::new(0, 0, width, height);
        let last = max_modal_scroll(&app, area).unwrap();
        assert!(last > 0);
        app.modal_ui.modal_scroll = last;
        let b = render_app_to_buffer(area, &app);
        let text = (0..height)
            .map(|row| row_text(&b, row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("END OF REVIEW") && text.contains("Esc cancel"),
            "{text}"
        );
    }
}

fn publish_review(preview: crate::finish::PublishPreview) -> AppState {
    use crate::tui::finish::{FinishForm, FinishUpdate, PublishTarget};
    let mut form = FinishForm::loading(1, "Checking where to push…");
    form.update(FinishUpdate::Destination(Box::new(Ok(PublishTarget(
        preview,
    )))));
    app_with_modal(ModalKind::Picker(PickerModal::Finish(Box::new(form))))
}

#[test]
fn draft_review_pages_through_the_whole_draft_after_resize() {
    use crate::tui::event::{AppAction, ModalAction, ScrollAction};
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut preview = crate::tui::finish::tests::destination();
    preview.title = format!("{} title-end", "review 界 ".repeat(20));
    preview.body = format!(
        "{} first-end\n\n{}Closes #380\nIntegration tests failed",
        "review 🦀 ".repeat(30),
        "next\n".repeat(28)
    );
    let mut app = publish_review(preview);
    let scroll = |app: &mut AppState, area, code| {
        let KeyIntent::Action(action @ AppAction::Scroll(ScrollAction::ScrollModal(_))) =
            map_key(key(code), app)
        else {
            panic!("{code:?} should only scroll");
        };
        app.reduce(action);
        app.modal_ui.modal_scroll = modal_scroll_position(app, area).unwrap();
    };

    for (width, height) in [(40, 10), (80, 16), (120, 38), (160, 38)] {
        let area = Rect::new(0, 0, width, height);
        render_app_to_buffer(area, &app);
        scroll(&mut app, area, KeyCode::Home);
        assert_eq!(app.modal_ui.modal_scroll, 0);
        scroll(&mut app, area, KeyCode::Down);
        assert_eq!(app.modal_ui.modal_scroll, 1);
        scroll(&mut app, area, KeyCode::Up);
        assert_eq!(app.modal_ui.modal_scroll, 0);
        let last = max_modal_scroll(&app, area).unwrap();
        let mut seen = String::new();
        loop {
            let screen = buffer_text(&render_app_to_buffer(area, &app));
            assert!(
                screen.contains("Up/Down scroll") && screen.contains("PgUp/PgDn"),
                "{screen}"
            );
            assert!(
                screen.contains("Y push") && screen.contains("Esc not now"),
                "{screen}"
            );
            seen.push_str(&screen);
            let before = app.modal_ui.modal_scroll;
            if before == last {
                break;
            }
            let height = app.modal_ui.modal_body_rect.get().unwrap().height;
            scroll(&mut app, area, KeyCode::PageDown);
            assert!((before + 1..=before + height).contains(&app.modal_ui.modal_scroll));
        }
        for marker in [
            "feat/add-x",
            "title-end",
            "first-end",
            "Closes #380",
            "Integration tests failed",
            "Commits",
        ] {
            assert!(
                seen.contains(marker),
                "missing {marker} at {width}×{height}"
            );
        }
        scroll(&mut app, area, KeyCode::PageUp);
        assert!(app.modal_ui.modal_scroll < last);
        scroll(&mut app, area, KeyCode::End);
        assert_eq!(app.modal_ui.modal_scroll, last);
        assert!(matches!(
            map_key(key(KeyCode::Enter), &app),
            KeyIntent::Noop
        ));
        assert!(matches!(
            map_key(key(KeyCode::Esc), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }
}

#[test]
fn draft_review_edits_from_the_last_page_and_only_approves_the_reviewed_payload() {
    use crate::tui::event::{AppAction, EffectAction};
    use crate::tui::finish::{FinishEffect, FinishInput};
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut preview = crate::tui::finish::tests::destination();
    preview.body = format!("{}\n\nCloses #380", "line\n".repeat(18));
    let mut app = publish_review(preview.clone());
    let area = Rect::new(0, 0, 40, 10);
    app.modal_ui.modal_scroll = max_modal_scroll(&app, area).unwrap();
    let input = |app: &mut AppState, code| {
        let KeyIntent::Action(AppAction::Effect(EffectAction::Finish(input))) =
            map_key(key(code), app)
        else {
            panic!("expected form key {code:?}");
        };
        let Some(ModalKind::Picker(PickerModal::Finish(form))) = &mut app.modal else {
            panic!()
        };
        form.input(input)
    };
    assert_eq!(input(&mut app, KeyCode::Char('e')), None);
    assert_eq!(input(&mut app, KeyCode::Char('Y')), None);
    let text = buffer_text(&render_app_to_buffer(area, &app));
    assert!(
        text.contains("feat: add xY▏") && !text.contains("Y push"),
        "{text}"
    );
    assert_eq!(input(&mut app, KeyCode::Enter), None);
    let tiny = Rect::new(0, 0, 40, 9);
    app.modal_ui.decision_obscured = decision_obscured(&app, tiny);
    assert!(matches!(
        map_key(key(KeyCode::Char('Y')), &app),
        KeyIntent::Noop
    ));

    let roomy = Rect::new(0, 0, 120, 54);
    app.modal_ui.decision_obscured = decision_obscured(&app, roomy);
    app.modal_ui.modal_scroll = modal_scroll_position(&app, roomy).unwrap();
    let text = buffer_text(&render_app_to_buffer(roomy, &app));
    assert!(
        text.contains("feat: add xY") && text.contains("Closes #380"),
        "{text}"
    );
    assert!(text.contains("ada/project, into main"));
    assert!(matches!(
        map_key(key(KeyCode::Char('Y')), &app),
        KeyIntent::Action(AppAction::Effect(EffectAction::Finish(
            FinishInput::Publish
        )))
    ));
    let Some(FinishEffect::Publish(payload)) = input(&mut app, KeyCode::Char('Y')) else {
        panic!()
    };
    assert_eq!(payload.title, "feat: add xY");
    assert_eq!(payload.body, preview.body);
    assert_eq!(payload.branch, preview.branch);
    assert_eq!(payload.revision, preview.revision);
}

#[test]
fn draft_review_keeps_short_and_blocked_destinations_clear() {
    use crate::tui::finish::FinishInput;
    let mut preview = crate::tui::finish::tests::destination();
    preview.body = "Closes #380".into();
    let area = Rect::new(0, 0, 100, 30);
    let app = publish_review(preview.clone());
    let text = buffer_text(&render_app_to_buffer(area, &app));
    assert!(text.contains("Closes #380") && text.contains("Y push"));
    assert!(!text.contains("PgUp/PgDn"));
    preview.blocked = Some("Cannot push here.".into());
    let mut app = publish_review(preview);
    let text = buffer_text(&render_app_to_buffer(area, &app));
    assert!(text.contains("Cannot push here.") && text.contains("Esc close"));
    assert!(
        !text.contains("Y push") && !text.contains("press Y"),
        "{text}"
    );
    let Some(ModalKind::Picker(PickerModal::Finish(form))) = &mut app.modal else {
        panic!()
    };
    assert_eq!(form.input(FinishInput::Publish), None);
}
