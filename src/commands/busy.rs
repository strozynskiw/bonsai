//! Argument-sensitive policies referenced directly by command declarations.
use super::registry::{self, BusyCommandBehavior};
use super::serenity::{SerenityCommandRequest, parse_serenity_command};
use super::{
    PureCommandRequest, SandboxCommandRequest, SelfReviewCommandRequest, SmolCommandRequest,
    parse_pure_command, parse_sandbox_command, parse_self_review_command, parse_smol_command,
};
use crate::model_role::ModelShortcutKey;

pub(super) fn classify(input: &str) -> BusyCommandBehavior {
    let input = input.trim();
    if !input.starts_with('/') {
        return BusyCommandBehavior::Block;
    }
    if let Some(behavior) = registry::namespace_busy(input) {
        return behavior;
    }
    let mut parts = input.split_whitespace();
    let Some(command) = parts.next() else {
        return BusyCommandBehavior::Block;
    };
    if let Some(spec) = registry::dispatch_spec(command) {
        return spec.busy_behavior(input);
    }
    if parts.next().is_none() && ModelShortcutKey::from_command(command).is_some() {
        BusyCommandBehavior::DeferUntilIdle
    } else {
        BusyCommandBehavior::Block
    }
}

fn args(input: &str) -> Vec<&str> {
    input.split_whitespace().skip(1).collect()
}

pub(super) fn goal(input: &str) -> BusyCommandBehavior {
    let args = args(input);
    if args.is_empty() || args.as_slice() == ["status"] {
        BusyCommandBehavior::ReadOnlyNow
    } else {
        BusyCommandBehavior::RunNow
    }
}

pub(super) fn read_only_without_args(input: &str) -> BusyCommandBehavior {
    if args(input).is_empty() {
        BusyCommandBehavior::ReadOnlyNow
    } else {
        BusyCommandBehavior::Block
    }
}

pub(super) fn model(input: &str) -> BusyCommandBehavior {
    if args(input).is_empty() {
        BusyCommandBehavior::ReadOnlyNow
    } else {
        BusyCommandBehavior::DeferUntilIdle
    }
}

pub(super) fn ctx(input: &str) -> BusyCommandBehavior {
    match args(input).as_slice() {
        ["size", _, ..] => BusyCommandBehavior::DeferUntilIdle,
        _ => BusyCommandBehavior::ReadOnlyNow,
    }
}

pub(super) fn providers(input: &str) -> BusyCommandBehavior {
    if matches!(args(input).as_slice(), [] | ["list"]) {
        BusyCommandBehavior::ReadOnlyNow
    } else {
        BusyCommandBehavior::Block
    }
}

pub(super) fn memory(input: &str) -> BusyCommandBehavior {
    match args(input).as_slice() {
        ["forget", _] => BusyCommandBehavior::RunNow,
        [] | [_] => BusyCommandBehavior::ReadOnlyNow,
        _ => BusyCommandBehavior::Block,
    }
}

fn set_or_status<T>(
    parsed: Result<T, String>,
    is_status: impl FnOnce(&T) -> bool,
) -> BusyCommandBehavior {
    match parsed {
        Ok(request) if is_status(&request) => BusyCommandBehavior::ReadOnlyNow,
        Ok(_) => BusyCommandBehavior::RunNow,
        Err(_) => BusyCommandBehavior::Block,
    }
}

pub(super) fn sandbox(input: &str) -> BusyCommandBehavior {
    set_or_status(parse_sandbox_command(input), |request| {
        matches!(request, SandboxCommandRequest::Status)
    })
}
pub(super) fn self_review(input: &str) -> BusyCommandBehavior {
    set_or_status(parse_self_review_command(input), |request| {
        matches!(request, SelfReviewCommandRequest::Status)
    })
}
pub(super) fn pure(input: &str) -> BusyCommandBehavior {
    set_or_status(parse_pure_command(input), |request| {
        matches!(request, PureCommandRequest::Status)
    })
}
pub(super) fn smol(input: &str) -> BusyCommandBehavior {
    set_or_status(parse_smol_command(input), |request| {
        matches!(request, SmolCommandRequest::Status)
    })
}
pub(super) fn serenity(input: &str) -> BusyCommandBehavior {
    set_or_status(parse_serenity_command(input), |request| {
        matches!(request, SerenityCommandRequest::Status)
    })
}
