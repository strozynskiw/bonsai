//! Persistence command input; snapshot ordering and writes stay in the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersistenceCommand<'a> {
    SavePlan,
    DiscardPlan,
    /// `/new-plan` — reset the plan canvas to a fresh `PlanDoc` but keep the
    /// conversation transcript and context window (unlike `/new`). Clears the
    /// canvas and unbinds any saved-plan association; never deletes the saved
    /// library record.
    NewPlan,
    ExportPlan(&'a str),
    /// `/export session [path] [--json] [--reasoning]`.
    ExportSession(&'a str),
    Plans,
    Sessions,
    DiagnosticSessions,
    Search(&'a str),
    Forget(&'a str),
    /// `/rename [title]`, for the current chat.
    Rename(&'a str),
    Resume(&'a str),
}

/// Pure argument parser declared beside the command's routes.
pub(super) type PersistenceParser = for<'a> fn(&'a str) -> PersistenceCommand<'a>;

/// Parse `/save` arguments.
pub(super) fn save(_argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::SavePlan
}

/// Parse `/discard` arguments.
pub(super) fn discard(_argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::DiscardPlan
}

/// Parse `/new-plan` arguments.
pub(super) fn new_plan(_argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::NewPlan
}

/// Parse `/plans` arguments.
pub(super) fn plans(_argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::Plans
}

/// Parse `/search` arguments.
pub(super) fn search(argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::Search(argument)
}

/// Parse `/forget` arguments.
pub(super) fn forget(argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::Forget(argument)
}

/// Parse `/rename` arguments.
pub(super) fn rename(argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::Rename(argument)
}

/// Parse `/resume` arguments.
pub(super) fn resume(argument: &str) -> PersistenceCommand<'_> {
    PersistenceCommand::Resume(argument)
}

/// Distinguish plan paths from an explicit session export.
pub(super) fn export(argument: &str) -> PersistenceCommand<'_> {
    match argument.strip_prefix("session") {
        Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => {
            PersistenceCommand::ExportSession(rest.trim())
        }
        _ => PersistenceCommand::ExportPlan(argument),
    }
}

/// Select the diagnostic session list only for the existing `all` spelling.
pub(super) fn sessions(argument: &str) -> PersistenceCommand<'_> {
    if argument == "all" {
        PersistenceCommand::DiagnosticSessions
    } else {
        PersistenceCommand::Sessions
    }
}
