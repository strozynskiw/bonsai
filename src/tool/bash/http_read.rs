//! Anonymous HTTPS requests and typed public downloads. A grant here cannot
//! authorize the original shell command or change the session sandbox.
mod public;

use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use reqwest::{Method, Url};

use super::policy::{GateVerdict, permission_gate};
use super::{BashCapability, BashTool, PreparedCommand, RunMode};
use crate::approval_review::{ReviewKind, ReviewRequest};
use crate::interaction::{
    ApprovalScope, InteractionOutcome, InteractionRequest, PermissionDecision,
};
use crate::permissions::{Permission, PermissionMatch, PermissionMatchSource};
use crate::tool::{
    ActionEffect, ActionPlan, ApprovalLevel, ToolExecutionContext, ToolOutput, WebFetchTool,
};

#[derive(Debug, PartialEq, Eq)]
struct Read {
    method: Method,
    url: Url,
}

impl Read {
    /// A closed grammar: exactly one literal operand and output-only flags.
    /// No shell token expansion, substitutions, files, bodies, config or headers.
    fn parse(command: &str) -> Option<Self> {
        if !command.is_ascii() || command.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return None;
        }
        let mut words = command.split_ascii_whitespace();
        match words.next()? {
            "curl" => {}
            // HTTPie and xh. Insist on explicit response-body output and
            // an absolute URL, never request items, session files or stdin.
            "http" | "https" | "xh" | "xhs" => {
                let args: Vec<_> = words.collect();
                let url = match args.as_slice() {
                    ["--body" | "-b", url] | ["--body" | "-b", "GET", url] => url,
                    _ => return None,
                };
                return Some(Self {
                    method: Method::GET,
                    url: Self::literal_url(url)?,
                });
            }
            "wget" => {
                // Only explicit stdout reads. A bare wget would create a file.
                let args: Vec<_> = words.collect();
                let url = match args.as_slice() {
                    ["-qO-" | "-O-" | "--output-document=-", url]
                    | ["-q" | "--quiet", "-O-" | "--output-document=-", url]
                    | ["-O", "-", url]
                    | ["-q" | "--quiet", "-O", "-", url] => url,
                    _ => return None,
                };
                return Some(Self {
                    method: Method::GET,
                    url: Self::literal_url(url)?,
                });
            }
            _ => return None,
        }
        let mut url = None;
        let mut method = Method::GET;
        for word in words {
            match word {
                "--silent" | "--show-error" => continue,
                "--head" => {
                    method = Method::HEAD;
                    continue;
                }
                flag if flag.starts_with('-') => {
                    let flags = &flag[1..];
                    if flags.is_empty() || !flags.bytes().all(|b| matches!(b, b's' | b'S' | b'I')) {
                        return None;
                    }
                    if flags.contains('I') {
                        method = Method::HEAD;
                    }
                    continue;
                }
                _ if url.is_some() => return None,
                _ => {}
            }
            url = Some(Self::literal_url(word)?);
        }
        Some(Self { method, url: url? })
    }

    fn literal_url(word: &str) -> Option<Url> {
        let raw = match word.as_bytes().first()? {
            b'\'' => word.strip_prefix('\'')?.strip_suffix('\'')?,
            b'"' => word.strip_prefix('"')?.strip_suffix('"')?,
            _ => word,
        };
        let rest = raw.strip_prefix("https://")?;
        if !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~/:?=".contains(&b))
        {
            return None;
        }
        let (resource, query) = rest
            .split_once('?')
            .map_or((rest, None), |(path, q)| (path, Some(q)));
        if let Some(q) = query {
            let digits = q.strip_prefix("page=")?;
            if !(1..=6).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        let (host, path) = resource.split_once('/').unwrap_or((resource, ""));
        if host.is_empty()
            || host.ends_with(':')
            || path.split('/').any(|p| matches!(p, "." | ".."))
        {
            return None;
        }
        let parsed = crate::tool::webfetch::parse_and_validate_url(raw).ok()?;
        let domain = parsed.domain()?;
        if !domain.contains('.')
            || domain.ends_with('.')
            || domain.ends_with(".local")
            || domain.ends_with(".localhost")
            || parsed.port() == Some(0)
        {
            return None;
        }
        Some(parsed)
    }

    /// Extra constraints for an unattended first read. Never treat a URL
    /// chosen by the model as evidence that its destination is trusted.
    fn automatic_target(&self, sandbox: &crate::sandbox::CommandSandbox) -> bool {
        self.url
            .domain()
            .is_some_and(|host| sandbox.auto_https_host(host))
            && crate::tool::webfetch::is_plain_page(&self.url)
    }

    fn key(&self, tool: &BashTool, cwd: &Path) -> String {
        let resource = format!(
            "{}{}",
            self.url.origin().ascii_serialization(),
            self.url.path()
        );
        tool.exception_key(
            cwd,
            &format!("http:{resource}"),
            &format!("HTTPS GET/HEAD · {resource} · optional numeric page"),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadApproval {
    Once,
    Session,
    Automatic,
}

struct ReadPolicy {
    permission: PermissionMatch,
    verdict: GateVerdict,
    level: ApprovalLevel,
    explicit_ask: bool,
    blocked: bool,
}

impl BashTool {
    fn read_policy(
        &self,
        web: &WebFetchTool,
        prepared: &PreparedCommand,
        read: &Read,
    ) -> ReadPolicy {
        let level = self.sandbox.bash_level(self.yolo_mode.level());
        let domain = web.scoped_permission(&read.url);
        let explicit =
            |p: &PermissionMatch| p.permission == Permission::Ask && p.source.is_remembered();
        let mut explicit_ask = explicit(&domain);
        let (permission, verdict) = match self.permissions.check_command_detailed(
            &prepared.cwd,
            &prepared.command,
            prepared.analysis.permission_commands(),
        ) {
            _ if domain.permission == Permission::Deny => (domain, GateVerdict::Deny),
            Err(p) => (p, GateVerdict::Deny),
            Ok(check) => {
                explicit_ask |= check
                    .permissions
                    .iter()
                    .chain(check.exact_approval.iter())
                    .any(explicit);
                permission_gate(
                    &check.permissions,
                    &prepared.analysis,
                    check.exact_approval,
                    level,
                )
            }
        };
        ReadPolicy {
            permission,
            verdict,
            level,
            explicit_ask,
            blocked: self.sandbox.is_active() && self.sandbox.deny_network(),
        }
    }

    fn automatic_read(
        &self,
        policy: &ReadPolicy,
        prepared: &PreparedCommand,
        read: &Read,
        context: Option<&ToolExecutionContext>,
    ) -> bool {
        self.automatic_context(prepared, context)
            && policy.blocked
            && !policy.explicit_ask
            && policy.level.prefers_sandbox_variants()
            && matches!(policy.verdict, GateVerdict::AutoApproved { .. })
            && read.automatic_target(&self.sandbox)
    }

    fn automatic_context(
        &self,
        prepared: &PreparedCommand,
        context: Option<&ToolExecutionContext>,
    ) -> bool {
        !self.interaction.is_noninteractive()
            && context.and_then(ToolExecutionContext::origin).is_none()
            && self.capability == BashCapability::Coding
            && matches!(prepared.mode, RunMode::Foreground)
            && !prepared.parallel
            && prepared.cwd.starts_with(&self.canonical_project_root)
            && prepared.command == prepared.requested_command
            && prepared.planning_command.is_none()
    }

    /// None selects the existing process path. Once an HTTP decision has been
    /// requested, a refusal, cancellation or error can only return an error.
    async fn approve_read(
        &self,
        web: &WebFetchTool,
        prepared: &PreparedCommand,
        read: &Read,
        context: Option<&ToolExecutionContext>,
    ) -> Result<Option<(String, ReadApproval)>> {
        let key = read.key(self, &prepared.cwd);
        let _guard = self.interaction.approval_lock(&key).await;
        ensure!(
            read.key(self, &prepared.cwd) == key,
            "Policy changed while waiting for HTTPS approval"
        );
        let policy = self.read_policy(web, prepared, read);
        let ReadPolicy {
            mut permission,
            verdict,
            level,
            explicit_ask,
            blocked,
        } = policy;
        let plan = ActionPlan::new(
            "bash.https",
            format!(
                "anonymous {} · {}",
                read.method,
                read.url.host_str().unwrap_or_default()
            ),
            [ActionEffect::Network],
        );
        if verdict == GateVerdict::Deny {
            self.authorization_ledger
                .record(&plan, permission, level, "deny", "matching deny rule")
                .await?;
            bail!("HTTPS read blocked by command or domain policy");
        }
        if !explicit_ask && self.permissions.has_exception(&key) {
            permission.source = PermissionMatchSource::Session;
            self.authorization_ledger
                .record(
                    &plan,
                    permission,
                    level,
                    "allow",
                    "scoped HTTPS session grant",
                )
                .await?;
            return Ok(Some((key, ReadApproval::Session)));
        }
        if !blocked && !explicit_ask && matches!(verdict, GateVerdict::AutoApproved { .. }) {
            return Ok(None);
        }
        if self.automatic_read(&policy, prepared, read, context) {
            self.authorization_ledger
                .record(
                    &plan,
                    permission,
                    level,
                    "allow",
                    "automatic anonymous HTTPS read on a listed host",
                )
                .await?;
            return Ok(Some((key, ReadApproval::Automatic)));
        }
        let network = if blocked {
            "Network exception for this resource. Files remain confined."
        } else {
            "No change to the sandbox."
        };
        let scope = if explicit_ask {
            ApprovalScope::Once
        } else if (blocked && level.prefers_sandbox_variants())
            || (!blocked && level.prefers_variants())
        {
            ApprovalScope::SuggestedHttpsRead
        } else {
            ApprovalScope::HttpsRead
        };
        let mut command = format!(
            "{} {}\nBonsai HTTP client · anonymous · checks /robots.txt · no redirects\n{network}",
            read.method, read.url
        );
        if scope.session() {
            command
                .push_str("\nSession covers GET/HEAD on this path and optional page (1–6 digits).");
        }
        let review = self
            .authorization_ledger
            .review(&self.interaction, || {
                // A network exception leaves the sandbox, so only the user can
                // grant it.
                (!blocked && !explicit_ask && crate::tool::webfetch::is_plain_page(&read.url))
                    .then(|| {
                        let text = format!("{} {}", read.method, read.url);
                        ReviewRequest::new(ReviewKind::HttpsRead, text)
                    })
                    .flatten()
            })
            .await;
        review.explain(&mut command);
        let origin = context
            .and_then(ToolExecutionContext::origin)
            .map(str::to_owned);
        let cancellation = context
            .and_then(ToolExecutionContext::cancellation_token)
            .unwrap_or_default();
        let outcome = match review.outcome() {
            Some(outcome) => Ok(outcome),
            None => {
                self.interaction
                    .request_with_cancellation(
                        move |request_id| InteractionRequest::Permission {
                            request_id,
                            command,
                            origin,
                            scope,
                        },
                        cancellation.clone(),
                    )
                    .await
            }
        };
        let session = match outcome {
            Ok(InteractionOutcome::Permission(PermissionDecision::AllowMatching))
                if scope.session() =>
            {
                true
            }
            Ok(InteractionOutcome::Permission(PermissionDecision::AllowOnce)) => false,
            _ => {
                self.authorization_ledger
                    .record(
                        &plan,
                        permission,
                        level,
                        "deny",
                        &review.audit_reason("HTTPS permission denied or unavailable"),
                    )
                    .await?;
                bail!("Anonymous HTTPS read denied or approval unavailable. No shell command ran.");
            }
        };
        ensure!(!cancellation.is_cancelled(), "HTTPS read cancelled");
        let current = self.read_policy(web, prepared, read);
        ensure!(
            read.key(self, &prepared.cwd) == key
                && current.verdict != GateVerdict::Deny
                && current.explicit_ask == explicit_ask,
            "HTTPS policy changed during approval"
        );
        if session {
            self.permissions
                .remember_exception(&key, None, &self.sandbox, &self.yolo_mode)?;
        }
        self.authorization_ledger
            .record(
                &plan,
                permission,
                level,
                "allow",
                &review.audit_reason(if session {
                    "user allowed scoped HTTPS for session"
                } else {
                    "user allowed HTTPS once"
                }),
            )
            .await?;
        Ok(Some((
            key,
            if session {
                ReadApproval::Session
            } else {
                ReadApproval::Once
            },
        )))
    }

    /// Whether Bonsai may answer this command with a web read of its own, which
    /// has its own approval.
    pub(super) async fn may_read_the_web(&self, prepared: &PreparedCommand) -> bool {
        self.scoped_http.is_some()
            && (Read::parse(&prepared.command).is_some()
                || public::is_public_request(&prepared.command, &prepared.cwd).await)
    }

    pub(super) async fn try_https_read(
        &self,
        prepared: &PreparedCommand,
        context: Option<&ToolExecutionContext>,
    ) -> Result<Option<ToolOutput>> {
        let Some(web) = &self.scoped_http else {
            return Ok(None);
        };
        if self.capability != BashCapability::Coding
            || !matches!(prepared.mode, RunMode::Foreground)
            || prepared.command != prepared.requested_command
            || prepared.planning_command.is_some()
        {
            return Ok(None);
        }
        let Some(read) = Read::parse(&prepared.command) else {
            return self.try_public_command(web, prepared, context).await;
        };
        let Some((key, approval)) = self.approve_read(web, prepared, &read, context).await? else {
            return Ok(None);
        };
        self.run_pre_bash_hook(&prepared.command, context).await?;
        let validate = || {
            let policy = self.read_policy(web, prepared, &read);
            ensure!(
                read.key(self, &prepared.cwd) == key
                    && policy.verdict != GateVerdict::Deny
                    && match approval {
                        ReadApproval::Once => true,
                        ReadApproval::Session =>
                            !policy.explicit_ask && self.permissions.has_exception(&key),
                        ReadApproval::Automatic =>
                            self.automatic_read(&policy, prepared, &read, context),
                    },
                "HTTPS approval changed or revoked"
            );
            Ok(())
        };
        let cancel = context
            .and_then(ToolExecutionContext::cancellation_token)
            .unwrap_or_default();
        let request = web.anonymous_read(
            &read.url,
            read.method.clone(),
            self.output_budget.max_output_chars,
            validate,
        );
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => bail!("HTTPS read cancelled"),
            result = tokio::time::timeout(Duration::from_secs(prepared.timeout_secs),request) => result?,
        };
        let (status, excerpt) = match &result {
            Ok(ToolOutput::UntrustedContext { content, .. }) => (Some(0), content.as_str()),
            _ => (Some(1), "HTTPS read failed"),
        };
        self.run_post_bash_hooks(&prepared.command, status, excerpt, context)
            .await;
        result.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::InteractionService;
    use crate::permissions::PermissionManager;
    use crate::sandbox::{CommandSandbox, SandboxBackend};
    use crate::tool::bash::BashArgs;
    use crate::tool::test_utils::TestFixture;
    use crate::tool::{AuthorizationLedger, Tool};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PAGES: [&str; 3] = [
        "curl -s 'https://docs.example.org/guide?page=1'",
        "curl -sS 'https://docs.example.org/guide?page=2'",
        "curl -I --silent https://DOCS.example.org:443/guide?page=3",
    ];

    pub(super) fn harness(
        f: &TestFixture,
        decision: PermissionDecision,
    ) -> (BashTool, Arc<AtomicUsize>, PermissionManager) {
        let (service, mut rx) = InteractionService::new();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let responder = service.clone();
        tokio::spawn(async move {
            while let Some(request) = rx.recv().await {
                let InteractionRequest::Permission {
                    request_id,
                    scope,
                    command,
                    ..
                } = request
                else {
                    panic!("unexpected full escape")
                };
                assert!(matches!(
                    scope,
                    ApprovalScope::HttpsRead
                        | ApprovalScope::SuggestedHttpsRead
                        | ApprovalScope::Once
                ));
                assert!(command.contains("Bonsai HTTP client"));
                seen.fetch_add(1, Ordering::SeqCst);
                responder
                    .respond(request_id, InteractionOutcome::Permission(decision.clone()))
                    .await
                    .unwrap();
            }
        });
        let mut tool = BashTool::new(
            f.project_root.clone(),
            f.permissions.clone(),
            f.read_tracker.clone(),
            Arc::new(service),
        );
        tool.sandbox = CommandSandbox::new(SandboxBackend::test_seatbelt(), &f.project_root);
        tool.sandbox.set_enabled(true);
        tool.sandbox.set_deny_network(true);
        let domains = PermissionManager::memory_only_domains();
        let web = WebFetchTool::new(
            domains.clone(),
            tool.interaction.clone(),
            tool.yolo_mode.clone(),
            tool.sandbox.clone(),
            AuthorizationLedger::disabled(),
        );
        (tool.with_scoped_http(Arc::new(web)), count, domains)
    }

    async fn approve(tool: &BashTool, command: &str) -> Result<Option<(String, ReadApproval)>> {
        let args: BashArgs = serde_json::from_value(json!({"command":command}))?;
        let prepared = tool.prepare_command(&args).await?;
        let read = Read::parse(&prepared.command).unwrap();
        tool.approve_read(tool.scoped_http.as_ref().unwrap(), &prepared, &read, None)
            .await
    }

    const DOC: &str = "curl -s https://docs.rs/serde/latest/serde/";

    #[tokio::test]
    async fn first_anonymous_network_exception_is_automatic_only_on_top_two_levels() {
        for level in ApprovalLevel::ALL {
            let f = TestFixture::new();
            let (tool, count, _) = harness(&f, PermissionDecision::AllowOnce);
            tool.yolo_mode.set_level(level);
            tool.sandbox
                .set_network_mode(crate::sandbox::NetworkMode::Auto);
            let commands = [
                DOC,
                "curl -IsS https://DOCS.RS:443/serde/latest/serde/?page=2",
                "wget -qO- https://docs.python.org/3/library/",
                "http --body GET https://developer.mozilla.org/en-US/docs/Web",
                "https -b https://doc.rust-lang.org/book/",
                "xh -b GET https://docs.npmjs.com/",
                "xhs --body https://docs.docker.com/",
            ];
            let high = matches!(level, ApprovalLevel::AutoAccept | ApprovalLevel::Yolo);
            for command in commands {
                let (_, decision) = approve(&tool, command).await.unwrap().unwrap();
                assert_eq!(
                    decision,
                    if high {
                        ReadApproval::Automatic
                    } else {
                        ReadApproval::Once
                    },
                    "{level:?} {command}"
                );
                assert!(tool.escape_requires_prompt(&f.project_root, command));
            }
            assert_eq!(
                count.load(Ordering::SeqCst),
                if high { 0 } else { commands.len() }
            );
            assert!(tool.sandbox.process_network_denied());
            assert!(tool.permissions.user_rules().is_empty());
        }
    }

    #[tokio::test]
    async fn the_reviewer_sees_only_plain_reads_that_stay_in_the_sandbox() {
        use crate::approval_review::test_utils::{ALLOW, Script, reviewer};
        use crate::sandbox::NetworkMode;

        let f = TestFixture::new();
        let (mut tool, count, domains) = harness(&f, PermissionDecision::Deny);
        tool.yolo_mode.set_level(ApprovalLevel::Balanced);
        let (reviewer, seen) = reviewer(Script::Reply(ALLOW));
        tool.authorization_ledger = AuthorizationLedger::disabled().with_reviewer(Some(reviewer));
        let read = async |command: &str| {
            crate::approval_review::collect_usage(approve(&tool, command))
                .await
                .0
        };
        const PAGE: &str = "curl -s https://example.org/guide?page=2";

        for blocked in [NetworkMode::Deny, NetworkMode::Auto] {
            tool.sandbox.set_network_mode(blocked);
            assert!(read(PAGE).await.is_err(), "{blocked:?}");
        }
        tool.sandbox.set_network_mode(NetworkMode::Allow);
        for private in [
            "curl https://example.org/token=secret",
            "curl https://example.org/.env",
            "curl https://example.org/path/file.key",
            "curl https://example.org:8443/x",
        ] {
            assert!(read(private).await.is_err(), "{private}");
        }
        domains.add_session_rule("ask.example", Permission::Ask);
        assert!(read("curl https://ask.example/x").await.is_err());
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(count.load(Ordering::SeqCst), 7, "the user was asked");

        assert_eq!(read(PAGE).await.unwrap().unwrap().1, ReadApproval::Once);
        assert_eq!(count.load(Ordering::SeqCst), 7);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(tool.permissions.user_rules().is_empty());

        domains.add_session_rule("example.org", Permission::Deny);
        assert!(read(PAGE).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 1, "a deny rule needs no review");
    }

    /// Prompts on `src/tool/approval_baseline.txt`, commands from everyday
    /// sessions, and how many a reviewer that allows everything takes away. The
    /// network is open, because closed it needs an exception from the user.
    #[tokio::test]
    async fn a_reviewer_removes_some_prompts_from_everyday_commands() {
        use crate::approval_review::test_utils::{ALLOW, Script, reviewer};

        let mut counts = Vec::new();
        for level in ApprovalLevel::ALL {
            let f = TestFixture::new();
            let (mut tool, _, _) = harness(&f, PermissionDecision::Deny);
            let (service, mut prompts) = InteractionService::new();
            tool.interaction = Arc::new(service);
            tool.yolo_mode.set_level(level);
            tool.sandbox
                .set_network_mode(crate::sandbox::NetworkMode::Allow);
            let (reviewer, seen) = reviewer(Script::Reply(ALLOW));
            tool.authorization_ledger =
                AuthorizationLedger::disabled().with_reviewer(Some(reviewer));
            let mut asked = 0;
            for line in include_str!("../approval_baseline.txt").lines() {
                let command = line.splitn(3, ' ').nth(2).unwrap().trim_start();
                let args = serde_json::from_value(json!({ "command": command })).unwrap();
                let prepared = tool.prepare_command(&args).await.unwrap();
                let authorization = async {
                    if Read::parse(command).is_some()
                        && approve(&tool, command).await.unwrap().is_some()
                    {
                        return;
                    }
                    tool.authorize_prepared(&prepared, None).await.unwrap();
                };
                let (prompted, _) = crate::approval_review::collect_usage(async {
                    tokio::select! {
                        () = authorization => false,
                        _ = prompts.recv() => true,
                    }
                })
                .await;
                asked += usize::from(prompted);
            }
            let removed = seen.lock().unwrap().len();
            counts.push((asked + removed, removed));
        }
        // Prompts and removed prompts at ask, conservative, balanced,
        // auto-accept and yolo.
        assert_eq!(counts, [(40, 35), (16, 11), (9, 4), (3, 0), (0, 0)]);
    }

    #[tokio::test]
    async fn first_exception_respects_explicit_asks_denials_and_network_policy() {
        use crate::sandbox::NetworkMode;
        for level in [ApprovalLevel::AutoAccept, ApprovalLevel::Yolo] {
            let f = TestFixture::new();
            let (tool, count, domains) = harness(&f, PermissionDecision::Deny);
            tool.yolo_mode.set_level(level);
            // Strict denial keeps the existing manual exception gate.
            assert!(approve(&tool, DOC).await.is_err());
            tool.sandbox.set_network_mode(NetworkMode::Auto);
            assert_eq!(
                approve(&tool, DOC).await.unwrap().unwrap().1,
                ReadApproval::Automatic
            );
            let rev = tool.sandbox.revision();
            tool.sandbox.set_network_mode(NetworkMode::Deny);
            assert_ne!(tool.sandbox.revision(), rev);
            assert!(approve(&tool, DOC).await.is_err());
            tool.sandbox.set_network_mode(NetworkMode::Auto);
            for cmd in [
                "curl https://docs.rs.other.example/x",
                "curl https://sub.docs.rs/x",
                "curl https://docs.rs:8443/x",
                "curl https://docs.rs/.env",
                "curl https://docs.rs/path/file.key",
                "curl https://docs.rs//redirect",
                "curl https://docs.rs/token=secret",
                "curl https://docs.rs/ghp_abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLM",
            ] {
                assert!(approve(&tool, cmd).await.is_err(), "{cmd}");
            }
            assert_eq!(count.load(Ordering::SeqCst), 10);
            domains.add_session_rule("docs.rs", Permission::Ask);
            assert!(approve(&tool, DOC).await.is_err());
            assert_eq!(count.load(Ordering::SeqCst), 11);
            domains.add_session_rule("docs.rs", Permission::Deny);
            assert!(approve(&tool, DOC).await.is_err());
            assert_eq!(count.load(Ordering::SeqCst), 11);
            tool.permissions.add_session_rule("curl *", Permission::Ask);
            let other = "curl https://docs.python.org/3/";
            assert!(approve(&tool, other).await.is_err());
            assert_eq!(count.load(Ordering::SeqCst), 12);
            tool.permissions
                .add_session_rule("curl *", Permission::Deny);
            assert!(approve(&tool, other).await.is_err());
            assert_eq!(count.load(Ordering::SeqCst), 12);
            assert!(tool.sandbox.process_network_denied());
        }
    }

    #[tokio::test]
    async fn first_exception_is_bound_to_foreground_and_revalidated_without_a_grant() {
        use crate::sandbox::NetworkMode;
        let f = TestFixture::new();
        let (mut tool, count, domains) = harness(&f, PermissionDecision::Deny);
        tool.yolo_mode.set_level(ApprovalLevel::AutoAccept);
        tool.sandbox.set_network_mode(NetworkMode::Auto);
        let web = tool.scoped_http.as_ref().unwrap();
        let read = Read::parse(DOC).unwrap();
        let prepare = |other: serde_json::Value| serde_json::from_value::<BashArgs>(other).unwrap();
        let p = tool
            .prepare_command(&prepare(json!({"command":DOC,"escape_sandbox":true})))
            .await
            .unwrap();
        let (key, decision) = tool
            .approve_read(web, &p, &read, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decision, ReadApproval::Automatic);
        assert!(!tool.permissions.has_exception(&key));
        assert_eq!(count.load(Ordering::SeqCst), 0);
        for args in [
            json!({"command":DOC,"parallel":true}),
            json!({"command":DOC,"run_in_background":true}),
            json!({"command":DOC,"interactive":true}),
        ] {
            let other = tool.prepare_command(&prepare(args)).await.unwrap();
            assert!(!tool.automatic_read(
                &tool.read_policy(web, &other, &read),
                &other,
                &read,
                None
            ));
        }
        let context = ToolExecutionContext::new("mock".into(), Arc::new(crate::output::StdoutSink))
            .with_origin("child");
        assert!(!tool.automatic_read(&tool.read_policy(web, &p, &read), &p, &read, Some(&context)));
        tool.interaction = Arc::new(InteractionService::noninteractive());
        assert!(tool.approve_read(web, &p, &read, None).await.is_err());
        let (service, _rx) = InteractionService::new();
        tool.interaction = Arc::new(service);
        domains.add_session_rule("docs.rs", Permission::Ask);
        assert!(!tool.automatic_read(&tool.read_policy(web, &p, &read), &p, &read, None));
        tool.yolo_mode.set_level(ApprovalLevel::Balanced);
        assert_ne!(key, read.key(&tool, &p.cwd));
    }

    #[tokio::test]
    async fn first_exception_records_only_the_destination_in_the_ledger() {
        let f = TestFixture::new();
        let (mut tool, _, _) = harness(&f, PermissionDecision::Deny);
        let db = crate::storage::test_utils::TestStorage::new().await;
        let session_id = db.start_session().await;
        tool.yolo_mode.set_level(ApprovalLevel::AutoAccept);
        tool.sandbox
            .set_network_mode(crate::sandbox::NetworkMode::Auto);
        tool.authorization_ledger = AuthorizationLedger::new(
            db.storage.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(session_id))),
            tool.sandbox.clone(),
            tool.yolo_mode.clone(),
        );
        approve(&tool, DOC).await.unwrap();
        let records = db
            .storage
            .recent_authorization_decisions(session_id, 10)
            .await
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].decision, "allow");
        assert!(records[0].reason.contains("automatic anonymous HTTPS"));
        assert!(records[0].subject.contains("docs.rs"));
        assert!(!records[0].subject.contains("serde"));
        assert!(records[0].sandbox_posture.contains("active"));
    }

    #[tokio::test]
    async fn enter_reuses_anonymous_pages_only_at_the_recommended_levels() {
        for level in ApprovalLevel::ALL {
            for blocked in [true, false] {
                let f = TestFixture::new();
                let (mut tool, _, _) = harness(&f, PermissionDecision::Deny);
                let (service, mut prompts) = InteractionService::new();
                tool.interaction = Arc::new(service);
                tool.yolo_mode.set_level(level);
                tool.sandbox.set_deny_network(blocked);
                let mut count = 0;
                for cmd in PAGES {
                    let result = approve(&tool, cmd);
                    tokio::pin!(result);
                    tokio::select! {
                        response = &mut result => { response.unwrap(); }
                        request = prompts.recv() => {
                            let Some(InteractionRequest::Permission {request_id, scope, ..}) = request else {
                                panic!("missing HTTP permission")
                            };
                            count += 1;
                            let answer = if scope.recommends_reuse() {
                                PermissionDecision::AllowMatching
                            } else { PermissionDecision::AllowOnce };
                            tool.interaction.respond(request_id, InteractionOutcome::Permission(answer)).await.unwrap();
                            result.await.unwrap();
                        }
                    }
                }
                let expected = match (level, blocked) {
                    (ApprovalLevel::AutoAccept | ApprovalLevel::Yolo, false) => 0,
                    (ApprovalLevel::AutoAccept | ApprovalLevel::Yolo, true)
                    | (ApprovalLevel::Balanced, false) => 1,
                    _ => 3,
                };
                assert_eq!(count, expected, "{level:?}, blocked={blocked}");
            }
        }
    }

    #[tokio::test]
    async fn pagination_and_output_flags_prompt_once_or_three_times_at_all_levels() {
        for level in ApprovalLevel::ALL {
            for (decision, expected) in [
                (PermissionDecision::AllowMatching, 1),
                (PermissionDecision::AllowOnce, 3),
            ] {
                let fixture = TestFixture::new();
                let (tool, count, _) = harness(&fixture, decision);
                tool.yolo_mode.set_level(level);
                for cmd in PAGES {
                    assert!(approve(&tool, cmd).await.unwrap().is_some());
                }
                assert_eq!(count.load(Ordering::SeqCst), expected, "{level:?}");
                assert!(tool.sandbox.deny_network());
                assert!(tool.escape_requires_prompt(&fixture.project_root, PAGES[0]));
            }
        }
    }

    #[tokio::test]
    async fn parallel_reads_recheck_session_after_wait_and_revocation() {
        let f = TestFixture::new();
        let (tool, count, domains) = harness(&f, PermissionDecision::AllowMatching);
        let (a, b) = tokio::join!(approve(&tool, PAGES[0]), approve(&tool, PAGES[1]));
        let (key, _) = a.unwrap().unwrap();
        assert_eq!(b.unwrap().unwrap().0, key);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(tool.permissions.remove_session_rule(&key));
        approve(&tool, PAGES[2]).await.unwrap();
        for other in [
            "curl https://docs.example.org/other",
            "curl https://api.example.org/guide",
            "curl https://docs.example.org:8443/guide",
        ] {
            approve(&tool, other).await.unwrap();
        }
        assert_eq!(count.load(Ordering::SeqCst), 5);
        let read = Read::parse(PAGES[0]).unwrap();
        assert_ne!(key, read.key(&tool, Path::new("/another")));
        tool.sandbox.set_deny_network(false);
        tool.sandbox.set_deny_network(true);
        assert!(
            tool.permissions.user_rules().is_empty(),
            "expired grants should disappear from /permissions"
        );
        approve(&tool, PAGES[0]).await.unwrap();
        tool.yolo_mode.set_level(ApprovalLevel::Balanced);
        approve(&tool, PAGES[1]).await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 7);
        domains.add_session_rule("docs.example.org", Permission::Deny);
        assert!(approve(&tool, PAGES[0]).await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 7);
    }

    #[tokio::test]
    async fn network_allowed_preserves_effective_bash_ceiling() {
        for level in ApprovalLevel::ALL {
            for active in [true, false] {
                let f = TestFixture::new();
                let (tool, count, _) = harness(&f, PermissionDecision::AllowOnce);
                tool.yolo_mode.set_level(level);
                tool.sandbox.set_enabled(active);
                tool.sandbox.set_deny_network(false);
                let native = approve(&tool, PAGES[0]).await.unwrap().is_some();
                let expected = level < ApprovalLevel::AutoAccept
                    || (!active && level == ApprovalLevel::AutoAccept);
                assert_eq!(native, expected, "{level:?} {active}");
                assert_eq!(count.load(Ordering::SeqCst), usize::from(expected));
            }
        }
    }

    #[tokio::test]
    async fn denied_read_never_spawns_or_inherits_command_or_domain_grants() {
        let f = TestFixture::new();
        let (tool, count, domains) = harness(&f, PermissionDecision::Deny);
        domains.allow_for_session("docs.example.org");
        tool.permissions
            .allow_command_for_session(&f.project_root.canonicalize().unwrap(), PAGES[0])
            .unwrap();
        let result = tool
            .execute(json!({"command":PAGES[0], "escape_sandbox":true}))
            .await;
        assert!(
            result
                .err()
                .is_some_and(|e| e.to_string().contains("No shell command ran"))
        );
        tool.permissions
            .add_session_rule("curl *", Permission::Deny);
        assert!(approve(&tool, PAGES[1]).await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelled_or_forged_decision_creates_no_scoped_grant() {
        for decision in [
            None,
            Some(PermissionDecision::AllowForProject),
            Some(PermissionDecision::DenyForProject),
        ] {
            let f = TestFixture::new();
            let (mut tool, _, _) = harness(&f, PermissionDecision::AllowOnce);
            let (service, mut prompts) = InteractionService::new();
            tool.interaction = Arc::new(service);
            let cancel = tokio_util::sync::CancellationToken::new();
            let context =
                ToolExecutionContext::new("mock".into(), Arc::new(crate::output::StdoutSink))
                    .with_cancellation_token(cancel.clone());
            let reply = async {
                let Some(InteractionRequest::Permission { request_id, .. }) = prompts.recv().await
                else {
                    panic!("missing read prompt")
                };
                if let Some(decision) = decision {
                    tool.interaction
                        .respond(request_id, InteractionOutcome::Permission(decision))
                        .await
                        .unwrap();
                } else {
                    cancel.cancel();
                }
            };
            let (result, ()) = tokio::join!(
                tool.execute_with_context(json!({"command":PAGES[0]}), context),
                reply
            );
            assert!(result.is_err());
            assert!(tool.permissions.user_rules().is_empty());
        }
    }

    #[tokio::test]
    async fn wget_stdout_shares_only_the_controlled_resource_and_rechecks_rules() {
        let f = TestFixture::new();
        let (tool, count, _) = harness(&f, PermissionDecision::AllowMatching);
        approve(&tool, PAGES[0]).await.unwrap();
        let wget = "wget -qO- https://docs.example.org/guide?page=4";
        approve(&tool, wget).await.unwrap();
        approve(&tool, "wget -O - https://docs.example.org/guide")
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        tool.permissions
            .add_session_rule("wget *", Permission::Deny);
        assert!(approve(&tool, wget).await.is_err());
    }

    #[test]
    fn only_a_single_literal_anonymous_request_is_eligible() {
        for cmd in [
            "http --body POST https://docs.rs/test",
            "http -b https://docs.rs/test x=y",
            "xh --body --session user https://docs.rs/test",
            "xh -b https://docs.rs/test > file",
            "wget https://docs.example.org/guide",
            "wget -O file https://docs.example.org/guide",
            "wget -qO- --post-data=a https://docs.example.org/guide",
            "wget -qO- http://docs.example.org/guide",
            "curl https://u:p@docs.example.org/guide",
            "curl http://docs.example.org/guide",
            "curl https://127.0.0.1/guide",
            "curl https://docs.example.org/../guide",
            "curl https://docs.example.org/guide?page=12&token=x",
            "curl https://docs.example.org/guide?page=1234567",
            "curl https://docs.example.org/guide?search=test",
            "curl https://docs.example.org/guide?page=$n",
            "curl https://docs.example.org/guide#frag",
            "curl https://docs.example.org/guide%20data",
            "curl https://docs.example.org/guide https://docs.example.org/other",
            "curl -L https://docs.example.org/guide",
            "curl -b cookies.txt https://docs.example.org/guide",
            "curl -H 'Accept: text/plain' https://docs.example.org/guide",
            "curl -K config https://docs.example.org/guide",
            "curl -o file https://docs.example.org/guide",
            "curl -X POST https://docs.example.org/guide",
            "curl --data text https://docs.example.org/guide",
            "curl -T file https://docs.example.org/guide",
            "curl https://docs.example.org/guide | jq .",
            "curl https://docs.example.org/guide\npwd",
            "curl https://docs.example.org/guide > file",
        ] {
            assert!(Read::parse(cmd).is_none(), "{cmd}");
        }
    }
}
