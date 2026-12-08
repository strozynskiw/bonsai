//! Compatibility for exact progress lines older servers recorded as notices.
//! Match complete internal messages only; surrounding prose, command results
//! and warnings are durable evidence, even when they mention retries.

pub(super) fn is_progress(text: &str) -> bool {
    if matches!(
        text,
        "Compacting conversation…"
            | "Self-review: delegating to reviewer subagent…"
            | "Self-review: checking the changes against your request…"
            | "Post-edit verification: running the configured test profile…"
            | "Post-edit verification: running the configured build profile…"
            | "Stale verification repair: running the configured test profile…"
            | "Stale verification repair: running the configured build profile…"
    ) {
        return true;
    }
    let Some((label, detail)) = text
        .strip_prefix('[')
        .and_then(|text| text.split_once("] "))
    else {
        return false;
    };
    if !matches!(
        label,
        "provider quota"
            | "rate limit"
            | "provider overloaded"
            | "provider error"
            | "transport error"
            | "decode error"
            | "configuration error"
    ) {
        return false;
    }
    let Some((action, ordinal)) = detail.split_once(" (attempt ") else {
        return false;
    };
    let Some(ordinal) = ordinal.strip_suffix(')') else {
        return false;
    };
    let goal = action.starts_with("goal will ");
    let valid_ordinal = if goal {
        positive(ordinal)
    } else {
        ordinal
            .split_once('/')
            .is_some_and(|(current, max)| positive(current) && positive(max))
    };
    let action = action.strip_prefix("goal will ").unwrap_or(action);
    valid_ordinal
        && (action
            == if goal {
                "retry immediately"
            } else {
                "retrying immediately"
            }
            || action
                .strip_prefix(if goal { "retry in " } else { "retrying in " })
                .and_then(|delay| delay.strip_suffix('s'))
                .is_some_and(decimal))
}

fn decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn positive(value: &str) -> bool {
    decimal(value) && value.bytes().any(|byte| byte != b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_bounded_and_goal_retry_progress_only_as_complete_messages() {
        for text in [
            "[transport error] retrying in 1s (attempt 1/3)",
            "[provider overloaded] retrying immediately (attempt 2/3)",
            "[transport error] goal will retry in 30s (attempt 9)",
            "[provider error] goal will retry immediately (attempt 10)",
            "Compacting conversation…",
            "Self-review: delegating to reviewer subagent…",
            "Stale verification repair: running the configured test profile…",
        ] {
            assert!(is_progress(text), "{text}");
        }
    }

    #[test]
    fn preserves_warnings_command_output_and_text_quoting_progress() {
        for text in [
            "Post-edit verification skipped: no checks are configured or detected.",
            "verification attempt was interrupted",
            "New LSP errors detected after edits.",
            "[provider failover] switching to another model",
            "Self-review skipped: workspace changes could not be attributed to task-owned paths.",
            "Compacted conversation: messages omitted: 2; restore: available",
            "Output: [transport error] retrying in 1s (attempt 1/3)",
            "[transport error] retrying in 1s (attempt 1/3)\ncommand failed",
            "[transport error] retrying in 1s (attempt 0/3)",
            "[transport error] retrying in 1s (attempt 1/0)",
            "[transport error] retrying in later (attempt 1/3)",
            "[unknown] retrying in 1s (attempt 1/3)",
        ] {
            assert!(!is_progress(text), "{text}");
        }
    }
}
