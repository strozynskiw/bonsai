//! Settings, themes and saved permissions.

use super::*;

fn runtime_action_deps_with_permissions(
    storage: &Storage,
    project_root: &std::path::Path,
    current_session_id: SessionId,
    session_store: Arc<Mutex<SessionStore>>,
    runtime_sender: mpsc::UnboundedSender<RuntimeEvent>,
    permissions: crate::permissions::PermissionManager,
    domain_permissions: crate::permissions::PermissionManager,
) -> Arc<RuntimeActionDeps> {
    let (interaction, _interaction_rx) = InteractionService::new();
    Arc::new(RuntimeActionDeps {
        interaction: Arc::new(interaction),
        runtime_sender,
        agent: test_agent(Box::new(CompleteProvider)),
        memory: None,
        yolo_mode: crate::yolo::YoloMode::new(),
        session_store,
        permissions,
        domain_permissions,
        registry: Arc::new(ProviderRegistry::default_registry()),
        model_catalog: test_model_catalog(),
        storage: storage.clone(),
        project_root: project_root.to_path_buf(),
        session_project_root: (project_root).to_path_buf(),
        active_session_id: Arc::new(Mutex::new(Some(current_session_id))),
        todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
        plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
        sink: Arc::new(NullSink),
        background_tasks: Arc::new(BackgroundTaskRegistry::new()),
        terminals: Arc::new(crate::terminal::TerminalRegistry::new()),
        peer_bus: None,
    })
}

#[tokio::test]
async fn permissions_manager_delete_removes_session_rule_and_rebuilds() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let permissions = crate::permissions::PermissionManager::memory_only();
    let domain_permissions = crate::permissions::PermissionManager::memory_only_domains();
    permissions.add_session_rule("make *", crate::permissions::Permission::Allow);
    permissions.add_session_rule("rm -rf *", crate::permissions::Permission::Deny);

    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current_session_id = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    crate::tui::runtime_actions::open_permissions_manager(
        &mut app,
        &permissions,
        &domain_permissions,
        String::new(),
        0,
    );

    let removed_pattern = match &app.modal {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::PermissionsManager {
            rows,
            ..
        })) => {
            assert_eq!(rows.len(), 2, "both session rules should be listed");
            rows[0].pattern.clone()
        }
        other => panic!("expected permissions manager, got {other:?}"),
    };

    let result = handle_runtime_action(
        AppAction::Picker(PickerAction::PermissionsManager(
            crate::tui::event::PermissionsManagerAction::Delete,
        )),
        &mut app,
        &mut tasks,
        runtime_action_deps_with_permissions(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
            permissions.clone(),
            domain_permissions.clone(),
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    // The manager rebuilt in place with the deleted rule gone.
    match &app.modal {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::PermissionsManager {
            rows,
            ..
        })) => {
            assert_eq!(rows.len(), 1);
            assert!(rows.iter().all(|row| row.pattern != removed_pattern));
        }
        other => panic!("expected permissions manager, got {other:?}"),
    }
    // And the live manager no longer carries the session rule.
    assert!(
        permissions
            .user_rules()
            .iter()
            .all(|rule| rule.pattern != removed_pattern)
    );
}

#[tokio::test]
async fn theme_picker_move_previews_and_cancel_restores_original_theme() {
    let _theme_guard = crate::tui::theme::TEST_LOCK.lock().await;
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    crate::tui::theme::set_theme("forest");
    let mut app = app();
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::ThemePicker {
            cursor: 1,
            original_theme: "forest".to_string(),
        },
    ))));

    let result = handle_runtime_action(
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
            crate::tui::event::ThemePickerAction::Move(1),
        ))),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store.clone(),
            runtime_tx.clone(),
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    assert_eq!(crate::tui::theme::current_theme_name(), "ocean");
    assert!(matches!(
        app.modal,
        Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ThemePicker { cursor: 2, .. }
        ))
    ));

    let result = handle_runtime_action(
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
            crate::tui::event::ThemePickerAction::Cancel,
        ))),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    assert_eq!(crate::tui::theme::current_theme_name(), "forest");
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn theme_picker_submit_persists_selected_theme() {
    let _theme_guard = crate::tui::theme::TEST_LOCK.lock().await;
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut saved_store = SessionStore::default();
    saved_store.ensure_provider("codex");
    saved_store.theme = "forest".to_string();
    storage
        .save_session_store_with_auth_policy(
            &saved_store,
            crate::session::SaveAuthPolicy::PreserveExisting,
        )
        .await
        .unwrap();
    let session_store = Arc::new(Mutex::new(
        SessionStore::load_with_storage(&storage).await.unwrap(),
    ));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    crate::tui::theme::set_theme("forest");
    let mut app = app();
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::ThemePicker {
            cursor: 3,
            original_theme: "forest".to_string(),
        },
    ))));

    let result = handle_runtime_action(
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
            crate::tui::event::ThemePickerAction::Submit,
        ))),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store.clone(),
            runtime_tx,
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    assert_eq!(crate::tui::theme::current_theme_name(), "paper");
    assert!(app.modal.is_none());
    assert_eq!(session_store.lock().await.theme, "paper");
    let persisted = storage
        .load_session_store_raw()
        .await
        .unwrap()
        .expect("session store should persist");
    assert_eq!(persisted.theme, "paper");
    crate::tui::theme::set_theme("forest");
}

#[tokio::test]
async fn theme_picker_follows_the_terminal_with_a_theme_for_each_side() {
    use crate::tui::event::{PickerModal, ThemePickerAction};
    use crate::tui::theme::auto::{self, Background};

    let _theme_guard = crate::tui::theme::TEST_LOCK.lock().await;
    crate::tui::theme::reset_registry_for_tests();
    auto::set_background(Some(Background::Light));
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let mut app = app();
    let dawn = crate::tui::theme::theme_index("dawn").unwrap() + 1;
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        PickerModal::ThemePicker {
            cursor: dawn,
            original_theme: "forest".to_string(),
        },
    ))));

    for (action, shown, saved) in [
        (
            ThemePickerAction::UseFor(Background::Light),
            "dawn",
            "@auto:forest/dawn",
        ),
        (
            ThemePickerAction::Move(i16::MIN),
            "dawn",
            "@auto:forest/dawn",
        ),
        (ThemePickerAction::Move(1), "forest", "@auto:forest/dawn"),
        (ThemePickerAction::Move(-1), "dawn", "@auto:forest/dawn"),
        (ThemePickerAction::Submit, "dawn", "@auto:forest/dawn"),
    ] {
        handle_runtime_action(
            AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
                action.clone(),
            ))),
            &mut app,
            &mut tasks,
            runtime_action_deps(
                &storage,
                temp_dir.path(),
                session_id,
                session_store.clone(),
                runtime_tx.clone(),
            ),
            &mut state,
        )
        .await;
        assert_eq!(
            crate::tui::theme::current_theme_name(),
            shown,
            "after {action:?}"
        );
        assert_eq!(session_store.lock().await.theme, saved, "after {action:?}");
    }

    assert!(app.modal.is_none());
    assert!(auto::set_background(Some(Background::Dark)));
    assert_eq!(crate::tui::theme::current_theme_name(), "forest");
    crate::tui::theme::reset_registry_for_tests();
}

#[tokio::test]
async fn theme_command_follows_the_terminal() {
    use crate::tui::theme::auto::{self, Background};

    let _theme_guard = crate::tui::theme::TEST_LOCK.lock().await;
    crate::tui::theme::reset_registry_for_tests();
    auto::set_background(Some(Background::Light));
    let project = tempfile::TempDir::new().unwrap();
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let mut app = app();

    for (argument, shown, saved) in [
        ("auto", "paper", "@auto:forest/paper"),
        (
            "light solarized-light",
            "solarized-light",
            "@auto:forest/solarized-light",
        ),
        ("Dark nord", "solarized-light", "@auto:nord/solarized-light"),
        ("dark", "solarized-light", "@auto:nord/solarized-light"),
        ("dark neon", "solarized-light", "@auto:nord/solarized-light"),
        ("ember", "ember", "ember"),
    ] {
        apply_theme_command(argument, &mut app, project.path(), session_store.clone()).await;
        assert_eq!(crate::tui::theme::current_theme_name(), shown, "{argument}");
        assert_eq!(auto::saved(), saved, "{argument}");
        assert_eq!(session_store.lock().await.theme, saved, "{argument}");
    }
    let errors = app
        .transcript
        .iter()
        .map(|item| format!("{item:?}"))
        .collect::<String>();
    assert!(errors.contains("Usage: /theme dark <name>"), "{errors}");
    assert!(errors.contains("Unknown theme 'neon'"), "{errors}");

    // A theme file called `auto` keeps the name it had.
    crate::tui::theme::install_custom_theme_for_tests(
        "auto",
        crate::tui::theme::ThemeSource::Project,
    );
    assert!(auto::choose("auto"));
    assert!(!auto::following());
    assert_eq!(auto::saved(), "auto");
    crate::tui::theme::reset_registry_for_tests();
}

#[tokio::test]
async fn settings_cycle_persists_serenity_and_vim_mode() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    use crate::tui::event::SettingId;
    for setting in [SettingId::Serenity, SettingId::VimMode] {
        let rows = crate::tui::settings::seed_settings_rows(&app);
        let cursor = rows
            .iter()
            .position(|row| row.id() == Some(setting))
            .expect("settings should include the row");
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor }),
        )));

        let result = handle_runtime_action(
            AppAction::Effect(EffectAction::SettingsCycle(1)),
            &mut app,
            &mut tasks,
            runtime_action_deps(
                &storage,
                temp_dir.path(),
                session_id,
                session_store.clone(),
                runtime_tx.clone(),
            ),
            &mut state,
        )
        .await;

        assert!(matches!(result, RuntimeActionResult::Handled));
    }
    assert!(app.modes.serenity_mode, "cycle should flip serenity on");
    assert!(
        storage.serenity_mode().await.unwrap(),
        "settings cycle should persist the serenity preference"
    );
    assert!(app.composer.vim_mode().is_some());
    assert!(storage.vim_mode().await.unwrap());
}

#[tokio::test]
async fn settings_cycle_saves_the_work_mode() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    let rows = crate::tui::settings::seed_settings_rows(&app);
    let cursor = rows
        .iter()
        .position(|row| row.id() == Some(crate::tui::event::SettingId::WorkMode))
        .expect("settings should include the work mode");
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor }),
    )));

    let result = handle_runtime_action(
        AppAction::Effect(EffectAction::SettingsCycle(1)),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    assert_eq!(
        app.modes.work_modes.active(),
        crate::work_mode::WorkMode::Smol
    );
    assert_eq!(
        storage.work_mode().await.unwrap(),
        crate::work_mode::WorkMode::Smol
    );
}

#[tokio::test]
async fn settings_cycle_opts_into_and_persists_a_run_budget() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    use crate::tui::event::{ManagerModal, SettingId, SettingsRow};
    let rows = crate::tui::settings::seed_settings_rows(&app);
    let budgets = rows
        .iter()
        .position(|row| {
            matches!(
                row,
                SettingsRow::Section {
                    label: "Budgets",
                    ..
                }
            )
        })
        .expect("budgets section");
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(ManagerModal::Settings {
            rows,
            cursor: budgets,
        }),
    )));
    app.reduce(AppAction::Modal(ModalAction::SettingsMove(1)));
    assert!(matches!(
        &app.modal,
        Some(ModalKind::Manager(ManagerModal::Settings { rows, cursor }))
            if matches!(rows[*cursor], SettingsRow::Section { label: "Session alerts", .. })
    ));
    app.reduce(AppAction::Modal(ModalAction::SettingsMove(-1)));
    handle_runtime_action(
        AppAction::Effect(EffectAction::SettingsActivate),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store.clone(),
            runtime_tx.clone(),
        ),
        &mut state,
    )
    .await;
    app.reduce(AppAction::Modal(ModalAction::SettingsMove(1)));

    let result = handle_runtime_action(
        AppAction::Effect(EffectAction::SettingsCycle(1)),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    assert_eq!(app.run_budget.max_turns, Some(25));
    assert_eq!(storage.run_budget().await.unwrap().max_turns, Some(25));
    assert!(matches!(
        &app.modal,
        Some(ModalKind::Manager(ManagerModal::Settings { rows, cursor }))
            if matches!(rows[budgets], SettingsRow::Section { expanded: true, .. })
                && rows[*cursor].id() == Some(SettingId::BudgetTurns)
    ));
}

#[tokio::test]
async fn settings_cycle_opts_into_and_persists_a_session_alert() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    let rows = crate::tui::settings::seed_settings_rows(&app);
    let cursor = rows
        .iter()
        .position(|row| row.id() == Some(crate::tui::event::SettingId::AlertSessionBilledTokens))
        .expect("settings should include the billed-token alert row");
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor }),
    )));

    let result = handle_runtime_action(
        AppAction::Effect(EffectAction::SettingsCycle(1)),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    assert_eq!(app.run_budget.alert_session_billed_tokens, Some(100_000));
    assert_eq!(
        storage
            .run_budget()
            .await
            .unwrap()
            .alert_session_billed_tokens,
        Some(100_000)
    );
}

#[tokio::test]
async fn theme_export_writes_starter_file_and_refuses_overwrite() {
    let _theme_guard = crate::tui::theme::TEST_LOCK.lock().await;
    crate::tui::theme::set_theme("forest");
    let project = tempfile::TempDir::new().unwrap();
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let mut app = app();

    apply_theme_command(
        "export mytheme",
        &mut app,
        project.path(),
        session_store.clone(),
    )
    .await;
    let path = project.path().join(".bonsai/themes/mytheme.toml");
    assert!(path.exists(), "export writes the theme file");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("bg ="),
        "exported file is a theme: {written}"
    );

    // A second export refuses to overwrite and leaves the file untouched.
    apply_theme_command("export mytheme", &mut app, project.path(), session_store).await;
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        written,
        "file unchanged"
    );
    crate::tui::theme::set_theme("forest");
}
