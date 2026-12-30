use super::*;
use crate::recovery::ChangeKind;

fn file(path: &str, owned: bool) -> FinishFile {
    FinishFile {
        path: path.into(),
        added: 3,
        removed: 1,
        kind: ChangeKind::Modified,
        owned,
    }
}

pub(crate) fn preview() -> FinishPreview {
    FinishPreview {
        source: FinishSource::Checkout,
        revision: "r1".into(),
        branch: Some("main".into()),
        files: vec![file("agent.rs", true), file("mine.rs", false)],
        message: "feat: add x".into(),
        suggested_branch: "feat/add-x".into(),
        alternatives: None,
        blocked: None,
        builds_on: Vec::new(),
        conflicts: Vec::new(),
        replay_differs: false,
        continues: None,
    }
}

pub(crate) fn destination() -> PublishPreview {
    PublishPreview {
        revision: "p1".into(),
        branch: "feat/add-x".into(),
        commit: "0123456789ab".into(),
        remote: "origin".into(),
        url: "git@github.com:ada/project.git".into(),
        repository: "ada/project".into(),
        base: "main".into(),
        commits: vec!["feat: add x".into()],
        commit_count: 1,
        pull_request: None,
        title: "feat: add x".into(),
        body: String::new(),
        blocked: None,
    }
}

fn files(preview: FinishPreview) -> FinishUpdate {
    files_after(preview, None)
}

fn files_after(preview: FinishPreview, session_branch: Option<&str>) -> FinishUpdate {
    FinishUpdate::Files(Box::new(Ok(FinishFiles {
        preview,
        checks: "no checks recorded".into(),
        session_branch: session_branch.map(str::to_string),
    })))
}

pub(crate) fn form(preview: FinishPreview) -> FinishForm {
    let mut form = FinishForm::loading(1, "Loading…");
    assert!(form.update(files(preview)));
    form
}

fn receipt() -> CommitReceipt {
    CommitReceipt {
        commit: "0123456789ab".into(),
        branch: "feat/add-x".into(),
        combined: None,
        files: 1,
    }
}

fn type_text(form: &mut FinishForm, text: &str) {
    form.input(FinishInput::Text(TextInput(Edit::Clear)));
    form.input(FinishInput::Text(TextInput(Edit::Paste(text.into()))));
}

#[test]
fn enter_commits_the_agents_files_to_a_new_branch() {
    let mut form = form(preview());
    let effect = form.input(FinishInput::Commit(false));
    assert_eq!(
        effect,
        Some(FinishEffect::Commit {
            request: CommitRequest {
                revision: "r1".into(),
                files: vec!["agent.rs".into()],
                message: "feat: add x".into(),
                destination: Destination::New("feat/add-x".into()),
            },
            then_publish: false,
        })
    );
    assert!(form.busy.is_some());
    assert_eq!(
        form.input(FinishInput::Commit(false)),
        None,
        "a second Enter does not commit twice"
    );
}

#[test]
fn choices_and_text_reach_the_request_and_survive_a_refresh() {
    let mut form = form(preview());
    form.input(FinishInput::Toggle);
    form.input(FinishInput::Move(1));
    form.input(FinishInput::Toggle);
    form.input(FinishInput::Edit(FinishField::Message));
    assert!(form.editing());
    assert_eq!(
        form.input(FinishInput::Commit(false)),
        None,
        "Enter in a field never commits"
    );
    type_text(&mut form, "fix: my words");
    form.input(FinishInput::EndEdit);
    form.input(FinishInput::SwitchBranch);

    let mut newer = preview();
    newer.revision = "r2".into();
    form.update(files(newer));

    let Some(FinishEffect::Commit { request, .. }) = form.input(FinishInput::Commit(true)) else {
        panic!("the form should commit");
    };
    assert_eq!(request.revision, "r2");
    assert_eq!(request.files, ["mine.rs"]);
    assert_eq!(request.message, "fix: my words");
    assert_eq!(request.destination, Destination::Current);
}

#[test]
fn a_worktree_is_committed_whole() {
    let mut worktree = preview();
    worktree.source = FinishSource::Worktree;
    let mut form = form(worktree);
    form.input(FinishInput::Toggle);
    let Some(FinishEffect::Commit { request, .. }) = form.input(FinishInput::Commit(false)) else {
        panic!("the form should commit");
    };
    assert_eq!(request.files, ["agent.rs", "mine.rs"]);
}

#[test]
fn more_work_goes_to_the_branch_the_session_made() {
    let target = |form: &mut FinishForm| match form.clone().input(FinishInput::Commit(false)) {
        Some(FinishEffect::Commit { request, .. }) => (request.revision, request.destination),
        other => panic!("the form should commit: {other:?}"),
    };
    let new = ("r1".into(), Destination::New("feat/add-x".into()));
    let current = ("r1".into(), Destination::Current);

    // In a worktree the session's branch is not checked out anywhere.
    let mut worktree = preview();
    worktree.source = FinishSource::Worktree;
    worktree.continues = Some(Continuation {
        branch: "fix/a".into(),
        revision: "r1-a".into(),
        replay_differs: false,
        blocked: None,
    });
    let mut form = FinishForm::loading(1, "Loading…");
    form.update(files_after(worktree.clone(), Some("fix/a")));
    let session = ("r1-a".into(), Destination::Existing("fix/a".into()));
    for expected in [&session, &new, &current, &session] {
        assert_eq!(&target(&mut form), expected);
        form.input(FinishInput::SwitchBranch);
    }

    // Only the branch that cannot take it is refused.
    worktree.continues.as_mut().unwrap().blocked = Some("In use elsewhere.".into());
    let mut form = FinishForm::loading(1, "Loading…");
    form.update(files_after(worktree, Some("fix/a")));
    assert_eq!(form.input(FinishInput::Commit(false)), None);
    form.input(FinishInput::SwitchBranch);
    assert_eq!(target(&mut form), new);

    // In the checkout it is the current branch, unless the user moved on.
    for (branch, expected) in [("main", &current), ("fix/a", &new)] {
        let mut form = FinishForm::loading(1, "Loading…");
        form.update(files_after(preview(), Some(branch)));
        assert_eq!(&target(&mut form), expected);
    }
}

#[test]
fn a_problem_keeps_the_form_from_committing() {
    let mut blocked = preview();
    blocked.blocked = Some("Finish the merge first.".into());
    assert_eq!(form(blocked).input(FinishInput::Commit(false)), None);

    let mut empty = form(preview());
    empty.input(FinishInput::Toggle);
    assert_eq!(empty.input(FinishInput::Commit(false)), None);

    let mut unnamed = form(preview());
    unnamed.input(FinishInput::Edit(FinishField::Message));
    type_text(&mut unnamed, "");
    unnamed.input(FinishInput::EndEdit);
    assert_eq!(unnamed.input(FinishInput::Commit(false)), None);
}

#[test]
fn a_refused_commit_keeps_the_form_and_the_reason() {
    let mut form = form(preview());
    form.input(FinishInput::Commit(true));
    assert!(form.update(FinishUpdate::Committed {
        result: Err("lint failed".into()),
        then_publish: true,
    }));
    assert_eq!(form.error.as_deref(), Some("lint failed"));
    assert!(matches!(form.step, FinishStep::Commit(_)));
    assert!(form.input(FinishInput::Commit(false)).is_some());
    assert_eq!(form.error, None);
}

#[test]
fn nothing_is_published_without_a_separate_yes() {
    let mut form = form(preview());
    form.input(FinishInput::Commit(true));
    assert!(form.update(FinishUpdate::Committed {
        result: Ok(CommitDone(receipt())),
        then_publish: true,
    }));
    assert_eq!(form.input(FinishInput::Publish), None, "not shown yet");
    form.update(FinishUpdate::Destination(Box::new(Ok(PublishTarget(
        destination(),
    )))));
    for key in [
        FinishInput::Commit(false),
        FinishInput::Commit(true),
        FinishInput::Toggle,
        FinishInput::Move(1),
    ] {
        assert_eq!(form.input(key), None);
    }
    let Some(FinishEffect::Publish(request)) = form.input(FinishInput::Publish) else {
        panic!("a yes should publish");
    };
    assert_eq!((&*request.revision, &*request.branch), ("p1", "feat/add-x"));
    assert!(
        !form.update(FinishUpdate::Published(Ok(PublishDone(PublishReceipt {
            branch: "feat/add-x".into(),
            commit: "0123456789ab".into(),
            url: "https://github.com/ada/project/pull/7".into(),
            created: true,
            linked: true,
        }))))
    );
}

#[test]
fn a_plain_commit_closes_the_form() {
    let mut form = form(preview());
    form.input(FinishInput::Commit(false));
    assert!(!form.update(FinishUpdate::Committed {
        result: Ok(CommitDone(receipt())),
        then_publish: false,
    }));
    assert_eq!(
        commit_text(&receipt()),
        "Committed 1 file to feat/add-x · 01234567"
    );
}

#[test]
fn a_failed_check_can_be_repaired_from_the_push_form() {
    let shown = |failed| {
        let mut form = FinishForm::loading(1, "Loading…");
        let mut to = destination();
        to.pull_request = Some(crate::finish::PullRequest {
            number: 12,
            url: "https://github.com/ada/project/pull/12".into(),
            title: "feat: add x".into(),
            state: "open".into(),
            draft: true,
            checks: crate::finish::Checks {
                failed,
                ..Default::default()
            },
        });
        form.update(FinishUpdate::Destination(Box::new(Ok(PublishTarget(to)))));
        form
    };
    let mut watch = shown(0);
    assert_eq!(
        watch.input(FinishInput::Watch),
        Some(FinishEffect::ReadFeedback {
            url: "https://github.com/ada/project/pull/12".into(),
            branch: "feat/add-x".into(),
            watch_commit: Some("0123456789ab".into()),
        })
    );
    assert!(matches!(watch.step, FinishStep::Loading(_)));
    assert_eq!(watch.busy, None, "escape must stop the watch");
    assert_eq!(watch.input(FinishInput::Publish), None);
    let mut unopened = FinishForm::loading(1, "Loading…");
    unopened.update(FinishUpdate::Destination(Box::new(Ok(PublishTarget(
        destination(),
    )))));
    assert_eq!(unopened.input(FinishInput::Watch), None);
    assert_eq!(shown(0).input(FinishInput::Repair), None);
    let mut form = shown(1);
    assert_eq!(
        form.input(FinishInput::Repair),
        Some(FinishEffect::ReadFeedback {
            watch_commit: None,
            url: "https://github.com/ada/project/pull/12".into(),
            branch: "feat/add-x".into(),
        })
    );
    assert_eq!(form.input(FinishInput::Publish), None, "it reads first");
    assert_eq!(form.busy, None, "reading can be closed");

    let mut refused = form.clone();
    let failed = |result| FinishUpdate::FailedCheck(Box::new(result));
    assert!(refused.update(failed(Err("No check has failed.".into()))));
    assert_eq!(refused.error.as_deref(), Some("No check has failed."));
    assert!(!form.update(failed(Ok(CheckToRepair {
        paths: vec!["src/engine.rs".into()],
        check: crate::forge::checks::test_failed_check(),
        branch: "feat/add-x".into(),
    }))));
}

fn conflicts() -> crate::recovery::ConflictSet {
    use crate::recovery::{Conflict, ConflictBody, ConflictSet, Part, Version};
    let both = |project: &str, agent: &str| Part::Both {
        project: project.into(),
        base: "before\n".into(),
        agent: agent.into(),
    };
    ConflictSet {
        agent_here: true,
        revision: "c1".into(),
        conflicts: vec![
            Conflict {
                path: "src/parser.rs".into(),
                body: ConflictBody::Lines(vec![
                    Part::Same("fn parse() {\n".into()),
                    both("\tours();\n", "    theirs();\n"),
                    Part::Same("}\n".into()),
                    both("", &"line\n".repeat(12)),
                ]),
            },
            Conflict {
                path: "logo.png".into(),
                body: ConflictBody::Versions {
                    project: vec![],
                    agent: vec![Version {
                        path: "logo.png".into(),
                        bytes: 2048,
                        text: None,
                    }],
                },
            },
        ],
    }
}

fn blocked_preview() -> FinishPreview {
    FinishPreview {
        source: FinishSource::Worktree,
        blocked: Some("Conflicts with the project in src/parser.rs, logo.png.".into()),
        conflicts: vec!["src/parser.rs".into(), "logo.png".into()],
        ..preview()
    }
}

/// The form with the conflicts open, after a message was typed.
pub(crate) fn conflicted_form() -> FinishForm {
    let mut form = form(blocked_preview());
    type_message(&mut form, "fix: my words");
    assert_eq!(
        form.input(FinishInput::Resolve),
        Some(FinishEffect::ReadConflicts)
    );
    assert!(
        form.update(FinishUpdate::Conflicts(Box::new(Ok(ConflictsFound(
            conflicts()
        )))))
    );
    form
}

fn type_message(form: &mut FinishForm, text: &str) {
    form.input(FinishInput::Edit(FinishField::Message));
    type_text(form, text);
    form.input(FinishInput::EndEdit);
}

fn settled(open: &[&str], ask: bool) -> FinishUpdate {
    FinishUpdate::Settled(Ok(ConflictsSettled {
        settled: Settled {
            open: open.iter().map(ToString::to_string).collect(),
            request: (!open.is_empty()).then(|| "Settle these".into()),
        },
        ask,
    }))
}

#[test]
fn conflicts_are_decided_one_by_one_and_applied_together() {
    let mut form = conflicted_form();
    assert_eq!(form.input(FinishInput::Apply), None, "nothing is decided");
    form.input(FinishInput::Keep(Side::Both));
    form.input(FinishInput::Keep(Side::Markers));
    form.input(FinishInput::Keep(Side::Both));
    assert_eq!(
        form.input(FinishInput::Apply),
        None,
        "a whole file cannot be both versions"
    );
    form.input(FinishInput::Keep(Side::Agent));
    assert_eq!(form.input(FinishInput::AskAgent), None, "nothing is left");
    assert_eq!(
        form.input(FinishInput::Apply),
        Some(FinishEffect::SettleConflicts {
            revision: "c1".into(),
            choices: Choices::from([
                ("src/parser.rs".into(), vec![Choice::Both, Choice::Open]),
                ("logo.png".into(), vec![Choice::Agent]),
            ]),
            ask: false,
        })
    );
    assert!(form.busy.is_some());

    // The commit form comes back with what was typed there.
    assert!(form.update(settled(&["src/parser.rs"], false)));
    assert!(form.busy.is_some(), "its files are read again first");
    assert!(form.update(files(FinishPreview {
        source: FinishSource::Worktree,
        ..preview()
    })));
    let Some(FinishEffect::Commit { request, .. }) = form.input(FinishInput::Commit(false)) else {
        panic!("the form should commit");
    };
    assert_eq!(request.message, "fix: my words");
}

#[test]
fn the_agent_gets_what_is_not_decided() {
    let mut form = conflicted_form();
    form.input(FinishInput::Move(2));
    form.input(FinishInput::Keep(Side::Project));
    let Some(FinishEffect::SettleConflicts { choices, ask, .. }) =
        form.input(FinishInput::AskAgent)
    else {
        panic!("the rest should go to the agent");
    };
    assert!(ask);
    assert_eq!(choices["src/parser.rs"], [Choice::Open, Choice::Open]);
    assert_eq!(choices["logo.png"], [Choice::Project]);
    assert!(!form.update(settled(&["src/parser.rs"], true)), "it closes");
}

#[test]
fn moved_files_show_the_new_conflicts_under_the_reason() {
    let mut form = conflicted_form();
    form.input(FinishInput::Keep(Side::Project));
    form.input(FinishInput::AskAgent);
    form.update(FinishUpdate::Settled(Err("The files changed.".into())));
    form.update(FinishUpdate::Conflicts(Box::new(Ok(ConflictsFound(
        conflicts(),
    )))));
    assert_eq!(form.error.as_deref(), Some("The files changed."));
    let FinishStep::Conflicts(draft) = &form.step else {
        panic!("the conflicts should stay open");
    };
    assert_eq!((draft.decided(), draft.total()), (0, 3));
}

#[test]
fn only_a_conflicted_change_has_conflicts_to_resolve() {
    let mut clean = form(preview());
    assert_eq!(clean.input(FinishInput::Resolve), None);
    assert!(clean.busy.is_none());
}

#[test]
fn settled_conflicts_say_what_is_still_open() {
    let text = |open: &[&str], ask| match settled(open, ask) {
        FinishUpdate::Settled(Ok(done)) => settled_text(&done),
        _ => None,
    };
    assert!(text(&[], false).unwrap().contains("without conflicts"));
    assert!(text(&["a.rs"], false).unwrap().contains("Still open: a.rs"));
    assert_eq!(text(&["a.rs"], true), None, "the request says it");
}

#[tokio::test]
async fn finish_draft_tracks_selected_files_but_keeps_manual_edits() {
    let (_home, storage, root) = crate::recovery::recovery_fixture().await;
    std::fs::write(root.join("a.md"), "a").unwrap();
    std::fs::write(root.join("b.md"), "b").unwrap();
    let mut changes = crate::finish::SessionChanges::default();
    changes
        .ledger
        .extend(["a.md".to_string(), "b.md".to_string()]);
    let shown = crate::finish::preview(storage.home_dir(), &root, changes)
        .await
        .unwrap();
    let mut draft = CommitDraft::new(shown.clone(), None);
    draft.cursor = shown.files.iter().position(|f| f.path == "a.md").unwrap();
    commit_input(&mut draft, FinishInput::Toggle);
    assert!(draft.message.text.ends_with("add b.md"), "{draft:?}");
    assert!(draft.branch.text.ends_with("/add-b-md"));
    let change = |draft: &mut CommitDraft, field, value: &str| {
        commit_input(draft, FinishInput::Edit(field));
        commit_input(draft, FinishInput::Text(TextInput(Edit::Clear)));
        commit_input(
            draft,
            FinishInput::Text(TextInput(Edit::Paste(value.into()))),
        );
        commit_input(draft, FinishInput::EndEdit);
    };
    change(&mut draft, FinishField::Message, "Handwritten");
    commit_input(&mut draft, FinishInput::Toggle);
    assert_eq!(draft.message.text, "Handwritten");
    assert!(draft.branch.text.ends_with("/add-2-files"));
    change(&mut draft, FinishField::Branch, "my-branch");
    commit_input(&mut draft, FinishInput::Toggle);
    draft.refresh(shown);
    assert_eq!(draft.message.text, "Handwritten");
    assert_eq!(draft.branch.text, "my-branch");
}
