use crate::tui::event::Focus;
use crate::tui::event::ScrollAction;

use super::super::{AppState, move_index};

pub(super) fn handle(app: &mut AppState, action: ScrollAction) {
    match action {
        ScrollAction::ComposerPage(delta) => {
            if app.focus == Focus::Input {
                app.scroll.composer_follow = false;
                app.scroll.pending_composer_page = Some(delta);
            }
        }
        ScrollAction::SetComposerScroll(scroll) => {
            if app.focus == Focus::Input {
                app.scroll.composer_scroll = scroll;
                app.scroll.composer_follow = false;
            }
        }
        ScrollAction::ExtendComposerByPage(delta) => {
            if app.focus == Focus::Input {
                app.scroll.composer_follow = false;
                app.scroll.pending_composer_page = Some(delta);
                app.scroll.pending_composer_extend = Some(delta);
            }
        }
        ScrollAction::ScrollCurrent(delta) => {
            app.scroll.transcript_autoscroll = false;
            app.scroll.transcript_scroll =
                clamped_scroll_usize(app.scroll.transcript_scroll, delta);
        }
        ScrollAction::SetCurrentScroll(scroll) => {
            app.scroll.transcript_scroll = scroll;
            app.scroll.transcript_autoscroll = false;
        }
        ScrollAction::ScrollTop => {
            app.scroll.transcript_scroll = 0;
            app.scroll.transcript_autoscroll = false;
        }
        ScrollAction::ScrollBottom => {
            app.scroll.transcript_autoscroll = true;
        }
        ScrollAction::MoveSidebarLink { down } => {
            crate::tui::widgets::sidebar::step_link(app, down)
        }
        ScrollAction::FollowSidebar => {
            if app.plan_run.plan_execution.is_some() {
                app.plan_run.todo_phase_view = None;
            }
            app.scroll.sidebar_nav.clear();
            app.scroll.sidebar_follow = true;
        }
        ScrollAction::ScrollSidebar(delta) => {
            app.scroll.sidebar_nav.clear();
            app.scroll.sidebar_follow = false;
            app.scroll.sidebar_scroll = clamped_scroll(app.scroll.sidebar_scroll, delta);
        }
        ScrollAction::SetSidebarScroll(scroll) => {
            app.scroll.sidebar_nav.clear();
            app.scroll.sidebar_follow = false;
            app.scroll.sidebar_scroll = scroll;
        }
        ScrollAction::MoveTodoPhase(delta) => {
            app.scroll.sidebar_nav.clear();
            let total = app.plan.phases.len();
            if total > 1 {
                let current = app.resolved_todo_phase().unwrap_or(0);
                app.plan_run.todo_phase_view = Some(move_index(current, delta, total - 1));
                // Land on the newly viewed phase's in-progress item (resolved in
                // `clamp_scrolls` once the sidebar size is known).
                app.scroll.sidebar_follow = true;
            }
        }
        ScrollAction::ScrollPlan(delta) => {
            app.scroll.plan_scroll = clamped_scroll(app.scroll.plan_scroll, delta);
        }
        ScrollAction::SetPlanScroll(scroll) => {
            app.scroll.plan_scroll = scroll;
        }
        ScrollAction::ScrollModal(delta) => {
            app.modal_ui.modal_scroll = clamped_scroll(app.modal_ui.modal_scroll, delta);
            if delta != 0 {
                if let Some(find) = &mut app.modal_ui.tool_find {
                    find.manual_scroll = true;
                }
                if app.modal_ui.tool_tab == crate::tui::event::ToolTab::Results {
                    app.modal_ui.tool_paused = delta != i16::MAX;
                    if !app.modal_ui.tool_paused {
                        app.modal_ui.paused_output = None;
                    }
                }
                app.modal_ui.modal_selection = None;
                if let Some(view) = app.inspector_mut() {
                    view.state.manual_scroll = true;
                }
            }
        }
    }
}

pub(crate) fn clamped_scroll(current: u16, delta: i16) -> u16 {
    if delta.is_negative() {
        current.saturating_sub(delta.unsigned_abs())
    } else {
        current.saturating_add(delta as u16)
    }
}

/// `usize` counterpart of [`clamped_scroll`]: the transcript's row count is
/// bounded only by session length.
pub(crate) fn clamped_scroll_usize(current: usize, delta: i16) -> usize {
    current.saturating_add_signed(isize::from(delta))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{PlanDoc, PlanPhase};
    use crate::tui::event::AppAction;

    fn app_with_phases(count: usize) -> AppState {
        let mut app = AppState::new("codex", "model".to_string(), "ws".to_string(), None);
        app.plan = PlanDoc {
            phases: (0..count)
                .map(|i| PlanPhase {
                    name: format!("p{i}"),
                    tasks: Vec::new(),
                })
                .collect(),
            ..Default::default()
        };
        app
    }

    #[test]
    fn move_todo_phase_parks_clamps_and_requests_scroll() {
        let mut app = app_with_phases(3);
        app.focus = Focus::Todo;
        app.scroll.sidebar_follow = false;

        app.reduce(AppAction::Scroll(ScrollAction::MoveTodoPhase(1)));
        assert_eq!(app.plan_run.todo_phase_view, Some(1));
        assert!(app.scroll.sidebar_follow);

        // Jump to last, then no wrap past the end.
        app.reduce(AppAction::Scroll(ScrollAction::MoveTodoPhase(i16::MAX)));
        assert_eq!(app.plan_run.todo_phase_view, Some(2));
        app.reduce(AppAction::Scroll(ScrollAction::MoveTodoPhase(1)));
        assert_eq!(app.plan_run.todo_phase_view, Some(2));

        // Jump to first, then no wrap before the start.
        app.reduce(AppAction::Scroll(ScrollAction::MoveTodoPhase(i16::MIN)));
        assert_eq!(app.plan_run.todo_phase_view, Some(0));
        app.reduce(AppAction::Scroll(ScrollAction::MoveTodoPhase(-1)));
        assert_eq!(app.plan_run.todo_phase_view, Some(0));
    }

    #[test]
    fn move_todo_phase_inert_for_flat_plan() {
        let mut app = AppState::new("codex", "model".to_string(), "ws".to_string(), None);
        app.scroll.sidebar_follow = false;
        app.reduce(AppAction::Scroll(ScrollAction::MoveTodoPhase(1)));
        assert_eq!(app.plan_run.todo_phase_view, None);
        assert!(!app.scroll.sidebar_follow);
    }
}
