//! One prompt for commands that would each ask in a row.
//!
//! The answer covers exactly the commands the prompt lists, once each. Every
//! command is still judged when its turn comes, and asks on its own if it then
//! looks different from what the user saw.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use tokio_util::sync::CancellationToken;

use super::policy::{CommandApprovalRequest, GateVerdict, Judgement, Rating};
use super::reach::destinations;
use super::{BashArgs, BashCapability, BashTool, PreparedCommand, RunMode};
use crate::interaction::{
    ApprovalScope, InteractionOutcome, InteractionRequest, PermissionDecision,
};
use crate::tool::SharedAnswers;
use crate::tool::risk::Confinement;

/// More commands than this, or longer ones, are hard to check at a glance.
const MAX_COMMANDS: usize = 5;
const MAX_COMMAND_CHARS: usize = 300;
const MAX_COMMAND_LINES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allow,
    Deny,
    /// The user wants to see this one on its own.
    Separately,
}

/// What the user said about one command of a group.
#[derive(Debug)]
struct Answer {
    key: String,
    shown: Rating,
    confinement: Confinement,
    /// Where its paths led when the user saw it.
    destinations: Vec<Option<PathBuf>>,
    decision: Decision,
    request_id: u64,
    /// What the user wants instead, until one refused command has said so.
    explanation: Option<String>,
    /// The refusal said what to do instead.
    redirected: bool,
}

/// Answers whose commands have not run yet.
#[derive(Debug, Default)]
pub(super) struct GroupAnswers(Mutex<Vec<Answer>>);

/// An answer that settles a command without a prompt of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GroupAnswer {
    Allowed,
    Denied {
        request_id: u64,
        explanation: Option<String>,
        redirected: bool,
    },
}

impl GroupAnswers {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Answer>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Use up the answer for one command. `None` means the user has to be asked.
    pub(super) fn take(
        &self,
        key: &str,
        now: Rating,
        confinement: Confinement,
        destinations: impl FnOnce() -> Vec<Option<PathBuf>>,
    ) -> Option<GroupAnswer> {
        let mut answers = self.lock();
        let index = answers.iter().position(|answer| answer.key == key)?;
        let answer = answers.remove(index);
        match answer.decision {
            Decision::Allow => (now.tier <= answer.shown.tier
                && now.reach == answer.shown.reach
                && confinement == answer.confinement
                && destinations() == answer.destinations)
                .then_some(GroupAnswer::Allowed),
            Decision::Deny => {
                // One explanation covers the group, so the model reads it once.
                for other in answers.iter_mut() {
                    if other.request_id == answer.request_id {
                        other.explanation = None;
                    }
                }
                Some(GroupAnswer::Denied {
                    request_id: answer.request_id,
                    explanation: answer.explanation,
                    redirected: answer.redirected,
                })
            }
            Decision::Separately => None,
        }
    }

    fn holds(&self, key: &str) -> bool {
        self.lock().iter().any(|answer| answer.key == key)
    }

    pub(super) fn withdraw(&self, which: SharedAnswers) {
        self.lock().retain(|answer| match which {
            SharedAnswers::All => false,
            SharedAnswers::Approvals => answer.decision != Decision::Allow,
        });
    }
}

/// A command that would ask, as the prompt shows it.
struct Member {
    key: String,
    text: String,
    shown: Rating,
    confinement: Confinement,
    destinations: Vec<Option<PathBuf>>,
}

impl BashTool {
    /// Ask once about the commands at the front of `calls` that would each ask.
    /// Does nothing unless there are at least two of them.
    pub(super) async fn ask_about_group(
        &self,
        calls: &[serde_json::Value],
        origin: Option<&str>,
        cancellation: &CancellationToken,
    ) {
        if self.interaction.is_noninteractive()
            || self.capability != BashCapability::Coding
            || crate::tool::repair_scope::active()
        {
            return;
        }
        let mut members = Vec::new();
        for call in calls.iter().take(MAX_COMMANDS) {
            let Some(member) = self.group_member(call).await else {
                break;
            };
            members.push(member);
        }
        if members.len() < 2 {
            return;
        }
        let command = listing(&members);
        let scope = ApprovalScope::Group(members.len());
        let origin = origin.map(str::to_owned);
        let asked = AtomicU64::new(0);
        // No command is running yet, so keep an explanation for the first one.
        let (outcome, denial) =
            crate::tool::observe_tool_denial(self.interaction.request_with_cancellation(
                |request_id| {
                    asked.store(request_id, Ordering::Relaxed);
                    InteractionRequest::Permission {
                        scope,
                        request_id,
                        command,
                        origin,
                    }
                },
                cancellation.clone(),
            ))
            .await;
        let explanation = denial.and_then(|denial| denial.explanation);
        let decision = match outcome {
            Ok(InteractionOutcome::Permission(PermissionDecision::AllowOnce)) => Decision::Allow,
            Ok(InteractionOutcome::Permission(PermissionDecision::Deny)) => Decision::Deny,
            Ok(InteractionOutcome::Permission(PermissionDecision::AskSeparately)) => {
                Decision::Separately
            }
            // Without an answer nothing is settled, and each command asks.
            _ => return,
        };
        let request_id = asked.load(Ordering::Relaxed);
        self.group_answers
            .lock()
            .extend(members.into_iter().map(|member| Answer {
                key: member.key,
                shown: member.shown,
                confinement: member.confinement,
                destinations: member.destinations,
                decision,
                request_id,
                explanation: explanation.clone(),
                redirected: explanation.is_some(),
            }));
    }

    async fn group_member(&self, call: &serde_json::Value) -> Option<Member> {
        let args: BashArgs = serde_json::from_value(call.clone()).ok()?;
        let prepared = self.prepare_command(&args).await.ok()?;
        let PreparedCommand {
            command,
            cwd,
            analysis,
            ..
        } = &prepared;
        let key = self.group_key(&prepared.cwd, command);
        if matches!(prepared.mode, RunMode::Interactive)
            || prepared.escape_sandbox
            || prepared.planning_command.is_some()
            || command.chars().count() > MAX_COMMAND_CHARS
            || command.lines().count() > MAX_COMMAND_LINES
            || self.group_answers.holds(&key)
            || self.may_read_the_web(&prepared).await
        {
            return None;
        }
        let family = self.command_family(&prepared).await;
        let level = self.sandbox.bash_level(self.yolo_mode.level());
        if family.is_some_and(|family| {
            level.prefers_variants() || self.permissions.has_exception(&family.key)
        }) {
            return None;
        }
        let judgement = self.judge_command(
            cwd,
            command,
            analysis,
            &CommandApprovalRequest::CommandOnly(None),
            self.sandbox_confinement(),
        );
        if judgement.verdict != GateVerdict::NeedsPrompt
            || (judgement.reviewable && self.authorization_ledger.has_reviewer())
        {
            return None;
        }
        let Judgement {
            plan,
            confinement,
            reach,
            remedy,
            ..
        } = judgement;
        let shown = Rating {
            tier: plan.tier(),
            reach,
        };
        let mut text = super::policy::explained(command, analysis, shown, confinement, remedy);
        if *cwd != self.canonical_project_root {
            let place = cwd
                .strip_prefix(&self.canonical_project_root)
                .unwrap_or(cwd);
            let _ = write!(text, "\nin {}", place.display());
        }
        Some(Member {
            key,
            text,
            shown,
            confinement,
            destinations: destinations(analysis, command, cwd),
        })
    }

    /// Bound to the current rules, sandbox and conversation, so a change to any
    /// of them makes the answer useless.
    pub(super) fn group_key(&self, cwd: &std::path::Path, command: &str) -> String {
        self.exception_key(cwd, &format!("group:{command}"), "grouped approval")
    }
}

fn listing(members: &[Member]) -> String {
    let mut text = String::new();
    for (index, member) in members.iter().enumerate() {
        let mut lines = member.text.lines();
        let _ = writeln!(text, "{}. {}", index + 1, lines.next().unwrap_or_default());
        for line in lines {
            let _ = writeln!(text, "   {line}");
        }
    }
    text.push_str("\nIf one fails, the rest ask again.");
    text
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::interaction::InteractionService;
    use crate::sandbox::CommandSandbox;
    use crate::tool::test_utils::TestFixture;
    use crate::tool::{ApprovalLevel, Tool};

    struct Bench {
        fixture: TestFixture,
        tool: BashTool,
        prompts: UnboundedReceiver<InteractionRequest>,
    }

    impl Bench {
        fn new() -> Self {
            let fixture = TestFixture::new();
            fixture.create_file("a.txt", "a\n");
            fixture.create_file("b.txt", "b\n");
            let (service, prompts) = InteractionService::new();
            let mut tool = BashTool::new(
                fixture.project_root.clone(),
                fixture.permissions.clone(),
                fixture.read_tracker.clone(),
                Arc::new(service),
            );
            tool.sandbox = CommandSandbox::disabled();
            tool.yolo_mode.set_level(ApprovalLevel::Balanced);
            Self {
                fixture,
                tool,
                prompts,
            }
        }

        /// Ask about `commands` together. Returns the prompt, if there was one.
        async fn ask(&mut self, commands: &[&str], answer: PermissionDecision) -> Option<String> {
            self.reply(commands, InteractionOutcome::Permission(answer))
                .await
        }

        async fn reply(&mut self, commands: &[&str], answer: InteractionOutcome) -> Option<String> {
            let calls: Vec<Value> = commands
                .iter()
                .map(|command| json!({ "command": command }))
                .collect();
            let cancellation = CancellationToken::new();
            let asking = self.tool.ask_about_group(&calls, None, &cancellation);
            tokio::pin!(asking);
            tokio::select! {
                () = &mut asking => None,
                request = self.prompts.recv() => {
                    let Some(InteractionRequest::Permission { scope, request_id, command, .. }) = request else {
                        panic!("unexpected prompt {request:?}");
                    };
                    assert!(matches!(scope, ApprovalScope::Group(_)), "{scope:?}");
                    self.tool
                        .interaction
                        .respond(request_id, answer)
                        .await
                        .unwrap();
                    asking.await;
                    Some(command)
                }
            }
        }

        /// Run one command and refuse any prompt. `true` when it ran unasked.
        async fn runs(&mut self, command: &str) -> Result<bool, String> {
            let running = self.tool.execute(json!({ "command": command }));
            tokio::pin!(running);
            tokio::select! {
                result = &mut running => result.map(|_| true).map_err(|error| error.to_string()),
                request = self.prompts.recv() => {
                    let Some(InteractionRequest::Permission { request_id, .. }) = request else {
                        panic!("unexpected prompt {request:?}");
                    };
                    self.tool
                        .interaction
                        .respond(request_id, InteractionOutcome::Permission(PermissionDecision::Deny))
                        .await
                        .unwrap();
                    assert!(running.await.is_err());
                    Ok(false)
                }
            }
        }

        fn exists(&self, name: &str) -> bool {
            self.fixture.project_root.join(name).exists()
        }
    }

    #[tokio::test]
    async fn one_answer_allows_each_listed_command_once() {
        let mut bench = Bench::new();
        let prompt = bench
            .ask(&["rm a.txt", "rm -rf b.txt"], PermissionDecision::AllowOnce)
            .await
            .unwrap();
        assert!(prompt.starts_with("1. rm a.txt\n"), "{prompt}");
        assert!(
            prompt.contains("2. rm -rf b.txt\n   Always ask · "),
            "{prompt}"
        );
        assert_eq!(bench.runs("rm a.txt").await, Ok(true));
        assert_eq!(bench.runs("rm -rf b.txt").await, Ok(true));
        assert!(!bench.exists("a.txt") && !bench.exists("b.txt"));
        // The answer is used up, and never covered anything else.
        assert_eq!(bench.runs("rm -rf b.txt").await, Ok(false));
    }

    #[tokio::test]
    async fn an_answer_covers_no_other_command() {
        let mut bench = Bench::new();
        bench
            .ask(&["rm a.txt", "rm c.txt"], PermissionDecision::AllowOnce)
            .await
            .unwrap();
        for command in [
            "rm b.txt",
            "rm a.txt b.txt",
            "rm  a.txt",
            "rm a.txt; rm b.txt",
        ] {
            assert_eq!(bench.runs(command).await, Ok(false), "{command}");
        }
        assert!(bench.exists("a.txt") && bench.exists("b.txt"));
    }

    #[tokio::test]
    async fn refusing_the_group_refuses_every_command_without_asking_again() {
        let mut bench = Bench::new();
        bench
            .ask(&["rm a.txt", "rm b.txt"], PermissionDecision::Deny)
            .await
            .unwrap();
        for command in ["rm a.txt", "rm b.txt"] {
            let error = bench.runs(command).await.unwrap_err();
            assert!(error.starts_with("Permission denied by user"), "{error}");
        }
        assert!(bench.exists("a.txt") && bench.exists("b.txt"));
    }

    #[tokio::test]
    async fn an_explained_refusal_of_the_group_reaches_the_model_once() {
        let mut bench = Bench::new();
        let why = InteractionOutcome::DenyAndExplain("Move them to old/ instead".into());
        bench.reply(&["rm a.txt", "rm b.txt"], why).await.unwrap();
        // Whichever refused command settles first carries the explanation.
        let mut heard = Vec::new();
        for command in ["rm b.txt", "rm a.txt"] {
            let (result, denial) =
                crate::tool::observe_tool_denial(bench.tool.execute(json!({ "command": command })))
                    .await;
            assert!(result.is_err(), "{command}");
            heard.push(denial.expect("a refusal").explanation);
        }
        assert_eq!(heard, [Some("Move them to old/ instead".into()), None]);
        assert!(bench.exists("a.txt") && bench.exists("b.txt"));
        // The words settle nothing later: the same command asks again.
        assert_eq!(bench.runs("rm a.txt").await, Ok(false));
    }

    #[tokio::test]
    async fn deciding_separately_asks_about_each_and_never_groups_them_again() {
        let mut bench = Bench::new();
        let commands = ["rm a.txt", "rm b.txt", "rm c.txt"];
        bench
            .ask(&commands, PermissionDecision::AskSeparately)
            .await
            .unwrap();
        assert_eq!(bench.runs("rm a.txt").await, Ok(false));
        let again = bench
            .ask(&commands[1..], PermissionDecision::AllowOnce)
            .await;
        assert_eq!(again, None);
        assert_eq!(bench.runs("rm b.txt").await, Ok(false));
    }

    #[tokio::test]
    async fn a_failure_withdraws_approvals_but_not_refusals() {
        let mut bench = Bench::new();
        bench
            .ask(&["rm a.txt", "rm b.txt"], PermissionDecision::AllowOnce)
            .await
            .unwrap();
        bench.tool.withdraw_shared_answers(SharedAnswers::Approvals);
        assert_eq!(bench.runs("rm a.txt").await, Ok(false));
        bench.tool.withdraw_shared_answers(SharedAnswers::All);

        bench
            .ask(&["rm a.txt", "rm b.txt"], PermissionDecision::Deny)
            .await
            .unwrap();
        bench.tool.withdraw_shared_answers(SharedAnswers::Approvals);
        assert!(bench.runs("rm b.txt").await.is_err());
    }

    #[tokio::test]
    async fn an_answer_does_not_survive_a_change_of_place_rules_or_conversation() {
        type Change = fn(&mut Bench);
        let changes: [(&str, Change); 3] = [
            ("level", |bench| {
                bench.tool.yolo_mode.set_level(ApprovalLevel::Conservative)
            }),
            ("conversation", |bench| {
                bench.tool.interaction.clear_session_rules()
            }),
            ("sandbox", |bench| {
                bench.tool.sandbox = CommandSandbox::new(
                    crate::sandbox::SandboxBackend::test_seatbelt(),
                    &bench.fixture.project_root,
                );
                bench.tool.sandbox.set_enabled(true);
            }),
        ];
        for (name, change) in changes {
            let mut bench = Bench::new();
            bench
                .ask(&["rm a.txt", "rm b.txt"], PermissionDecision::AllowOnce)
                .await
                .unwrap();
            change(&mut bench);
            assert_eq!(bench.runs("rm a.txt").await, Ok(false), "{name}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_now_leads_elsewhere_asks_again() {
        for command in [
            "rm sub/logs/old.txt",
            "cd sub && rm logs/old.txt",
            "rm 'sub/logs'/old.txt",
            "rm sub/logs/*",
        ] {
            let mut bench = Bench::new();
            bench.fixture.create_file("sub/logs/old.txt", "x\n");
            bench
                .ask(&[command, "rm b.txt"], PermissionDecision::AllowOnce)
                .await
                .unwrap();
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("old.txt"), "keep").unwrap();
            let logs = bench.fixture.project_root.join("sub/logs");
            std::fs::remove_dir_all(&logs).unwrap();
            std::os::unix::fs::symlink(outside.path(), &logs).unwrap();
            assert_eq!(bench.runs(command).await, Ok(false), "{command}");
            assert!(outside.path().join("old.txt").exists(), "{command}");
        }
    }

    #[tokio::test]
    async fn a_folder_made_in_between_does_not_ask_again() {
        let mut bench = Bench::new();
        bench
            .ask(&["rm -r new", "rm b.txt"], PermissionDecision::AllowOnce)
            .await
            .unwrap();
        bench.fixture.create_file("new/a.txt", "x\n");
        assert_eq!(bench.runs("rm -r new").await, Ok(true));
    }

    #[tokio::test]
    async fn a_deny_rule_beats_the_answer() {
        let mut bench = Bench::new();
        bench
            .ask(&["rm a.txt", "rm b.txt"], PermissionDecision::AllowOnce)
            .await
            .unwrap();
        bench
            .tool
            .permissions
            .set_command_for_project(
                &bench.tool.canonical_project_root,
                "rm a.txt",
                crate::permissions::Permission::Deny,
            )
            .await
            .unwrap();
        assert!(bench.runs("rm a.txt").await.is_err());
        assert!(bench.exists("a.txt"));
    }

    #[tokio::test]
    async fn only_short_commands_that_ask_in_a_row_share_a_prompt() {
        let long = format!("rm {}", "a".repeat(MAX_COMMAND_CHARS));
        let mut bench = Bench::new();
        for commands in [
            &["rm a.txt"][..],
            &["ls", "rm a.txt", "rm b.txt"],
            &["rm a.txt", "ls", "rm b.txt"],
            &["rm a.txt", &long],
            &["rm a.txt", "rm b.txt\nls\nls\nls"],
        ] {
            let prompt = bench.ask(commands, PermissionDecision::AllowOnce).await;
            assert_eq!(prompt, None, "{commands:?}");
        }
        let calls = [
            json!({"command": "rm a.txt"}),
            json!({"command": "rm b.txt", "escape_sandbox": true}),
        ];
        bench
            .tool
            .ask_about_group(&calls, None, &CancellationToken::new())
            .await;
        assert!(bench.prompts.try_recv().is_err());
        let six = ["rm 1", "rm 2", "rm 3", "rm 4", "rm 5", "rm 6"];
        let prompt = bench.ask(&six, PermissionDecision::Deny).await.unwrap();
        assert!(
            prompt.contains("5. rm 5") && !prompt.contains("rm 6"),
            "{prompt}"
        );
    }
}
