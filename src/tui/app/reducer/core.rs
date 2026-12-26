use crate::agent::{ActivePersona, AgentMode, PersonaView};
#[cfg(test)]
use crate::provider::ReasoningSelection;
use crate::tui::event::CoreAction;
use crate::tui::event::TaskState;
use crate::tui::event::{Focus, View};

use super::super::{AppState, TranscriptItem};

/// Default agent mode for a given view. Used by `SetView` to keep the persona in
/// sync when the view changes explicitly (digit shortcuts, `/start`, `/review`).
fn default_mode_for_view(view: View) -> AgentMode {
    match view {
        View::Agent => AgentMode::Coding,
        View::Plan => AgentMode::Planning,
    }
}

/// The binary `View` the active persona maps to, for the still-`View`-keyed
/// consumers (keymap canvas gates, accent). Only the canvas surface uses `Plan`.
fn view_for_active_persona(app: &AppState) -> View {
    match app.surface() {
        PersonaView::Canvas => View::Plan,
        _ => View::Agent,
    }
}

pub(super) fn handle(app: &mut AppState, action: CoreAction) {
    match action {
        CoreAction::Tick => tick(app),
        CoreAction::ReplantBonsai => {
            app.sidebar_bonsai.replant();
        }
        CoreAction::ToggleMouseCapture => toggle_mouse_capture(app),
        CoreAction::ToggleView => toggle_view(app),
        CoreAction::SetView(view) => set_view(app, view),
        CoreAction::ImplementPlan => {
            // Runtime effect: `tui::runtime_actions` owns the agent task and
            // composes the hand-off prompt from the plan canvas.
        }
        CoreAction::SetShutdownNotice(notice) => {
            app.notices.shutdown = notice;
        }
        CoreAction::SetTaskState(state) => set_task_state(app, state),
        CoreAction::CommandOutput { kind, text } => {
            app.push_transcript_item(TranscriptItem::CommandOutput { kind, text });
            app.scroll_to_bottom_current();
        }
        CoreAction::PeerMessage {
            source_message_id,
            delivery_receipt,
            session_id,
            outgoing,
            text,
        } => peer_message(
            app,
            source_message_id,
            delivery_receipt,
            session_id,
            outgoing,
            text,
        ),
        CoreAction::PeerInboxChanged { count } => {
            app.queue.pending_peer_inbox = count;
        }
        CoreAction::SetApprovalLevel(level) => {
            app.modes.approval_level = level;
        }
        CoreAction::SetSmolMode(on) => {
            app.modes.smol_mode = on;
        }
        CoreAction::SetPureMode(on) => {
            app.modes.pure_mode = on;
        }
        CoreAction::SetSerenityMode(on) => set_serenity_mode(app, on),
        CoreAction::CycleApprovalLevel => {
            // Handled in `runtime_actions`, where the shared holder is reachable
            // without locking the agent mid-turn; it computes the next level and
            // mirrors it back via `SetApprovalLevel`.
        }
        #[cfg(test)]
        CoreAction::ProviderModelChanged {
            provider,
            model,
            reasoning,
        } => provider_model_changed(app, provider, model, reasoning),
        CoreAction::SetFocus(focus) => set_focus(app, focus),
        CoreAction::Agent(event) => app.apply_event(event),
        CoreAction::Runtime(event) => app.apply_runtime_event(event),
    }
}

fn tick(app: &mut AppState) {
    app.tick = app.tick.wrapping_add(1);
    app.clear_expired_copy_notice();
    app.clear_expired_session_hint();
    app.clear_expired_session_toast();
}

fn toggle_mouse_capture(app: &mut AppState) {
    // Flip the desired state; the run loop reconciles the real terminal
    // (Enable/DisableMouseCapture) to this flag after the reduce. The
    // persistent meta-line marker tracks it; this transient notice
    // confirms the switch and reminds how to reverse it.
    app.modes.mouse_capture = !app.modes.mouse_capture;
    let text = if app.modes.mouse_capture {
        "Mouse capture on — in-app scroll & click restored".to_string()
    } else {
        let key = app
            .resources
            .keys
            .label(crate::tui::keymap::bindings::KeyAction::CopyMode);
        format!("Mouse capture off — drag to select text; {key} or /select to re-enable")
    };
    app.set_copy_notice(text, crate::tui::app::CopyNoticeKind::Status);
}

fn toggle_view(app: &mut AppState) {
    // The switcher cycles the personas — built-in (coding → planning) then enabled
    // custom agents — against a live registry snapshot; `view` follows the
    // selected persona for the consumers still keyed on the binary view.
    let registry = crate::resource::agent::snapshot(&app.resources.custom_agents);
    app.persona.active_persona = crate::agent::next_persona(&app.persona.active_persona, &registry);
    app.view = view_for_active_persona(app);
    if !matches!(app.view, View::Agent) {
        app.selection.group_tool = None;
    }
    app.normalize_hidden_focus();
    app.scroll.transcript_autoscroll = true;
}

fn set_view(app: &mut AppState, view: View) {
    app.view = view;
    app.persona.active_persona = ActivePersona::Builtin(default_mode_for_view(view));
    if !matches!(app.view, View::Agent) {
        app.selection.group_tool = None;
    }
    app.scroll.transcript_autoscroll = true;
    app.normalize_hidden_focus();
}

fn set_task_state(app: &mut AppState, state: TaskState) {
    app.task_state = state;
    if matches!(state, crate::tui::event::TaskState::Running) {
        app.session.status = crate::storage::SessionStatus::Active;
        app.session.terminal_reason = None;
    }
}

fn peer_message(
    app: &mut AppState,
    source_message_id: Option<i64>,
    delivery_receipt: Option<crate::storage::PeerDeliveryReceipt>,
    session_id: i64,
    outgoing: bool,
    text: String,
) {
    if let Some(receipt) = delivery_receipt {
        app.queue
            .pending_peer_delivery_receipts
            .insert(receipt.message_id(), receipt);
    }
    // Inter-agent chat (peers P2): render the blue conversation
    // message in the transcript flow, both directions. A replayed
    // lease reuses the durable source id instead of duplicating it.
    let already_rendered = source_message_id.is_some_and(|message_id| {
        app.transcript.iter().any(|item| {
            matches!(
                item,
                TranscriptItem::PeerMessage {
                    source_message_id: Some(existing),
                    outgoing: false,
                    ..
                } if *existing == message_id
            )
        })
    });
    if !already_rendered {
        app.push_transcript_item(TranscriptItem::PeerMessage {
            source_message_id,
            session_id,
            outgoing,
            text,
        });
    }
    app.scroll_to_bottom_current();
}

fn set_serenity_mode(app: &mut AppState, on: bool) {
    app.modes.serenity_mode = on;
    app.selection.group_tool = None;
    if !on {
        app.stream.expanded_execution_groups.clear();
    }
}

#[cfg(test)]
fn provider_model_changed(
    app: &mut AppState,
    provider: String,
    model: String,
    reasoning: ReasoningSelection,
) {
    app.provider = provider;
    app.model = model;
    app.reasoning = reasoning;
}

fn set_focus(app: &mut AppState, focus: Focus) {
    app.scroll.sidebar_nav.clear();
    if !matches!(focus, Focus::Transcript) {
        app.selection.group_tool = None;
    }
    if matches!(focus, Focus::Input) {
        app.selection.transcript = None;
        app.selection.transcript_focus = None;
        app.scroll.scroll_transcript_focus_into_view = false;
    }
    app.focus = focus;
}
