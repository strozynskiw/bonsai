//! Optional, conversation-only grants for a small grammar of related commands.
//! A recipe discards only named variable arguments. Every other argument must
//! either be bound into the key or prevent a family from being offered.
use std::path::Path;

#[cfg(test)]
mod automatic;
mod inspect;
#[cfg(test)]
mod tests;
mod verify;
use inspect::{forge, git, inspect, search};
use verify::{build_task, cargo, go_test, lint, node_tests, pytest, scripts};

use super::command::tokenize_shell;
use super::pipeline::{cluster, literal_syntax, number, window};
use super::{BashCapability, BashTool, PreparedCommand, RunMode};
use crate::interaction::SandboxAccess;
use crate::permissions::Permission;
use crate::tool::risk::{RiskTier, classify_bash, looks_like_sensitive_path};

#[derive(Debug)]
pub(super) struct Family {
    pub key: String,
    pub detail: &'static str,
}

#[derive(Debug)]
pub(super) struct SandboxFamily {
    pub grant: Family,
    pub access: SandboxAccess,
}

#[derive(Debug, PartialEq, Eq)]
struct Recipe {
    fixed: Vec<String>,
    target: Option<String>,
    detail: &'static str,
}

impl Recipe {
    fn is_inspection(&self) -> bool {
        matches!(
            self.fixed[0].as_str(),
            "file preview" | "ls" | "du" | "rg" | "grep" | "fd" | "find" | "jq" | "git"
        )
    }

    fn new(fixed: &[&str], detail: &'static str) -> Self {
        Self {
            fixed: fixed.iter().map(|s| s.to_string()).collect(),
            target: None,
            detail,
        }
    }

    fn at(mut self, operand: &str) -> Option<Self> {
        let path = operand.strip_prefix("./").unwrap_or(operand);
        if path != "."
            && (path.starts_with('-')
                || path.contains(['\t', '*'])
                || path.split('/').any(|p| p.is_empty() || p.starts_with('.'))
                || looks_like_sensitive_path(&path.to_ascii_lowercase()))
        {
            return None;
        }
        self.target = Some(path.to_string());
        Some(self)
    }

    fn from_prepared(prepared: &PreparedCommand) -> Option<Self> {
        let recipe = Self::parse(&prepared.command)?;
        if prepared.requested_command != prepared.command
            && Self::parse(&prepared.requested_command)? != recipe
        {
            return None;
        }
        Some(recipe)
    }

    fn parse(command: &str) -> Option<Self> {
        // Check the original spelling, before tokenization can erase quoting,
        // newlines or substitutions. In particular, never strip env or wrappers.
        if command.len() > 4096 || !literal_syntax(command) {
            return None;
        }
        let mut pipeline = command.split('|');
        let words = tokenize_shell(pipeline.next()?)?;
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        if words.iter().any(|w| w.is_empty()) || words.len() > 64 {
            return None;
        }
        let mut recipe = match words.as_slice() {
            ["git", args @ ..] => git(args),
            [program @ ("gh" | "glab"), args @ ..] => forge(program, args),
            ["rg" | "grep", args @ ..] => search(words[0], args),
            ["cargo", verb, args @ ..] => cargo(verb, args),
            ["pytest", args @ ..] => pytest(&["pytest"], args),
            [python @ ("python" | "python3"), "-m", "pytest", args @ ..] => {
                pytest(&[python, "-m", "pytest"], args)
            }
            ["go", "test", args @ ..] => go_test(args),
            [runner @ ("make" | "mvn" | "gradle"), target, args @ ..] => {
                build_task(runner, target, args)
            }
            ["docker", verb @ ("ps" | "images"), flags @ ..]
                if flags.iter().all(|f| {
                    matches!(
                        *f,
                        "-a" | "--all" | "-q" | "--quiet" | "-aq" | "-qa" | "--no-trunc"
                    )
                }) =>
            {
                Some(Self::new(
                    &["docker", verb],
                    "Same Docker listing, display flags may vary",
                ))
            }
            ["docker", "logs", args @ .., container]
                if literal(container)
                    && (args.is_empty() || matches!(args, ["--tail", n] if number(n))) =>
            {
                Some(Self::new(
                    &["docker", "logs", container],
                    "Same container logs, line count may vary",
                ))
            }
            [runner @ ("npm" | "pnpm" | "yarn" | "bun"), args @ ..] => scripts(runner, args),
            ["node", "--test", args @ ..] => node_tests(args),
            [
                prog @ ("ruff" | "eslint" | "mypy" | "black" | "prettier"),
                args @ ..,
            ] => lint(prog, args),
            [prog, args @ ..] => inspect(prog, args),
            _ => None,
        }?;
        // Never introduce another process through a grant. For an existing
        // display pipeline only the window size can change.
        for stage in pipeline {
            let tokens = tokenize_shell(stage)?;
            let stage: Vec<_> = tokens.iter().map(String::as_str).collect();
            let [op @ ("head" | "tail"), args @ ..] = stage.as_slice() else {
                return None;
            };
            if !window(args) {
                return None;
            }
            recipe.fixed.push(format!("| {op}"));
        }
        Some(recipe)
    }
}

fn literal(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.contains([' ', '\t', '*'])
        && !s.contains("..")
        && !s.starts_with('/')
}

// A chain of independent inspections can stay in the normal sandbox. This
// never creates a family grant: every segment still goes through Bash policy.
fn local_inspections(command: &str) -> bool {
    command.len() <= 4096
        && command.split("&&").all(|part| {
            let mut pipeline = part.split('|');
            let Some(source) = pipeline.next() else {
                return false;
            };
            let source = source.trim_matches([' ', '\t']);
            let inspection = Recipe::parse(source).is_some_and(|recipe| recipe.is_inspection())
                || crate::tool::risk::is_bare_local_read(source);
            inspection && pipeline.all(|stage| super::pipeline::filter_words(stage).is_some())
        })
}

impl BashTool {
    /// A family is an alternative to an ordinary prompt, never permission to
    /// start a PTY, a background job, or an unconfined retry.
    pub(super) async fn command_family(&self, prepared: &PreparedCommand) -> Option<Family> {
        let level = self.yolo_mode.level().for_bash(self.sandbox.is_active());
        if level.auto_approves(RiskTier::High)
            || self.capability != BashCapability::Coding
            || !matches!(prepared.mode, RunMode::Foreground)
            || prepared.escape_sandbox
            || self.interaction.is_noninteractive()
            || !prepared.cwd.starts_with(&self.canonical_project_root)
        {
            return None;
        }
        let tier = classify_bash(&prepared.analysis);
        if tier == RiskTier::Destructive || level.auto_approves(tier) {
            return None;
        }
        let recipe = Recipe::from_prepared(prepared)?;
        // Only a dedicated, repository-bound forge read can cover a high
        // tier. It cannot grant network access or run without confinement.
        if matches!(recipe.fixed[0].as_str(), "gh" | "glab") {
            if !self.sandbox.is_active() || self.sandbox.deny_network() {
                return None;
            }
        } else if tier > RiskTier::Medium {
            return None;
        }
        // Project verification runs repository code, even when classed as a
        // routine check. Only offer reusable variants under active confinement.
        if !self.sandbox.is_active() && (tier != RiskTier::ReadOnly || recipe.fixed[0] == "cargo") {
            return None;
        }
        self.bind_family(prepared, recipe, tier, "command", "similar commands")
            .await
    }

    /// Keep simple workspace inspections confined even if the caller asked
    /// for an unnecessary escape. Failed confined runs retain their retry.
    pub(super) fn confined_inspection(&self, prepared: &PreparedCommand) -> bool {
        self.yolo_mode.level().prefers_sandbox_variants()
            && prepared.cwd.starts_with(&self.canonical_project_root)
            && classify_bash(&prepared.analysis) == RiskTier::ReadOnly
            && prepared.requested_command == prepared.command
            && self.family_rules_permit(&prepared.cwd, &prepared.command, &prepared.analysis)
            && local_inspections(&prepared.command)
    }

    /// Authority for an escape is separate from all ordinary command rules.
    /// Never reuse an unrestricted escape for a build, script or test runner.
    pub(super) async fn sandbox_family(&self, prepared: &PreparedCommand) -> Option<SandboxFamily> {
        if !self.yolo_mode.level().prefers_sandbox_variants()
            || !self.sandbox.is_active()
            || self.capability != BashCapability::Coding
            || self.interaction.is_noninteractive()
            || !prepared.escape_sandbox
            || !matches!(prepared.mode, RunMode::Foreground)
            || prepared.parallel
            || !prepared.cwd.starts_with(&self.canonical_project_root)
            || prepared.requested_command.contains('|')
            || !self.family_rules_permit(&prepared.cwd, &prepared.command, &prepared.analysis)
        {
            return None;
        }
        let tier = classify_bash(&prepared.analysis);
        if tier == RiskTier::Destructive {
            return None;
        }
        let recipe = Recipe::from_prepared(prepared)?;
        let (access, namespace, label) = match recipe.fixed[0].as_str() {
            // Only ps, images and logs with a fixed container qualify. These
            // inspections may need the Docker socket outside the sandbox.
            "docker" if tier <= RiskTier::Medium => (
                SandboxAccess::Outside,
                "escape",
                "sandbox escape · Docker inspection",
            ),
            "gh" | "glab" if self.sandbox.process_network_denied() => {
                (SandboxAccess::Network, "network", "sandbox network only")
            }
            "cargo" | "go" | "pytest" | "python" | "python3" | "node" | "npm" | "pnpm" | "yarn"
            | "bun" | "make" | "mvn" | "gradle"
                if tier <= RiskTier::Medium && self.sandbox.process_network_denied() =>
            {
                (SandboxAccess::Network, "network", "sandbox network only")
            }
            _ => return None,
        };
        let grant = self
            .bind_family(prepared, recipe, tier, namespace, label)
            .await?;
        Some(SandboxFamily { grant, access })
    }

    async fn bind_family(
        &self,
        prepared: &PreparedCommand,
        recipe: Recipe,
        tier: RiskTier,
        namespace: &str,
        label: &str,
    ) -> Option<Family> {
        if let Some(target) = &recipe.target {
            let path = prepared.cwd.join(target);
            let resolved = tokio::fs::canonicalize(&path).await.ok()?;
            if resolved != path || !resolved.starts_with(&self.canonical_project_root) {
                return None;
            }
        }
        let fixed = recipe.fixed.join(" ");
        let target = recipe.target.as_deref().unwrap_or("");
        let key = self.exception_key(
            &prepared.cwd,
            &format!(
                "family.v1:{namespace}:{tier:?}:{:?}:{:?}",
                recipe.fixed, recipe.target
            ),
            &format!("{label} · {fixed} {target} · {}", recipe.detail),
        );
        Some(Family {
            key,
            detail: recipe.detail,
        })
    }

    pub(super) fn family_rules_permit(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &super::CommandAnalysis,
    ) -> bool {
        self.permissions
            .check_command_detailed(cwd, command, analysis.permission_commands())
            .is_ok_and(|check| {
                check
                    .permissions
                    .iter()
                    .chain(check.exact_approval.iter())
                    .all(|rule| {
                        rule.permission != Permission::Deny
                            && !(rule.permission == Permission::Ask && rule.source.is_remembered())
                    })
            })
    }

    pub(super) async fn validate_sandbox_family(
        &self,
        prepared: &PreparedCommand,
        access: SandboxAccess,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.sandbox_family(prepared).await.is_some_and(|f| {
                f.access == access && self.permissions.has_exception(&f.grant.key)
            }),
            "Sandbox variant was changed or revoked before execution"
        );
        Ok(())
    }

    pub(super) async fn validate_family(
        &self,
        prepared: &PreparedCommand,
        key: &str,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.command_family(prepared)
                .await
                .is_some_and(|scope| scope.key == key)
                && self.family_rules_permit(&prepared.cwd, &prepared.command, &prepared.analysis)
                && self.permissions.has_exception(key),
            "Similar-command permission changed or was revoked. Evaluate this command again."
        );
        Ok(())
    }
}
