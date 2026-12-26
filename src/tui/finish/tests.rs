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
        blocked: None,
        builds_on: Vec::new(),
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
    let checks = "checks not run".into();
    FinishUpdate::Files(Box::new(Ok(FinishFiles { preview, checks })))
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
                destination: Destination::NewBranch("feat/add-x".into()),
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
    assert_eq!(request.destination, Destination::CurrentBranch);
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
