//! Questions and permission prompts.

use super::*;

#[test]
fn question_move_keeps_selected_option_visible_in_compact_modal() {
    let mut app = app();
    let options = (0..16)
        .map(|idx| QuestionOption {
            label: format!("Option {idx} with a long label that wraps on compact widths"),
            description: format!(
                "Description {idx} also wraps so every choice consumes several rows"
            ),
            preselected: false,
        })
        .collect::<Vec<_>>();
    app.modal = Some(ModalKind::Detail(
        crate::tui::event::DetailModal::QuestionPrompt {
            reveal_cursor: false,
            request_id: 1,
            prompt: "Pick one".to_string(),
            header: Some("Need input".to_string()),
            options,
            multiple: false,
            origin: None,
            cursor: 0,
            selected: vec![false; 16],
        },
    ));

    for _ in 0..12 {
        app.reduce(AppAction::Modal(ModalAction::QuestionMove(1)));
    }
    assert!(app.question_visibility_pending());

    let area = Rect::new(0, 0, 80, 18);
    clamp_scrolls(&mut app, area);

    assert!(
        app.modal_ui.modal_scroll > 0,
        "moving to a lower option should scroll the compact question body"
    );
    assert!(!app.question_visibility_pending());

    let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        prompt,
        origin,
        options,
        multiple,
        cursor,
        ..
    })) = app.modal.as_ref()
    else {
        panic!("question modal should still be open");
    };
    let modal_area = crate::tui::widgets::modal::question_prompt_area(
        area,
        prompt,
        origin.as_deref(),
        options,
        *multiple,
    );
    let metrics = crate::tui::widgets::modal::question_prompt_metrics(
        modal_area,
        prompt,
        origin.as_deref(),
        options,
        *multiple,
        *cursor,
    );
    let visible_bottom = app
        .modal_ui
        .modal_scroll
        .saturating_add(metrics.body_height);
    assert!(
        metrics.selected_end <= visible_bottom,
        "selected option bottom should stay visible"
    );
}

#[test]
fn question_move_keeps_last_option_visible_in_tiny_modal() {
    let mut app = app();
    let options = (0..20)
        .map(|idx| QuestionOption {
            label: format!("Option {idx}"),
            description: format!("Description {idx}"),
            preselected: false,
        })
        .collect::<Vec<_>>();
    app.modal = Some(ModalKind::Detail(
        crate::tui::event::DetailModal::QuestionPrompt {
            reveal_cursor: false,
            request_id: 1,
            prompt: "Pick one".to_string(),
            header: Some("Need input".to_string()),
            options,
            multiple: false,
            origin: None,
            cursor: 0,
            selected: vec![false; 20],
        },
    ));

    // Move all the way to the last option in a very short terminal.
    for _ in 0..19 {
        app.reduce(AppAction::Modal(ModalAction::QuestionMove(1)));
    }
    assert!(app.question_visibility_pending());

    let area = Rect::new(0, 0, 60, 10);
    clamp_scrolls(&mut app, area);

    let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        prompt,
        origin,
        options,
        multiple,
        cursor,
        ..
    })) = app.modal.as_ref()
    else {
        panic!("question modal should still be open");
    };
    let modal_area = crate::tui::widgets::modal::question_prompt_area(
        area,
        prompt,
        origin.as_deref(),
        options,
        *multiple,
    );
    let metrics = crate::tui::widgets::modal::question_prompt_metrics(
        modal_area,
        prompt,
        origin.as_deref(),
        options,
        *multiple,
        *cursor,
    );
    let visible_bottom = app
        .modal_ui
        .modal_scroll
        .saturating_add(metrics.body_height);
    assert!(
        metrics.selected_end <= visible_bottom,
        "last option (end {}) should stay visible above viewport bottom {}; scroll={}",
        metrics.selected_end,
        visible_bottom,
        app.modal_ui.modal_scroll
    );
    assert!(
        app.modal_ui.modal_scroll > 0,
        "scrolling to the last option should advance modal_scroll past 0"
    );
}

#[test]
fn interaction_requests_wait_while_permission_prompt_is_open() {
    let mut app = app();
    let (tx, mut rx) = mpsc::unbounded_channel();
    tx.send(InteractionRequest::Permission {
        scope: crate::interaction::ApprovalScope::ExactCommand,
        request_id: 1,
        command: "sleep 1".to_string(),
        origin: None,
    })
    .expect("first permission request should enqueue");
    tx.send(InteractionRequest::Permission {
        scope: crate::interaction::ApprovalScope::ExactCommand,
        request_id: 2,
        command: "sleep 2".to_string(),
        origin: None,
    })
    .expect("second permission request should enqueue");

    apply_interaction_request(&mut app, &mut rx);
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt { request_id: 1, .. }
        ))
    ));

    apply_interaction_request(&mut app, &mut rx);
    assert!(
        matches!(
            app.modal,
            Some(ModalKind::Detail(
                crate::tui::event::DetailModal::PermissionPrompt { request_id: 1, .. }
            ))
        ),
        "an active permission prompt must not be replaced by the next queued request"
    );

    app.modal = None;
    apply_interaction_request(&mut app, &mut rx);
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt { request_id: 2, .. }
        ))
    ));
}

#[tokio::test]
async fn deny_and_explain_only_answers_the_active_request() {
    use crate::interaction::{ApprovalScope, InteractionOutcome, PermissionDecision};
    use crate::tool::{AuthorizationCallContext, with_authorization_call_context};
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    let dir = tempfile::tempdir().unwrap();
    let (storage, mut id) = storage_with_active_session(dir.path()).await;
    let (tx, _) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(tx.clone());
    let mut deps = runtime_action_deps(&storage, dir.path(), id, Default::default(), tx);
    let (service, mut rx) = InteractionService::new();
    Arc::get_mut(&mut deps).unwrap().interaction = Arc::new(service);
    let mut state = PersistenceCommandState {
        current_session_id: &mut id,
        signatures: &mut zero_signatures(),
    };
    let ask = |name: &'static str| {
        with_authorization_call_context(
            AuthorizationCallContext::new(name.into(), Arc::new(NullSink)),
            deps.interaction
                .request(move |request_id| InteractionRequest::Permission {
                    scope: ApprovalScope::SuggestedFamily("Same command"),
                    request_id,
                    command: name.into(),
                    origin: None,
                }),
        )
    };
    let mut first = std::pin::pin!(ask("first"));
    let mut second = std::pin::pin!(ask("second"));
    assert!(futures::poll!(first.as_mut()).is_pending());
    assert!(futures::poll!(second.as_mut()).is_pending());
    let mut app = app();
    let press = |app: &AppState, code| map_key(KeyEvent::new(code, KeyModifiers::NONE), app);
    assert!(apply_interaction_request(&mut app, &mut rx));
    let KeyIntent::Action(begin) = press(&app, KeyCode::Char('e')) else {
        panic!("E should open the explanation field");
    };
    app.reduce(begin);
    assert!(!apply_interaction_request(&mut app, &mut rx));
    let paste = |app: &mut AppState, text: &str| {
        handle_paste_event(
            text.into(),
            app,
            &mut None,
            &deps.registry,
            &deps.model_catalog,
        );
    };
    for invalid in ["allow\ny", "a\u{2028}b", &"x".repeat(513)] {
        paste(&mut app, invalid);
        assert!(matches!(press(&app, KeyCode::Enter), KeyIntent::Noop));
    }
    paste(&mut app, "Show patch ");
    for ch in "yaspmdnfq".chars() {
        let KeyIntent::Action(edit) = press(&app, KeyCode::Char(ch)) else {
            panic!("shortcut leaked from editor");
        };
        app.reduce(edit);
    }
    let repeat = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
    assert!(matches!(map_key(repeat, &app), KeyIntent::Noop));
    let KeyIntent::Action(send) = press(&app, KeyCode::Enter) else {
        panic!("Enter should submit");
    };
    assert!(matches!(
        handle_runtime_action(send.clone(), &mut app, &mut tasks, deps.clone(), &mut state).await,
        RuntimeActionResult::Handled
    ));
    assert!(app.modal.is_none() && app.modal_ui.confirmation.is_none());
    let (answer, denial) = tokio::time::timeout(Duration::from_secs(2), first)
        .await
        .unwrap();
    assert!(matches!(
        answer,
        Ok(InteractionOutcome::Permission(PermissionDecision::Deny))
    ));
    assert_eq!(
        denial.unwrap().explanation.as_deref(),
        Some("Show patch yaspmdnfq")
    );

    assert!(apply_interaction_request(&mut app, &mut rx));
    handle_runtime_action(send, &mut app, &mut tasks, deps.clone(), &mut state).await;
    assert!(futures::poll!(second.as_mut()).is_pending());
    let KeyIntent::Action(deny) = press(&app, KeyCode::Char('D')) else {
        panic!("D should remain an immediate denial");
    };
    handle_runtime_action(deny, &mut app, &mut tasks, deps.clone(), &mut state).await;
    let (answer, denial) = tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .unwrap();
    assert!(matches!(
        answer,
        Ok(InteractionOutcome::Permission(PermissionDecision::Deny))
    ));
    assert!(denial.unwrap().explanation.is_none());
}

#[tokio::test]
async fn custom_question_keeps_a_typed_answer_and_note_separate_from_the_draft() {
    use crate::tool::{Tool, ToolOutput, question::QuestionTool};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let dir = tempfile::tempdir().unwrap();
    let (storage, mut id) = storage_with_active_session(dir.path()).await;
    let (tx, _) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(tx.clone());
    let mut deps = runtime_action_deps(&storage, dir.path(), id, Default::default(), tx);
    let (service, mut rx) = InteractionService::new();
    Arc::get_mut(&mut deps).unwrap().interaction = Arc::new(service);
    let mut state = PersistenceCommandState {
        current_session_id: &mut id,
        signatures: &mut zero_signatures(),
    };
    let tool = QuestionTool::new(deps.interaction.clone());
    let mut app = app();
    let press = |app: &AppState, code| map_key(KeyEvent::new(code, KeyModifiers::NONE), app);
    let edit = |app: &mut AppState, key| {
        let KeyIntent::Action(action) = press(app, key) else {
            panic!("expected question action for {key:?}");
        };
        app.reduce(action);
    };
    for (multiple, key, expected) in [
        (false, 2, "Custom answer: q"),
        (false, 3, "Selected: B · Note: q"),
        (true, 3, "Selected: B · Note: q"),
    ] {
        let mut answer = std::pin::pin!(tool.execute(serde_json::json!({
            "question":"Pick", "options":[{"label":"A"},{"label":"B"}], "multi_select":multiple,
            "wait_for_answer":true
        })));
        assert!(futures::poll!(answer.as_mut()).is_pending());
        assert!(apply_interaction_request(&mut app, &mut rx));
        edit(&mut app, KeyCode::Down);
        if multiple {
            edit(&mut app, KeyCode::Char(' '));
        }
        edit(&mut app, KeyCode::F(2));
        edit(&mut app, KeyCode::Char('x'));
        edit(&mut app, KeyCode::Esc);
        assert!(app.modal.is_some());
        edit(&mut app, KeyCode::F(key));
        assert!(matches!(press(&app, KeyCode::Enter), KeyIntent::Noop));
        edit(&mut app, KeyCode::Char('q'));
        assert!(!app.modal_ui.typed_at_question);
        edit(&mut app, KeyCode::Tab);
        assert!(app.modal.is_none());
        let (sender, mut pending) = mpsc::unbounded_channel();
        sender
            .send(deps.interaction.pending_questions().await.pop().unwrap())
            .unwrap();
        assert!(apply_interaction_request(&mut app, &mut pending));
        assert_eq!(app.modal_ui.question_answer.1.text, "q");
        if key == 3 {
            // Esc returns to the choices the note referred to, even after /questions.
            edit(&mut app, KeyCode::Esc);
            edit(&mut app, KeyCode::F(3));
            edit(&mut app, KeyCode::Char('q'));
        }
        let KeyIntent::Action(send) = press(&app, KeyCode::Enter) else {
            panic!("Enter should submit");
        };
        handle_runtime_action(send, &mut app, &mut tasks, deps.clone(), &mut state).await;
        let output = tokio::time::timeout(Duration::from_secs(2), answer)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(output, ToolOutput::Text(text) if text == expected));
        assert!(app.modal.is_none());
    }
}

#[test]
fn question_request_seeds_multi_select_checkboxes_from_preselected() {
    let mut app = app();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut checked = crate::interaction::QuestionOption::new("Doctor report", "diagnostics");
    checked.preselected = true;
    let unchecked = crate::interaction::QuestionOption::new("Log tail", "raw-ish, off by default");
    tx.send(InteractionRequest::Question {
        request_id: 9,
        prompt: "Include in the bundle?".to_string(),
        header: Some("Review".to_string()),
        options: vec![checked, unchecked],
        multiple: true,
        allow_custom: false,
        origin: None,
    })
    .expect("question request should enqueue");

    apply_interaction_request(&mut app, &mut rx);
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        selected, ..
    })) = &app.modal
    else {
        panic!("question modal should open");
    };
    assert_eq!(
        selected,
        &vec![true, false],
        "checkboxes must open in each option's declared default state"
    );
}

#[test]
fn web_domain_request_opens_prompt_and_waits_behind_an_open_modal() {
    let mut app = app();
    let (tx, mut rx) = mpsc::unbounded_channel();
    tx.send(InteractionRequest::WebDomain {
        request_id: 7,
        url: "https://example.com/page".to_string(),
        host: "example.com".to_string(),
        redirected_from: None,
        origin: None,
    })
    .expect("web domain request should enqueue");
    tx.send(InteractionRequest::WebDomain {
        request_id: 8,
        url: "https://other.test/".to_string(),
        host: "other.test".to_string(),
        redirected_from: Some("example.com".to_string()),
        origin: None,
    })
    .expect("second request should enqueue");

    apply_interaction_request(&mut app, &mut rx);
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::WebDomainPrompt { request_id: 7, .. }
        ))
    ));

    // A second request must not clobber the open prompt.
    apply_interaction_request(&mut app, &mut rx);
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::WebDomainPrompt { request_id: 7, .. }
        ))
    ));

    // Once answered, the redirect-hop request surfaces with its warning context.
    app.modal = None;
    apply_interaction_request(&mut app, &mut rx);
    assert!(matches!(
        &app.modal,
        Some(ModalKind::Detail(crate::tui::event::DetailModal::WebDomainPrompt { request_id: 8, redirected_from: Some(from), .. }))
            if from == "example.com"
    ));
}
