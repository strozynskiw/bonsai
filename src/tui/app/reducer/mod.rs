use crate::tui::event::AppAction;

use super::AppState;

mod context_view;
mod core;
mod execution_group;
mod input;
mod modal;
mod pickers;
pub(crate) mod scroll;
mod transcript;

pub(super) fn reduce(app: &mut AppState, action: AppAction) {
    match action {
        AppAction::Core(action) => core::handle(app, action),
        AppAction::Input(action) => input::handle(app, action),
        AppAction::Scroll(action) => scroll::handle(app, action),
        AppAction::Transcript(action) => transcript::handle(app, action),
        AppAction::ExecutionGroup(action) => execution_group::handle(app, action),
        AppAction::Context(action) => context_view::handle(app, action),
        AppAction::Picker(action) => pickers::handle(app, action),
        AppAction::Modal(action) => modal::handle(app, action),
        // Runtime-only actions have no state transition when reduced directly.
        AppAction::Effect(_) => {}
    }
}
