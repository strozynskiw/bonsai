//! Use the verifier's structured ledger. Shell exit status and completion
//! prose alone cannot establish what ran or which inputs it covered.
use super::records::{Catalog, Document, Kind, Origin};
use crate::verification::{
    VerificationBinding as Binding, VerificationCheckRecord, VerificationRunRecord,
};
use std::collections::BTreeMap;

/// Row reserved by `project` for a local comparison. Delivery stays immutable.
pub(super) const CURRENT_INPUTS: usize = 2;

fn delivery(check: &VerificationCheckRecord) -> String {
    match (&check.binding, &check.delivered_binding) {
        (Some(Binding::Bound { digest: a, .. }), Some(Binding::Bound { digest: b, .. }))
            if !a.is_empty() && !b.is_empty() =>
        {
            if a == b {
                "Inputs matched at delivery".into()
            } else {
                "Inputs changed before delivery".into()
            }
        }
        (Some(Binding::Blocked { reason }), _) | (_, Some(Binding::Blocked { reason })) => {
            format!("Comparison blocked · {}", reason.label().replace('_', " "))
        }
        _ => "No comparison at delivery".into(),
    }
}

/// Keep the public check summary and the identifiers needed for an
/// explicit comparison, without duplicating a potentially huge file map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Check {
    origin: Origin,
    detail: Document,
    call: Option<String>,
    command: String,
    comparison: Option<Comparison>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Comparison {
    pub root: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    pub command: String,
    pub digest: String,
    /// The recorded side decides how the current files are read.
    pub capture: crate::agent::WorkspaceCapture,
}

pub(crate) fn project(run: &VerificationRunRecord) -> impl Iterator<Item = Check> + '_ {
    run.checks.iter().enumerate().map(|(index, check)| {
        let status = check.status.label().replace('_', " ");
        let reason = check.terminal_reason_kind.or(run.terminal_reason_kind);
        let summary = match (check.status, reason) {
            (crate::verification::VerificationCheckStatus::Pending, Some(reason)) => {
                reason.label().replace('_', " ")
            }
            _ => status,
        };
        let mut rows = vec![
            format!("Recorded {} · {summary}", run.kind.label()),
            delivery(check),
            "Current workspace unverified".to_string(),
            format!("Attempts · {}", check.attempt_count),
            format!("$ {}", check.command),
            format!("Run · {}", run.status.label().replace('_', " ")),
        ];
        if let Some(Binding::Bound { identity, .. }) = &check.binding {
            rows.push(format!("Directory · {}", identity.command_cwd));
        }
        if let Some(code) = check.exit_code {
            rows.push(format!("Shell exit · {code}"));
        }
        if let Some(reason) = reason {
            rows.push(format!("Reason · {}", reason.label().replace('_', " ")));
        }
        let comparison = match &check.binding {
            Some(Binding::Bound { digest, identity })
                if !digest.is_empty() && !check.command.trim().is_empty() =>
            {
                rows.push("b  Compare recorded inputs".into());
                Some(Comparison {
                    root: identity.project_root.clone().into(),
                    cwd: identity.command_cwd.clone().into(),
                    command: check.command.clone(),
                    digest: digest.clone(),
                    capture: match identity.repository_root {
                        Some(_) => crate::agent::WorkspaceCapture::Git,
                        None => crate::agent::WorkspaceCapture::FilesOnly,
                    },
                })
            }
            _ => None,
        };
        let call = if check.shared_job_key.is_none() && run.shared_job_key.is_none() {
            check.tool_call_id.clone()
        } else {
            None
        };
        Check {
            origin: Origin::Check(run.started_at_ms, index),
            detail: Document::text(Kind::Check, &check.name, &rows.join("\n"), &summary),
            command: check.command.clone(),
            call,
            comparison,
        }
    })
}

impl Catalog {
    pub(super) fn add_checks(
        &mut self,
        checks: impl IntoIterator<Item = Check>,
        commands: &BTreeMap<&str, Option<(usize, String)>>,
    ) -> Vec<usize> {
        let start = self.docs.len();
        for check in checks {
            let index = self.docs.len();
            self.origins.insert(index, check.origin);
            let mut detail = check.detail;
            if let Some(scope) = check.comparison {
                self.comparisons.insert(index, scope);
            }
            let hint = if let Some(id) = check.call.as_deref()
                && let Some(Some((doc, command))) = commands.get(id)
                && crate::verification::command_key(command)
                    == crate::verification::command_key(&check.command)
            {
                self.check_outputs.insert(index, *doc);
                "o  Open recorded command output"
            } else {
                "No unique local output linked."
            };
            detail.rows.push(super::records::Row::plain(hint));
            self.docs.push(detail);
        }
        (start..self.docs.len()).collect()
    }
}

impl Comparison {
    /// Compare only a recorded check belonging to this project. The command
    /// string scopes input discovery and is never passed to a shell.
    pub(super) async fn compare(&self, root: &std::path::Path) -> Result<String, &'static str> {
        if self.root != root || !self.cwd.starts_with(root) {
            return Err("Different project or working directory.");
        }
        let cwd = tokio::fs::canonicalize(&self.cwd)
            .await
            .map_err(|_| "Directory unavailable.")?;
        if cwd != self.cwd {
            return Err("Working directory changed.");
        }
        let current = crate::agent::capture_verification_workspace_identity(
            root,
            &cwd,
            &self.command,
            self.capture,
        )
        .await
        .map_err(|_| "Cannot read current inputs.")?;
        let digest = current
            .digest()
            .map_err(|_| "Input comparison unavailable.")?;
        let now = crate::util::time::now_ms();
        let time = format!(
            "{} {:02}:{:02}:{:02} UTC",
            crate::util::time::utc_date_string(now),
            now / 3600000 % 24,
            now / 60000 % 60,
            now / 1000 % 60
        );
        let label = if self.digest == digest {
            "Inputs matched"
        } else {
            "Inputs differed"
        };
        Ok(format!("{label} at {time}"))
    }
}
