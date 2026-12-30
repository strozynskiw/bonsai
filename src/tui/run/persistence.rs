//! TUI capture and restore adapters for the common persistence service.
use super::*;

mod restore;
mod snapshot;

#[cfg(test)]
pub(in crate::tui::run) use restore::normalize_lost_interactive_terminals;
pub(in crate::tui) use restore::{
    OtherCheckout, refresh_session_completion_choices, resume_session, resume_session_or_reopen,
};
pub(in crate::tui::run) use restore::{
    cached_model_signature, format_interrupted_sessions, install_rotated_agent,
    resume_latest_prior_session, resume_session_inner, rotate_persisted_session,
    set_session_identity_or_default, terminal_session_status,
};
#[cfg(unix)]
pub(in crate::tui) use snapshot::apply_session_rewind;
#[cfg(test)]
pub(in crate::tui::run) use snapshot::failed_persistence_flush_for_tests;
pub(in crate::tui::run) use snapshot::{
    PersistenceFlushResult, SnapshotFlushGate, apply_persistence_flush_result,
    persist_before_session_rotation, persist_changed_snapshots, persist_required_snapshot,
    plan_signature, spawn_changed_snapshot_flush, todo_signature, transcript_signature,
};

pub(in crate::tui) type PersistedSnapshotSignatures = crate::persistence::SessionSnapshotSignatures;

pub(in crate::tui::run) fn session_end_usage_summary(
    session_id: SessionId,
    provider: &str,
    model: &str,
    totals: &crate::agent::UsageTotals,
    saved_micros: Option<u64>,
) -> Option<String> {
    let has_usage =
        totals.prompt_tokens > 0 || totals.completion_tokens > 0 || totals.cost_micros.is_some();
    if !has_usage {
        return None;
    }

    let prompt_tokens = format_token_count(totals.prompt_tokens);
    let completion_tokens = format_token_count(totals.completion_tokens);
    let cost = crate::tui::widgets::sidebar::optional_cost_micros(totals.cost_micros);
    let saved = match saved_micros {
        Some(micros) if micros > 0 => format!(
            " · saved {}",
            crate::tui::widgets::sidebar::format_cost_micros(micros)
        ),
        _ => String::new(),
    };
    let provider_model = provider_model_label(provider, model);
    Some(format!(
        "bonsai session #{session_id} complete: {provider_model} · sent {prompt_tokens} tok · received {completion_tokens} tok · cost {cost}{saved}"
    ))
}

/// Derive a short, human-readable session title from the user's first prompt.
/// Used to seed the `/sessions` list with something more useful than the project
/// name when the agent never calls `set_session_title` itself. Whitespace
/// (including newlines) is collapsed and the result is capped, cutting on a word
/// boundary when possible. Returns `None` for blank input.
pub(in crate::tui::run) fn derive_session_title(input: &str) -> Option<String> {
    crate::persistence::derive_session_title(input)
}

/// One-line reminder, printed to the terminal after the TUI tears down, telling
/// the user how to bring the session that just closed back. `/resume <id>` works
/// inside bonsai; `bonsai -c` relaunches straight into the latest prior session
/// (which is this one immediately after quitting).
pub(in crate::tui::run) fn format_resume_hint(session_id: SessionId) -> String {
    format!(
        "Resume this session: /resume {session_id}  (or relaunch with `bonsai -c {session_id}`)"
    )
}

fn provider_model_label(provider: &str, model: &str) -> String {
    if model.contains('/') {
        model.to_string()
    } else {
        format!("{provider}/{model}")
    }
}

fn format_token_count(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(ch);
    }
    formatted
}
