//! Public developer services. Recognize a closed command before any I/O,
//! authorize its actual destination, then run only the typed operation.
//! The caller's shell command never receives automatic network access.
mod cargo;
mod git;
mod github;
mod npm;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, Url};

use super::{
    BashTool, GateVerdict, PreparedCommand, Read, ReadApproval, ReadPolicy, ToolExecutionContext,
    WebFetchTool,
};
use crate::interaction::{
    ApprovalScope, InteractionOutcome, InteractionRequest, PermissionDecision,
};
use crate::permissions::{Permission, PermissionMatch};
use crate::tool::bash::pipeline::Pipeline;
use crate::tool::risk::RiskTier;
use crate::tool::{ActionEffect, ActionPlan, ToolOutput};

#[derive(Debug, PartialEq, Eq)]
enum Operation {
    Https(Read),
    Github(github::View),
    Npm(npm::Lookup),
    GitRefs(git::RemoteRefs),
    Git(git::Fetch),
    Cargo(cargo::Fetch),
}

/// Whether the command is a lookup on a public developer service.
pub(super) async fn is_public_request(command: &str, cwd: &Path) -> bool {
    Operation::request(command, cwd).await.is_some()
}

impl Operation {
    // The first stage supplies data. Never compose an operation that
    // updates the workspace or a cache with an automatic filter grant.
    async fn request<'a>(command: &'a str, cwd: &Path) -> Option<(Self, Pipeline<'a>)> {
        let pipeline = Pipeline::parse(command)?;
        let op = if pipeline.filtered()
            && let Some(read) = Read::parse(pipeline.source)
        {
            Self::Https(read)
        } else {
            Self::parse(pipeline.source, cwd).await?
        };
        if pipeline.filtered()
            && !matches!(
                op,
                Self::Https(_) | Self::Github(_) | Self::Npm(_) | Self::GitRefs(_)
            )
        {
            return None;
        }
        Some((op, pipeline))
    }

    async fn parse(command: &str, cwd: &Path) -> Option<Self> {
        if command.len() > 512
            || !command
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" -_./:@,".contains(&c))
            || crate::redact::first_secret(command).is_some()
        {
            return None;
        }
        let words: Vec<_> = command.split_ascii_whitespace().collect();
        match words.as_slice() {
            ["gh", kind, "view", args @ ..] => {
                github::View::parse(kind, args, cwd).await.map(Self::Github)
            }
            ["npm", "view" | "info" | "show" | "v", args @ ..] => {
                npm::parse(args, cwd).map(Self::Npm)
            }
            ["git", "ls-remote", args @ ..] => {
                git::RemoteRefs::parse(args, cwd).await.map(Self::GitRefs)
            }
            ["git", "fetch", args @ ..] => git::Fetch::parse(args, cwd).await.map(Self::Git),
            ["cargo", "fetch", args @ ..] => cargo::Fetch::parse(args, cwd).await.map(Self::Cargo),
            _ => None,
        }
    }

    fn destination(&self) -> &Url {
        match self {
            Self::Https(read) => &read.url,
            Self::Github(lookup) => &lookup.url,
            Self::Npm(lookup) => &lookup.url,
            Self::GitRefs(query) => &query.url,
            Self::Git(fetch) => &fetch.url,
            Self::Cargo(fetch) => &fetch.registry,
        }
    }

    fn plan(&self, pipeline: &Pipeline<'_>) -> ActionPlan {
        use ActionEffect::{CodeExecution, ExternalWrite, Network, WorkspaceWrite};
        if pipeline.filtered() {
            return ActionPlan::new(
                "bash.https",
                format!(
                    "anonymous read · {} · offline filters",
                    self.destination().host_str().unwrap_or_default()
                ),
                [Network, CodeExecution],
            );
        }
        match self {
            Self::Https(_) | Self::Github(_) | Self::Npm(_) => ActionPlan::new(
                "bash.https",
                format!(
                    "public metadata · {}",
                    self.destination().host_str().unwrap_or_default()
                ),
                [Network],
            ),
            Self::GitRefs(query) => ActionPlan::new(
                "bash.git-ls-remote",
                format!(
                    "isolated Git references · {}",
                    query.url.host_str().unwrap_or_default()
                ),
                [Network, CodeExecution],
            ),
            Self::Git(fetch) => ActionPlan::new(
                "bash.git-fetch",
                format!(
                    "isolated Git fetch · {}",
                    fetch.url.host_str().unwrap_or_default()
                ),
                [Network, WorkspaceWrite, CodeExecution],
            ),
            Self::Cargo(_) => ActionPlan::new(
                "bash.cargo-fetch",
                "locked crates.io cache",
                [Network, ExternalWrite, CodeExecution],
            ),
        }
    }
}

/// Read only small, ordinary project files. A symlink or special file
/// cannot provide a remote URL, registry or list of package names.
async fn project_text(path: &Path, limit: u64) -> Option<String> {
    use tokio::io::AsyncReadExt;
    if tokio::fs::canonicalize(path).await.ok()? != path {
        return None;
    }
    let meta = tokio::fs::symlink_metadata(path).await.ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut text = String::new();
    tokio::fs::File::open(path)
        .await
        .ok()?
        .take(limit + 1)
        .read_to_string(&mut text)
        .await
        .ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

fn no_config(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

impl ReadPolicy {
    // Whole-command matching checks normalized segments. Also check each
    // literal spelling, including decisions bound to an exact cwd and argv.
    fn restrict_command(&mut self, tool: &BashTool, cwd: &Path, command: &str) {
        let command = command.to_owned();
        match tool
            .permissions
            .check_command_detailed(cwd, &command, std::slice::from_ref(&command))
        {
            Err(denied) => self.restrict(denied),
            Ok(check) => {
                for rule in check.permissions.into_iter().chain(check.exact_approval) {
                    self.restrict(rule);
                }
            }
        }
    }

    // A synonym or a second name for the destination may require more
    // consent. It must never authorize the original command.
    fn restrict(&mut self, rule: PermissionMatch) {
        if rule.permission == Permission::Deny {
            self.permission = rule;
            self.verdict = GateVerdict::Deny;
        } else if rule.permission == Permission::Ask && rule.source.is_remembered() {
            self.explicit_ask = true;
            if self.verdict != GateVerdict::Deny {
                self.permission = rule;
            }
        }
    }
}

impl BashTool {
    fn public_policy(
        &self,
        web: &WebFetchTool,
        prepared: &PreparedCommand,
        operation: &Operation,
    ) -> ReadPolicy {
        let read = Read {
            method: Method::GET,
            url: operation.destination().clone(),
        };
        let mut policy = self.read_policy(web, prepared, &read);
        let command = &prepared.command;
        let (source, rest) = command.split_once('|').unwrap_or((command, ""));
        if !rest.is_empty() {
            policy.restrict_command(self, &prepared.cwd, command);
            for stage in command.split('|') {
                policy.restrict_command(self, &prepared.cwd, stage.trim());
            }
        }
        // An npm alias may tighten the policy, but cannot bypass a stored
        // ask or deny for the equivalent npm view operation.
        if matches!(operation, Operation::Npm(_)) {
            let args = source.split_ascii_whitespace().skip(2).collect::<Vec<_>>();
            let canonical = format!("npm view {}", args.join(" "));
            if canonical != *command {
                policy.restrict_command(self, &prepared.cwd, &canonical);
            }
            if !rest.is_empty() {
                policy.restrict_command(
                    self,
                    &prepared.cwd,
                    &format!("{canonical} | {}", rest.trim()),
                );
            }
        }
        // A github.com deny must also cover the REST API the adapter uses.
        if read.url.host_str() == Some("api.github.com") {
            let mut repo = read.url;
            if repo.set_host(Some("github.com")).is_err() {
                policy.verdict = GateVerdict::Deny;
                return policy;
            }
            policy.restrict(web.scoped_permission(&repo));
        }
        // These typed downloads write to Git refs or the Cargo cache before
        // the normal shell gate. Keep their one-time prompt during a repair.
        if matches!(operation, Operation::Git(_) | Operation::Cargo(_))
            && crate::tool::repair_scope::active()
        {
            policy.explicit_ask = true;
        }
        // The raw shell forms of npm view and cargo fetch can be unknown
        // executables. Rate only this closed operation as network access.
        // Never feed this verdict back into the ordinary spawn path.
        if policy.verdict != GateVerdict::Deny {
            policy.verdict =
                crate::tool::authorization_verdict(policy.permission, RiskTier::High, policy.level);
        }
        policy
    }

    fn public_allowed(&self, policy: &ReadPolicy, op: &Operation, approval: ReadApproval) -> bool {
        policy.blocked
            && policy.explicit_ask == (approval == ReadApproval::Once)
            && policy.level.prefers_sandbox_variants()
            && matches!(policy.verdict, GateVerdict::AutoApproved { .. })
            && match op {
                Operation::Https(read) => read.automatic_target(&self.sandbox),
                _ => op
                    .destination()
                    .domain()
                    .is_some_and(|host| self.sandbox.auto_service_host(host)),
            }
    }

    pub(super) async fn try_public_command(
        &self,
        web: &WebFetchTool,
        prepared: &PreparedCommand,
        context: Option<&ToolExecutionContext>,
    ) -> Result<Option<ToolOutput>> {
        if !self.automatic_context(prepared, context)
            || !self.yolo_mode.level().prefers_sandbox_variants()
            || !self.sandbox.auto_https_enabled()
        {
            return Ok(None);
        }
        let command = &prepared.command;
        let cwd = &prepared.cwd;
        let Some((op, pipeline)) = Operation::request(command, cwd).await else {
            return Ok(None);
        };
        let key = self.exception_key(
            cwd,
            &format!("public:{command}"),
            "public developer service",
        );
        let plan = op.plan(&pipeline).with_risk_tier(RiskTier::High);
        let policy = self.public_policy(web, prepared, &op);
        if policy.verdict == GateVerdict::Deny {
            self.authorization_ledger
                .record(
                    &plan,
                    policy.permission,
                    policy.level,
                    "deny",
                    "command or service denied",
                )
                .await?;
            bail!("Public request denied by command or domain policy");
        }
        let approval = if policy.explicit_ask {
            ReadApproval::Once
        } else {
            ReadApproval::Automatic
        };
        if !self.public_allowed(&policy, &op, approval) {
            return Ok(None);
        }
        // Never repeat a failed anonymous attempt indefinitely. Only an
        // explicit retry can reach the regular, interactive escalation path.
        if prepared.escape_sandbox && !pipeline.filtered() && self.confined_failures.take(cwd, &key)
        {
            return Ok(None);
        }
        let cancel = context
            .and_then(ToolExecutionContext::cancellation_token)
            .unwrap_or_default();
        if policy.explicit_ask {
            let filters = if pipeline.filtered() {
                "\nSystem filters run offline with no project writes."
            } else {
                ""
            };
            let prompt = format!(
                "{command}\nBonsai public service · anonymous HTTPS to {} · no credentials\n{}{filters}",
                op.destination().host_str().unwrap_or_default(),
                match &op {
                    Operation::Https(_) => "Bonsai HTTP client · checks /robots.txt · no redirects",
                    Operation::Github(_) | Operation::Npm(_) =>
                        "Bonsai HTTP client · read metadata",
                    Operation::GitRefs(_) => "List remote references in private staging",
                    Operation::Git(_) =>
                        "Fetch into private staging, then update local Git refs offline",
                    Operation::Cargo(_) =>
                        "Write verified archives to the Cargo cache, then run Cargo offline",
                }
            );
            let answer = self
                .interaction
                .request_with_cancellation(
                    move |request_id| InteractionRequest::Permission {
                        request_id,
                        command: prompt,
                        origin: None,
                        scope: ApprovalScope::Once,
                    },
                    cancel.clone(),
                )
                .await;
            if !matches!(
                answer,
                Ok(InteractionOutcome::Permission(
                    PermissionDecision::AllowOnce
                ))
            ) {
                self.authorization_ledger
                    .record(
                        &plan,
                        policy.permission,
                        policy.level,
                        "deny",
                        "public operation declined",
                    )
                    .await?;
                bail!("Anonymous operation declined or approval unavailable");
            }
        }
        let validate = || {
            ensure!(
                self.exception_key(
                    cwd,
                    &format!("public:{command}"),
                    "public developer service"
                ) == key
                    && self.automatic_context(prepared, context)
                    && self.public_allowed(&self.public_policy(web, prepared, &op), &op, approval)
                    && !cancel.is_cancelled(),
                "Public network approval changed or revoked"
            );
            Ok(())
        };
        self.authorization_ledger
            .record(
                &plan,
                policy.permission,
                policy.level,
                "allow",
                if policy.explicit_ask {
                    "public service approved once"
                } else {
                    "automatic public service operation without credentials"
                },
            )
            .await?;
        self.run_pre_bash_hook(command, context).await?;
        let execute = async {
            validate()?;
            ensure!(
                Operation::request(command, cwd)
                    .await
                    .as_ref()
                    .is_some_and(|(current, stages)| current == &op && stages == &pipeline),
                "Public service target changed before execution"
            );
            let mut text = match &op {
                Operation::Https(read) => {
                    let (body, truncated) = web
                        .anonymous_text(&read.url, read.method.clone(), &validate)
                        .await?;
                    ensure!(!truncated, "HTTPS response too large to filter");
                    Ok(body)
                }
                Operation::GitRefs(query) => query.run(self, context, &validate).await,
                Operation::Github(lookup) => {
                    let bytes = web.public_bytes(&lookup.url, &validate).await?;
                    lookup.render(&bytes)
                }
                Operation::Npm(lookup) => {
                    let bytes = web.public_bytes(&lookup.url, &validate).await?;
                    lookup.render(&bytes)
                }
                Operation::Git(fetch) => fetch.run(self, prepared, context, &validate).await,
                Operation::Cargo(fetch) => fetch.run(self, web, prepared, context, &validate).await,
            }?;
            if pipeline.filtered() && matches!(op, Operation::Github(_) | Operation::Npm(_)) {
                text.push('\n');
            }
            pipeline
                .apply(text, &self.sandbox, context, &validate)
                .await
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => bail!("Public request cancelled"),
            result = tokio::time::timeout(Duration::from_secs(prepared.timeout_secs), execute) =>
                result.context("Public operation timed out").and_then(|value| value),
        };
        let rendered = match result {
            Ok(body) => body,
            Err(error) => {
                self.run_post_bash_hooks(
                    command,
                    Some(1),
                    "Public service operation failed",
                    context,
                )
                .await;
                if pipeline.filtered() {
                    return Err(error.context("Public pipeline failed. No shell retry."));
                }
                self.confined_failures.record(cwd, &key);
                if error.is::<crate::tool::webfetch::PublicRateLimit>() {
                    return Err(error);
                }
                return Err(error.context("Anonymous operation failed. No automatic retry. If the original client is required, request approval with escape_sandbox=true."));
            }
        };
        let text = crate::tool::output::cap_text(
            rendered,
            self.output_budget.max_output_chars,
            "Request fewer fields.",
        );
        self.run_post_bash_hooks(command, Some(0), &text, context)
            .await;
        Ok(Some(ToolOutput::untrusted_context(
            format!(
                "Bonsai public service · {}",
                op.destination().host_str().unwrap_or_default()
            ),
            &text,
        )))
    }
}
