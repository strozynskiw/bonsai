use crate::tui::app::Composer;
use crate::tui::event::Focus;
use crate::tui::event::InputAction;
use crate::tui::event::QueueAction;

use super::super::{
    AppState, CompletionState, CopyNoticeKind, DeferredCommand, DeferredCommandPayload,
    FollowUpDelivery, MouseArea, TranscriptItem, next_mouse_click,
};

/// A paste longer than this many lines collapses into a `[Text N]` chip.
const PASTE_CHIP_MIN_LINES: usize = 3;
/// A paste longer than this many characters collapses into a `[Text N]` chip.
const PASTE_CHIP_MIN_CHARS: usize = 200;

/// Whether a text paste is big enough to collapse into a chip rather than
/// inserting inline. Matches the Claude Code / Codex feel: a few lines or a
/// couple hundred characters.
fn should_chip_paste(text: &str) -> bool {
    // tmux may deliver a bracketed paste with bare CR separators. Count
    // them the same way the composer normalizes them, with CRLF as one.
    let text = text.replace("\r\n", "\n");
    text.split_terminator(['\r', '\n'])
        .nth(PASTE_CHIP_MIN_LINES)
        .is_some()
        || text.chars().nth(PASTE_CHIP_MIN_CHARS).is_some()
}

pub(super) fn handle(app: &mut AppState, action: InputAction) {
    if !matches!(action, InputAction::Vim(_)) {
        app.composer.cancel_vim_command();
    }
    match action {
        InputAction::Vim(key) => vim_key(app, key),
        InputAction::InputChar(ch) => input_char(app, ch),
        InputAction::DraftNextStep => draft_next_step(app),
        InputAction::PreviewPaste => preview_paste(app),
        InputAction::RestoreUnsent => restore_unsent(app),
        InputAction::EditRejected => {
            if !app.input().is_empty() {
                app.set_session_toast("Draft kept. Clear it before restoring a rejected prompt.");
            } else if let Some(content) = app.activity.rejected.take() {
                app.composer.reset_navigation();
                app.composer.restore_content(content);
                app.composer.recovery = app.activity.rejected_recovery.take();
                app.recompute_completion();
                app.set_session_toast("Prompt restored · edit or press Enter to retry.");
            }
        }
        InputAction::InsertNewline => insert_newline(app),
        InputAction::PasteText(text) => paste_text(app, text),
        InputAction::PasteImage {
            base64,
            byte_len,
            width,
            height,
        } => paste_image(app, base64, byte_len, width, height),
        InputAction::PasteFromClipboard => {
            // Handled in the event loop, which has clipboard + catalog access.
        }
        InputAction::Backspace => backspace(app),
        InputAction::DeleteForward => delete_forward(app),
        InputAction::ComposerUndo => composer_undo(app),
        InputAction::ComposerRedo => composer_redo(app),
        InputAction::CursorLeft => move_cursor(app, Composer::move_left),
        InputAction::CursorRight => move_cursor(app, Composer::move_right),
        InputAction::CursorUp => move_cursor(app, Composer::move_up),
        InputAction::CursorDown => move_cursor(app, Composer::move_down),
        InputAction::CursorStart => move_cursor(app, Composer::move_to_start),
        InputAction::CursorEnd => move_cursor(app, Composer::move_to_end),
        InputAction::CursorWordLeft => move_cursor(app, Composer::move_word_left),
        InputAction::CursorWordRight => move_cursor(app, Composer::move_word_right),
        InputAction::DeleteWordBack => delete_word_back(app),
        InputAction::DeleteToLineStart => delete_to_line_start(app),
        InputAction::DeleteToLineEnd => delete_to_line_end(app),
        InputAction::CompletionMove(delta) => completion_move(app, delta),
        InputAction::CompletionDismiss => {
            app.completion = CompletionState::default();
        }
        InputAction::ExtendCursorLeft => extend_selection(app, Composer::extend_left),
        InputAction::ExtendCursorRight => extend_selection(app, Composer::extend_right),
        InputAction::ExtendCursorUp => extend_selection(app, Composer::extend_up),
        InputAction::ExtendCursorDown => extend_selection(app, Composer::extend_down),
        InputAction::ExtendCursorStart => extend_selection(app, Composer::extend_to_start),
        InputAction::ExtendCursorEnd => extend_selection(app, Composer::extend_to_end),
        InputAction::ComposerClick {
            char_index,
            kind,
            column,
            row,
        } => composer_click(app, char_index, kind, column, row),
        InputAction::ComposerDrag { char_index } => composer_drag(app, char_index),
        InputAction::ComposerSelectAll => extend_selection(app, Composer::select_all),
        InputAction::ClearInput => clear_input(app),
        InputAction::SubmitInput(text) => submit_input(app, text),
        InputAction::SubmitCommandInput(text) => app.finish_input_submission(text),
        InputAction::Queue(action) => handle_queue(app, action),
        InputAction::HistoryPrev => history_prev(app),
        InputAction::HistoryNext => history_next(app),
        InputAction::CompleteInputTo(replacement) => complete_input_to(app, replacement),
        InputAction::CompleteInputRange {
            start,
            end,
            replacement,
        } => complete_input_range(app, start, end, replacement),
    }
    app.composer.settle_vim();
}

fn vim_key(app: &mut AppState, key: crate::tui::app::VimKey) {
    if app.focus != Focus::Input {
        return;
    }
    let before = app.input().to_owned();
    app.composer.vim_key(key);
    if app.input() != before {
        app.composer.reset_navigation();
    }
    app.scroll.composer_follow = true;
    app.recompute_completion();
}

fn preview_paste(app: &mut AppState) {
    use crate::tui::app::{ChipPayload, ModalReturn};
    use crate::tui::event::{DetailModal, ModalKind};
    let mut lines = Vec::new();
    for chip in &app.composer.chips {
        lines.push(chip.label.clone());
        match &chip.payload {
            ChipPayload::Text(text) => {
                let clean = crate::util::ansi::strip_terminal_controls(text);
                lines.extend(clean.split('\n').map(str::to_owned));
            }
            ChipPayload::Image {
                width,
                height,
                byte_len,
                ..
            } => lines.push(format!("{width} × {height} · {byte_len} bytes")),
            ChipPayload::Reference { reference, .. } => {
                let clean = crate::util::ansi::strip_terminal_controls(&reference.body);
                lines.extend(clean.split('\n').map(str::to_owned));
            }
        }
    }
    if !lines.is_empty() {
        app.open_modal(
            ModalKind::Detail(DetailModal::PlainText {
                title: "Paste preview",
                lines,
            }),
            ModalReturn::Caller,
        );
    }
}

fn draft_next_step(app: &mut AppState) {
    if app.scroll.composer_hidden || app.modal.is_some() || app.task_state.is_busy() {
        return;
    }
    let Some(task) = crate::tui::widgets::sidebar::next_task(app) else {
        app.set_session_toast("No open task to resume.");
        return;
    };
    app.draft_task(&task);
}

impl AppState {
    /// Called only from the idle composer or a current Work selection.
    pub(crate) fn draft_task(&mut self, task: &str) {
        use crate::tui::app::ModalReturn;
        use crate::tui::event::{DetailModal, ModalKind};
        let draft = format!(
            "Continue the open task “{task}”. Check the current files and report what you verified."
        );
        if !self.input().is_empty() || !self.composer.chips.is_empty() {
            self.open_modal(
                ModalKind::Detail(DetailModal::PlainText {
                    title: "Next step · draft preserved",
                    lines: vec![draft],
                }),
                ModalReturn::Caller,
            );
        } else {
            if self.modal.is_some() {
                self.dismiss_modal();
            }
            self.composer.reset_navigation();
            self.composer.insert_text(&draft);
            self.focus = Focus::Input;
            self.recompute_completion();
        }
    }
}

fn restore_unsent(app: &mut AppState) {
    use crate::protocol::{FollowUpRecovery, FollowUpState};
    if !app.input().is_empty() {
        app.set_session_toast("Draft kept. Clear it before restoring a message.");
        return;
    }
    let mut missing = 0;
    let mut commands = 0;
    for item in app.transcript.iter().rev() {
        let TranscriptItem::FollowUpMessage(message) = item else {
            continue;
        };
        if message.state != FollowUpState::Interrupted
            || message.recovery == Some(FollowUpRecovery::Resent)
        {
            continue;
        }
        let id = super::super::composer::RecoveryId {
            run: message.run_id.clone(),
            request: message.request_id.clone(),
        };
        let text = crate::util::ansi::strip_terminal_controls(&message.text);
        if text.trim_start().starts_with('/') {
            commands += 1;
            continue;
        }
        let content = if let Some(content) = app.composer.interrupted_content(&id)
            && !content.chips.is_empty()
        {
            content.clone()
        } else {
            // Old snapshots only saved a label. Never send it in place of
            // an unavailable attachment, or let it hide an older text draft.
            if !message.images.is_empty()
                || message.recovery == Some(FollowUpRecovery::RequiresAttachments)
                || (message.recovery.is_none()
                    && message.run_id.starts_with("tui-")
                    && (text.contains("[Image ") || text.contains("[Text ")))
            {
                missing += 1;
                continue;
            }
            super::super::ComposerContent {
                text: text.replace(super::super::composer::CHIP_SENTINEL, ""),
                chips: Vec::new(),
            }
        };
        if content.text.trim().is_empty() {
            continue;
        }
        let skipped = missing + commands;
        app.composer.reset_navigation();
        app.composer.restore_content(content);
        app.composer.recovery = Some(id);
        app.recompute_completion();
        if skipped == 0 {
            app.set_session_toast("Unsent draft restored · review before sending.");
        } else {
            app.set_session_toast(format!(
                "Skipped {skipped} unavailable · older draft restored for review."
            ));
        }
        return;
    }
    app.set_session_toast(if missing > 0 {
        "Attachments unavailable. Paste them again to send."
    } else if commands > 0 {
        "Command-like follow-up kept in the transcript. Copy it to review first."
    } else {
        "No confirmed undelivered message in this session."
    });
}

fn input_char(app: &mut AppState, ch: char) {
    // Text only arrives outside insert mode from another pane or a question.
    app.composer.enter_vim_insert();
    if question_open(app) {
        app.composer.insert_char(ch);
        app.modal_ui.typed_at_question = true;
    } else if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer.insert_char(ch);
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn question_open(app: &AppState) -> bool {
    matches!(
        app.modal,
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt { .. }
        ))
    )
}

fn insert_newline(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer.insert_newline();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn paste_text(app: &mut AppState, text: String) {
    if app.focus == Focus::Input {
        // Refuse to absorb a pasted live credential into the composer.
        // The /authorize key-entry modal uses a separate paste path, so
        // legitimately pasting an API key there is unaffected. Scans the
        // FULL payload before the chip-or-inline decision below.
        if let Some(kind) = crate::redact::first_secret(&text) {
            app.set_copy_notice(
                        format!(
                            "Refused paste: looks like a live {}. Use an env var or file reference instead.",
                            kind.label()
                        ),
                        CopyNoticeKind::Error,
                    );
        } else {
            app.composer.reset_navigation();
            // A long paste collapses into a `[Text N]` chip so it can't
            // flood the composer; short pastes insert inline as before.
            if should_chip_paste(&text) {
                if !app.composer.insert_text_chip(&text) {
                    app.set_copy_notice(
                        "Paste is too large to attach.".to_string(),
                        CopyNoticeKind::Error,
                    );
                }
            } else {
                app.composer.insert_text(&text);
            }
            app.scroll.composer_follow = true;
            app.recompute_completion();
        }
    }
}

fn paste_image(app: &mut AppState, base64: String, byte_len: usize, width: u32, height: u32) {
    if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer
            .insert_image_chip(crate::tui::image_paste::EncodedImage {
                base64,
                byte_len,
                width,
                height,
            });
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn backspace(app: &mut AppState) {
    if app.focus == Focus::Input || app.modal_ui.typed_at_question {
        app.composer.reset_navigation();
        app.composer.backspace();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn delete_forward(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer.delete_forward();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn composer_undo(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.undo();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn composer_redo(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.redo();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn delete_word_back(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer.delete_word_back();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn delete_to_line_start(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer.delete_to_line_start();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn delete_to_line_end(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer.delete_to_line_end();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn completion_move(app: &mut AppState, delta: i16) {
    let len = app.completion.candidates.len();
    if app.completion.active && len > 0 {
        let len = len as i32;
        let current = app.completion.cursor as i32;
        let delta = delta as i32;
        let next = if delta.abs() <= 1 {
            (current + delta).rem_euclid(len)
        } else {
            (current + delta).clamp(0, len - 1)
        };
        app.completion.cursor = next as usize;
    }
}

fn composer_click(
    app: &mut AppState,
    char_index: usize,
    kind: crate::tui::app::SelectionKind,
    column: u16,
    row: u16,
) {
    app.selection.transcript = None;
    app.selection.transcript_focus = None;
    app.scroll.scroll_transcript_focus_into_view = false;
    app.selection.group_tool = None;
    app.focus = Focus::Input;
    app.selection.plan = None;
    app.apply_composer_click(char_index, kind);
    // Copy happens on release (PointerSelectionEnd), not per drag tick.
    app.selection.pointer_selecting = true;
    app.selection.last_click = Some(next_mouse_click(
        app.selection.last_click,
        MouseArea::Composer,
        column,
        row,
    ));
}

fn composer_drag(app: &mut AppState, char_index: usize) {
    if app.focus == Focus::Input {
        app.composer.extend_selection_to(char_index);
        app.selection.pointer_selecting = true;
    }
}

fn clear_input(app: &mut AppState) {
    app.composer.clear_content();
    app.composer.reset_navigation();
    app.reset_composer_scroll();
    app.recompute_completion();
}

fn submit_input(app: &mut AppState, text: String) {
    // The user has engaged with the new session, so retire the startup
    // interrupted-session hint (an ephemeral banner, never persisted).
    app.notices.session_hint = None;
    app.finish_input_submission(text.clone());
    app.push_transcript_item(TranscriptItem::UserMessage { text });
}

fn queue_deferred_command(app: &mut AppState, input: String, label: String) {
    let id = app.next_deferred_command_id();
    app.queue.deferred_commands.push(DeferredCommand {
        id,
        input,
        label: label.clone(),
        payload: DeferredCommandPayload::SlashCommand,
    });
    app.push_transcript_item(TranscriptItem::CommandOutput {
        kind: crate::tui::event::CommandOutputKind::Status,
        text: format!("Queued {label} for after the current run."),
    });
    app.maybe_scroll_to_bottom_current();
}

fn queue_deferred_model_selection(
    app: &mut AppState,
    input: String,
    label: String,
    selection: crate::tui::pickers::ModelSelection,
) {
    let id = app.next_deferred_command_id();
    app.queue.deferred_commands.push(DeferredCommand {
        id,
        input,
        label: label.clone(),
        payload: DeferredCommandPayload::ModelSelection(selection),
    });
    app.push_transcript_item(TranscriptItem::CommandOutput {
        kind: crate::tui::event::CommandOutputKind::Status,
        text: format!("Queued {label} for after the current run."),
    });
    app.maybe_scroll_to_bottom_current();
}

fn remove_deferred_command(app: &mut AppState, id: u64) {
    app.queue
        .deferred_commands
        .retain(|command| command.id != id);
}

fn cancel_focused_queued_input(app: &mut AppState) {
    if let Some(id) = app.focused_queued_input_id() {
        app.remove_queued_input(id);
    }
}

fn withdraw_queued_input(app: &mut AppState) {
    if app.focus == Focus::Input
        && app.input().is_empty()
        && let Some(queued) = app.queue.queued_inputs.last().cloned()
    {
        app.remove_queued_input(queued.id);
        // Restore the exact draft, chips included, not just the display
        // text — a withdrawn message must be editable as it was.
        app.composer.restore_content(queued.content);
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn drop_queued_input(app: &mut AppState) {
    if !app.queue.queued_inputs.is_empty() {
        app.queue.queued_inputs.clear();
        app.transcript
            .retain(|item| !matches!(item, TranscriptItem::QueuedUserMessage { .. }));
        if let Some(index) = app.selection.transcript_focus {
            app.selection.transcript_focus = if app.transcript.is_empty() {
                None
            } else {
                Some(index.min(app.transcript.len().saturating_sub(1)))
            };
        }
        app.maybe_scroll_to_bottom_current();
    }
}

fn history_prev(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.history_prev();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn history_next(app: &mut AppState) {
    if app.focus == Focus::Input {
        app.composer.history_next();
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn complete_input_to(app: &mut AppState, replacement: String) {
    if app.focus == Focus::Input {
        if replacement != app.composer.text {
            app.composer.reset_navigation();
            app.composer.replace_text_keep_chips(replacement);
            app.scroll.composer_follow = true;
        }
        if app
            .composer
            .text
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
        {
            app.recompute_completion();
        } else {
            app.completion = CompletionState::default();
        }
    }
}

fn complete_input_range(app: &mut AppState, start: usize, end: usize, replacement: String) {
    if app.focus == Focus::Input {
        app.composer.reset_navigation();
        app.composer.replace_range(start, end, &replacement);
        app.scroll.composer_follow = true;
        app.recompute_completion();
    }
}

fn move_cursor(app: &mut AppState, change: impl FnOnce(&mut Composer)) {
    if app.focus == Focus::Input {
        change(&mut app.composer);
        app.recompute_completion();
    }
}

fn extend_selection(app: &mut AppState, change: impl FnOnce(&mut Composer)) {
    if app.focus == Focus::Input {
        change(&mut app.composer);
        app.auto_copy_text_selection();
    }
}

fn handle_queue(app: &mut AppState, action: QueueAction) {
    match action {
        QueueAction::SteerInput {
            id,
            text,
            content,
            mode,
        } => app.enqueue_follow_up(id, text, content, mode, FollowUpDelivery::Steer),
        QueueAction::QueueNextInput {
            id,
            text,
            content,
            mode,
        } => app.enqueue_follow_up(id, text, content, mode, FollowUpDelivery::Queue),
        QueueAction::PromoteQueuedInputToSteer { id } => {
            app.promote_queued_input_to_steer(id);
        }
        QueueAction::QueueDeferredCommand { input, label } => {
            queue_deferred_command(app, input, label)
        }
        QueueAction::QueueDeferredModelSelection {
            input,
            label,
            selection,
        } => queue_deferred_model_selection(app, input, label, selection),
        QueueAction::RemoveDeferredCommand { id } => remove_deferred_command(app, id),
        QueueAction::CancelQueuedInput { id } => {
            app.remove_queued_input(id);
        }
        QueueAction::CancelFocusedQueuedInput => cancel_focused_queued_input(app),
        QueueAction::WithdrawQueuedInput => withdraw_queued_input(app),
        QueueAction::DropQueuedInput => drop_queued_input(app),
    }
}
