//! Freshness of project checks in trusted commit previews.

/// Compare the active project's checks in the trusted Finish preview task.
/// A narrower filter or a repeated formatter cannot cover a missing command.
pub(crate) async fn checks_label(
    root: &std::path::Path,
    config: &crate::config::VerificationConfig,
    runs: &[crate::verification::VerificationRunRecord],
) -> String {
    use crate::verification::{VerificationProfile, VerificationRunStatus as Status, command_key};

    if runs.iter().all(|run| run.checks.is_empty()) {
        return "no checks recorded".into();
    }
    let workflow = VerificationProfile::resolve(root, config).check_run(None);
    let Ok(root) = tokio::fs::canonicalize(root).await else {
        return "checks unverified".into();
    };
    let Some(workflow) = workflow else {
        return last_check_label(&root, runs)
            .await
            .unwrap_or_else(|| "no project checks".into());
    };
    let mut latest = workflow
        .checks
        .iter()
        .map(|check| (command_key(&check.command), None))
        .collect::<std::collections::BTreeMap<_, _>>();
    for run in runs {
        for check in &run.checks {
            let mut key = command_key(&check.command);
            if !latest.contains_key(&key)
                && let Some(primary) = check.primary_test()
            {
                key = command_key(primary);
            }
            let Some(slot) = latest.get_mut(&key) else {
                continue;
            };
            // Unattempted siblings have a delivery location but no launch binding.
            if let Some(crate::verification::VerificationBinding::Bound { identity, .. }) =
                check.binding.as_ref().or(check.delivered_binding.as_ref())
                && (std::path::Path::new(&identity.command_cwd) != root.as_path()
                    || std::path::Path::new(&identity.project_root) != root.as_path())
            {
                continue;
            }
            // A retry can update a record in place. Ledger order breaks ties.
            let at = check
                .completed_at_ms
                .or(run.finished_at_ms)
                .unwrap_or(run.started_at_ms);
            if slot.is_none_or(|(time, _, _)| at >= time) {
                *slot = Some((at, run, check));
            }
        }
    }

    let total = latest.len();
    let preview = crate::agent::VerificationPreview::new(
        &root,
        latest
            .values()
            .flatten()
            .map(|(_, _, check)| check.command.as_str())
            .collect(),
    );
    // Bound the command-specific work even when their file inputs differ.
    use futures::StreamExt;
    let mut pending = futures::stream::FuturesUnordered::new();
    let mut results = Vec::with_capacity(total);
    for &(_, run, check) in latest.values().flatten() {
        pending.push(current_check(&preview, run, check));
        if pending.len() == 2 {
            results.extend(pending.next().await);
        }
    }
    while let Some(result) = pending.next().await {
        results.push(result);
    }
    if results.is_empty() {
        return "other checks only".into();
    }
    let passed = results
        .iter()
        .filter(|&&status| status == Status::Passed)
        .count();
    for (status, detail) in [
        (Status::Failed, "failed"),
        (Status::Interrupted, "interrupted"),
        (Status::Blocked, "blocked"),
        (Status::Unstable, "unstable"),
        (Status::Stale, "outdated"),
        (Status::Running, "running"),
        (Status::Incomplete, "incomplete"),
    ] {
        if results.contains(&status) {
            return format!("{passed}/{total} passed · {detail}");
        }
    }
    format!("{passed}/{total} checks passed")
}

/// A single observed command is evidence about that check alone. Retries move
/// to the end of the ledger. Never fall back to an older pass.
async fn last_check_label(
    root: &std::path::Path,
    runs: &[crate::verification::VerificationRunRecord],
) -> Option<String> {
    use crate::verification::{
        VerificationBinding, VerificationCheckStatus, VerificationRunStatus as Status,
        VerificationTerminalReason,
    };

    let run = runs.last()?;
    let [check] = run.checks.as_slice() else {
        return None;
    };
    let VerificationBinding::Bound { identity, .. } = check.binding.as_ref()? else {
        return None;
    };
    if std::path::Path::new(&identity.project_root) != root
        || std::path::Path::new(&identity.command_cwd) != root
        || check.tool_call_id.is_none()
        || check.completed_at_ms.is_none()
        || (check.status == VerificationCheckStatus::Passed && check.attempt_count == 0)
    {
        return None;
    }
    if check.status == VerificationCheckStatus::Pending
        && check.terminal_reason_kind == Some(VerificationTerminalReason::UserSkipped)
    {
        return Some("last check skipped".into());
    }
    if let Some(detail) = run.unconfirmed_fallback() {
        return Some(detail);
    }
    let preview = crate::agent::VerificationPreview::new(root, vec![&check.command]);
    let detail = match current_check(&preview, run, check).await {
        Status::Stale => "outdated",
        status => status.label(),
    };
    Some(format!("last check {detail}"))
}

/// A delivery match alone says nothing about edits made since the run.
/// Recompute just the recorded inputs, never the command itself.
async fn current_check<'a>(
    preview: &crate::agent::VerificationPreview<'a>,
    run: &crate::verification::VerificationRunRecord,
    check: &'a crate::verification::VerificationCheckRecord,
) -> crate::verification::VerificationRunStatus {
    use crate::verification::{VerificationCheckStatus, VerificationRunStatus as Status};
    if check.status.is_failure() {
        return Status::Failed;
    }
    // A sibling's failure does not determine this command's result.
    // It may have passed earlier or never have run.
    let failed_sibling =
        run.status == Status::Failed && run.checks.iter().any(|other| other.status.is_failure());
    if run.status != Status::Passed && !failed_sibling {
        return run.status;
    }
    if check.status != VerificationCheckStatus::Passed || check.exit_code != Some(0) {
        return Status::Incomplete;
    }
    // A check skipped after a failure lacks a launch binding. That alone
    // invalidates the run-wide comparison. Still require this check's own
    // launch, delivery and current inputs to agree.
    let stopped_early = failed_sibling
        && run.observed_final_workspace == Some(false)
        && run.workspace_changes_after_last_check.is_empty()
        && run.checks.iter().any(|other| {
            other.status == VerificationCheckStatus::Pending && other.binding.is_none()
        });
    let Some(saved) = check
        .delivered_identity()
        .filter(|_| run.observed_final_workspace == Some(true) || stopped_early)
    else {
        return Status::Stale;
    };
    match preview.identity(&check.command).await {
        Ok(current) if &current == saved => Status::Passed,
        Ok(_) => Status::Stale,
        Err(_) => Status::Blocked,
    }
}
