//! Permissions runtime actions.

use super::*;
use crate::tui::event::{ModalAction, PickerAction};

/// Open (or re-open) the `/permissions` manager built from the current bash and
/// domain rule sets, preserving the active filter and clamping the cursor.
pub(in crate::tui) fn open_permissions_manager(
    app: &mut AppState,
    permissions: &crate::permissions::PermissionManager,
    domain_permissions: &crate::permissions::PermissionManager,
    filter: String,
    cursor: usize,
) {
    let bash_rules = permissions.user_rules();
    let domain_rules = domain_permissions.user_rules();
    use crate::tui::permissions_manager::{RuleLane, row};
    let mut rows =
        crate::tui::permissions_manager::permission_manager_rows(&bash_rules, &domain_rules);
    if let Some([mcp, hooks]) = permissions.extensions() {
        rows.extend(mcp.user_rules().iter().map(|r| row(RuleLane::Mcp, r)));
        rows.extend(hooks.user_rules().iter().map(|r| row(RuleLane::Hook, r)));
    }
    let visible =
        crate::tui::permissions_manager::permission_manager_filtered(&rows, &filter).len();
    let cursor = cursor.min(visible.saturating_sub(1));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::PermissionsManager {
            rows,
            filter,
            searching: false,
            cursor,
        }),
    )));
}

/// Remove the selected rule from the `/permissions` manager: a persisted rule is
/// deleted from storage by id (kind-agnostic, so the owning manager reloads and
/// the sibling is refreshed), a session rule is dropped from memory by pattern.
/// The list is then rebuilt so the modal reflects the removal in place.
pub(super) async fn delete_selected_permission_rule(app: &mut AppState, deps: &RuntimeActionDeps) {
    use crate::tui::permissions_manager::{RuleLane, permission_manager_filtered};

    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::PermissionsManager {
        rows,
        filter,
        cursor,
        ..
    })) = app.modal.as_ref()
    else {
        return;
    };
    let filter = filter.clone();
    let cursor = *cursor;
    let Some(row) = permission_manager_filtered(rows, &filter)
        .get(cursor)
        .map(|row| (*row).clone())
    else {
        return;
    };

    let (owner, sibling) = match row.lane {
        RuleLane::Bash => (&deps.permissions, &deps.domain_permissions),
        RuleLane::Domain => (&deps.domain_permissions, &deps.permissions),
        RuleLane::Mcp | RuleLane::Hook => {
            let Some([mcp, hooks]) = deps.permissions.extensions() else {
                return;
            };
            (
                if row.lane == RuleLane::Mcp {
                    mcp
                } else {
                    hooks
                },
                &deps.permissions,
            )
        }
    };

    match row.id {
        Some(id) => match owner.remove(id).await {
            Ok(true) => {
                // The delete is kind-agnostic at the storage layer, so the
                // sibling manager's cache may hold the now-deleted row; refresh
                // it (matches the `/permissions remove` text-command handler).
                if let Err(err) = sibling.refresh().await {
                    tracing::warn!(%err, "failed to refresh sibling permission cache after delete");
                }
            }
            Ok(false) => {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &format!("No persisted permission rule #{id}."),
                );
                return;
            }
            Err(err) => {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &format!("Could not remove permission rule #{id}: {err:#}"),
                );
                return;
            }
        },
        None => {
            // Session rules have no id; drop the in-memory entry by pattern.
            owner.remove_session_rule(&row.pattern);
        }
    }

    if row.lane == RuleLane::Hook {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Rule removed. Restart Bonsai to unload an active hook.",
        );
    }
    open_permissions_manager(
        app,
        &deps.permissions,
        &deps.domain_permissions,
        filter,
        cursor,
    );
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Picker(PickerAction::PermissionsManager(
            crate::tui::event::PermissionsManagerAction::Delete,
        )) => {
            delete_selected_permission_rule(app, deps.as_ref()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
