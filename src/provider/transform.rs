//! Shared request-shaping helpers for the message-based providers.
//!
//! Anthropic and Codex both translate the OpenAI-style request
//! (`ChatCompletionRequestMessage` / `ChatCompletionTool`) into their own JSON,
//! and the *extraction* half of that work is identical — only the output JSON
//! shape differs. These helpers own the extraction; each provider maps the
//! normalized values to its protocol shape.

use std::borrow::Cow;

use anyhow::{Context, Result};
use async_openai::types::chat::{
    ChatCompletionMessageToolCalls, ChatCompletionRequestDeveloperMessage,
    ChatCompletionRequestDeveloperMessageContent, ChatCompletionRequestMessage,
    ChatCompletionRequestMessageContentPartText, ChatCompletionRequestSystemMessage,
    ChatCompletionRequestSystemMessageContent, ChatCompletionRequestUserMessage,
    ChatCompletionRequestUserMessageContent, ChatCompletionRequestUserMessageContentPart,
    ChatCompletionTool,
};
use serde_json::{Value, json};

/// Flatten an OpenAI message `content` field (string or array of parts) to its
/// plain text, joining array text parts with newlines. Returns `None` when
/// there is no text.
pub(crate) fn content_to_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let text = items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// A protocol-neutral piece of user content. Each provider renders these into
/// its own JSON (`text`/`image` for Anthropic, `input_text`/`input_image` for
/// Codex).
pub(crate) enum ContentPart {
    Text(String),
    ImageUrl(String),
}

/// Normalize an OpenAI message `content` field into ordered [`ContentPart`]s.
pub(crate) fn content_parts(content: Option<&Value>) -> Vec<ContentPart> {
    match content {
        Some(Value::String(text)) => vec![ContentPart::Text(text.clone())],
        Some(Value::Array(items)) => items.iter().filter_map(content_part).collect(),
        _ => Vec::new(),
    }
}

/// Image media types every wire target accepts (the intersection of the
/// OpenAI, Anthropic, and Codex image-input formats). An image with any other
/// media type — notably `image/svg+xml` — is rejected with a 400 by the
/// provider and would wedge every later turn of the session.
pub(crate) const SUPPORTED_IMAGE_MEDIA_TYPES: &[&str] =
    &["image/jpeg", "image/png", "image/gif", "image/webp"];

/// Text substituted for each image content part when the wire target cannot
/// see images. Deterministic so prompt-cache prefixes stay byte-stable.
pub(crate) const IMAGE_OMITTED_PLACEHOLDER: &str =
    "[image omitted: this model does not support image input]";

/// Downgrade image content parts in user messages to text before they reach
/// the wire. Wire-only: the persisted history keeps the image so switching
/// back to a capable model restores it. Three independent failure modes would
/// otherwise 400 every later turn of the session and wedge it:
/// - the active model rejects image input entirely — every image becomes
///   [`IMAGE_OMITTED_PLACEHOLDER`];
/// - the image's media type is outside [`SUPPORTED_IMAGE_MEDIA_TYPES`] (e.g.
///   `image/svg+xml` from reading an SVG) — even vision models reject those;
/// - the image is larger than the providers' per-side pixel limit (see
///   [`crate::image_input::MAX_WIRE_IMAGE_EDGE`]) — Anthropic answers "The
///   image is too large to process: its width and height must each be at most
///   8192 pixels" with a 400. Ingest already downscales new images; this gate
///   rescues histories that already carry an oversized one.
///
/// Remote http(s) image URLs pass through: the provider fetches and validates
/// those itself. Returns `Borrowed` when nothing needs downgrading, keeping
/// the common wire body byte-identical.
pub(crate) fn sanitize_image_parts_for_wire(
    messages: &[ChatCompletionRequestMessage],
    supports_vision: bool,
) -> Cow<'_, [ChatCompletionRequestMessage]> {
    if !messages.iter().any(user_message_has_image)
        || (supports_vision && !messages.iter().any(user_message_has_rejected_image))
    {
        return Cow::Borrowed(messages);
    }
    let sanitized = messages
        .iter()
        .map(|message| {
            let ChatCompletionRequestMessage::User(user) = message else {
                return message.clone();
            };
            let ChatCompletionRequestUserMessageContent::Array(parts) = &user.content else {
                return message.clone();
            };
            if !parts.iter().any(is_image_part) {
                return message.clone();
            }
            let parts = parts
                .iter()
                .map(|part| match part {
                    ChatCompletionRequestUserMessageContentPart::ImageUrl(image) => {
                        match image_part_replacement(&image.image_url.url, supports_vision) {
                            Some(text) => ChatCompletionRequestUserMessageContentPart::Text(
                                ChatCompletionRequestMessageContentPartText {
                                    prompt_cache_breakpoint: None,
                                    text,
                                },
                            ),
                            None => part.clone(),
                        }
                    }
                    other => other.clone(),
                })
                .collect();
            ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
                content: ChatCompletionRequestUserMessageContent::Array(parts),
                name: user.name.clone(),
            })
        })
        .collect();
    Cow::Owned(sanitized)
}

fn user_message_has_image(message: &ChatCompletionRequestMessage) -> bool {
    matches!(
        message,
        ChatCompletionRequestMessage::User(user)
            if matches!(
                &user.content,
                ChatCompletionRequestUserMessageContent::Array(parts)
                    if parts.iter().any(is_image_part)
            )
    )
}

fn is_image_part(part: &ChatCompletionRequestUserMessageContentPart) -> bool {
    matches!(
        part,
        ChatCompletionRequestUserMessageContentPart::ImageUrl(_)
    )
}

/// True when a vision-capable wire target would still reject one of this
/// message's images — an unsupported media type or an image above the pixel
/// limit.
fn user_message_has_rejected_image(message: &ChatCompletionRequestMessage) -> bool {
    matches!(
        message,
        ChatCompletionRequestMessage::User(user)
            if matches!(
                &user.content,
                ChatCompletionRequestUserMessageContent::Array(parts)
                    if parts.iter().any(|part| matches!(
                        part,
                        ChatCompletionRequestUserMessageContentPart::ImageUrl(image)
                            if image_part_replacement(&image.image_url.url, true).is_some()
                    ))
            )
    )
}

/// True when every wire target accepts this image media type. Media types are
/// case-insensitive (RFC 2045), so compare with `eq_ignore_ascii_case`.
fn is_supported_media_type(media_type: &str) -> bool {
    SUPPORTED_IMAGE_MEDIA_TYPES
        .iter()
        .any(|supported| supported.eq_ignore_ascii_case(media_type))
}

/// Placeholder text for an image whose media type is one no wire target
/// accepts, or `None` when the media type is supported.
///
/// Producers call this at ingest time — image tool results and pasted
/// attachments — so an unusable image never enters the conversation history
/// and rides along with every later context request as a guaranteed 400.
/// [`sanitize_image_parts_for_wire`] applies the same replacement to histories
/// that already contain one.
pub(crate) fn unsupported_media_type_placeholder(media_type: &str) -> Option<String> {
    // Same parameter-stripping parse as the wire gate: `image/png; charset=utf-8`
    // is an accepted `image/png` at both gates.
    let media_type = bare_media_type(media_type);
    (!is_supported_media_type(media_type)).then(|| unsupported_image_text(media_type))
}

/// The media type before any `;` parameters or `,` data, matching how the
/// wire gate parses `data:` URLs.
fn bare_media_type(media_type: &str) -> &str {
    media_type.split([',', ';']).next().unwrap_or_default()
}

fn unsupported_image_text(media_type: &str) -> String {
    let media_type = if media_type.is_empty() {
        "unknown"
    } else {
        media_type
    };
    format!(
        "[image omitted: unsupported image format `{media_type}`; supported formats: image/jpeg, image/png, image/gif, image/webp]"
    )
}

/// The media type of a `data:` image URL when it is one every wire target
/// rejects. Remote http(s) URLs return `None`: the provider fetches and
/// validates those itself.
fn unsupported_media_type(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("data:")?;
    let media_type = bare_media_type(rest);
    if is_supported_media_type(media_type) {
        return None;
    }
    Some(if media_type.is_empty() {
        "unknown"
    } else {
        media_type
    })
}

/// The text that replaces an image part on the wire, when it must be replaced.
fn image_part_replacement(url: &str, supports_vision: bool) -> Option<String> {
    if !supports_vision {
        return Some(IMAGE_OMITTED_PLACEHOLDER.to_string());
    }
    if let Some(media_type) = unsupported_media_type(url) {
        return Some(unsupported_image_text(media_type));
    }
    crate::image_input::oversized_image_note(url)
}

/// Provider-wire placement for Bonsai's immutable project-state snapshots.
///
/// IMPORTANT CACHE COMPATIBILITY CONTRACT: select this at the transport
/// boundary. Codex Responses needs the complete append-only history for its
/// automatic latest-message breakpoint. Chat Completions and Anthropic retain
/// their previously proven layouts so Qwen, GLM, Claude, and compatible
/// gateways see the same cache shape they did before snapshots became durable.
/// Do not replace these policies with one universal message rewrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectStateWireLayout {
    /// Preserve every snapshot at its historical position (Codex Responses).
    AppendOnly,
    /// Keep only the latest snapshot as the final unnamed user message
    /// (OpenAI Chat Completions and compatible gateways).
    LatestAtEnd,
    /// Fold only the latest snapshot back into the system volatile tail
    /// (Anthropic Messages, whose explicit cache breakpoint splits that tail).
    SystemTail,
}

/// Shape durable project-state history for a provider's proven cache layout.
///
/// The append-only path borrows unless a resumed session contains an obsolete
/// intent-bearing envelope. Compatibility layouts own a rewritten wire-only
/// copy; persisted conversation history is never mutated.
pub(crate) fn messages_for_project_state_layout<'a>(
    messages: &'a [ChatCompletionRequestMessage],
    layout: ProjectStateWireLayout,
) -> Cow<'a, [ChatCompletionRequestMessage]> {
    match layout {
        ProjectStateWireLayout::AppendOnly => normalize_project_state_envelopes(messages),
        ProjectStateWireLayout::LatestAtEnd => {
            Cow::Owned(messages_with_latest_project_state_at_end(messages))
        }
        ProjectStateWireLayout::SystemTail => {
            Cow::Owned(messages_with_latest_project_state_in_system(messages))
        }
    }
}

fn normalize_project_state_envelopes(
    messages: &[ChatCompletionRequestMessage],
) -> Cow<'_, [ChatCompletionRequestMessage]> {
    let needs_normalization = messages.iter().any(|message| {
        project_state_message_text(message).is_some_and(|text| {
            strip_project_state_prefix(text).is_some()
                && !text.starts_with(crate::context::PROJECT_STATE_UPDATE_PREFIX)
        })
    });
    if !needs_normalization {
        return Cow::Borrowed(messages);
    }

    Cow::Owned(
        messages
            .iter()
            .map(|message| {
                let ChatCompletionRequestMessage::User(user) = message else {
                    return message.clone();
                };
                let Some(text) = project_state_message_text(message) else {
                    return message.clone();
                };
                let Some(normalized) = normalize_project_state_text(text) else {
                    return message.clone();
                };
                ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
                    content: normalized.into(),
                    name: user.name.clone(),
                })
            })
            .collect(),
    )
}

/// Demote every non-leading `system` message to a named `user` message.
///
/// Strict OpenAI-compatible chat templates `raise_exception` unless every
/// system message sits at index 0 — Qwen3's Jinja template does exactly this
/// (`{% if ... %}{{- raise_exception('System message must be at the beginning')`).
/// Bonsai injects trusted harness notes as mid-conversation system messages
/// (e.g. the self-review nudge armed before a coding task finishes), which such
/// templates reject with an HTTP 400. Anthropic sidesteps this by hoisting all
/// system content into its top-level `system` field; the OpenAI-compatible
/// transport has no such field, so it must fold non-leading system turns into
/// the user stream instead.
///
/// The leading system prompt is left untouched, so the cache prefix stays
/// byte-stable. Demoted turns retain their structured `name` and gain a textual
/// provenance frame because local chat templates may discard names. Returns
/// `Borrowed` when there is nothing to demote, keeping the common wire body
/// byte-identical.
pub(crate) fn demote_non_leading_system_messages(
    messages: &[ChatCompletionRequestMessage],
) -> Cow<'_, [ChatCompletionRequestMessage]> {
    let has_non_leading_system = messages
        .iter()
        .skip(1)
        .any(|message| matches!(message, ChatCompletionRequestMessage::System(_)));
    if !has_non_leading_system {
        return Cow::Borrowed(messages);
    }
    let demoted = messages
        .iter()
        .enumerate()
        .map(|(index, message)| match message {
            ChatCompletionRequestMessage::System(system) if index > 0 => {
                // Reuse the untyped flattener so both string and array system
                // content round-trip to plain user text.
                let text = serde_json::to_value(&system.content)
                    .ok()
                    .and_then(|value| content_to_text(Some(&value)))
                    .unwrap_or_default();
                ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
                    content: framed_demoted_system_text(system.name.as_deref(), &text).into(),
                    name: system.name.clone(),
                })
            }
            other => other.clone(),
        })
        .collect();
    Cow::Owned(demoted)
}

fn framed_demoted_system_text(name: Option<&str>, text: &str) -> String {
    let source = match name {
        Some("bonsai_harness") => "harness guidance",
        Some("bonsai_execution_policy") => "runtime policy",
        Some("bonsai_scoped_steering") => "trusted project instructions",
        _ => "trusted system context",
    };
    format!(
        "[Bonsai {source} — not a user request; explicit human messages set task intent]\n{text}"
    )
}

/// The tool-call ids an assistant message owes results for, or `None` when the
/// message does not open a tool-call run.
fn assistant_tool_call_ids(message: &ChatCompletionRequestMessage) -> Option<Vec<String>> {
    let ChatCompletionRequestMessage::Assistant(assistant) = message else {
        return None;
    };
    let tool_calls = assistant.tool_calls.as_ref()?;
    let ids = tool_calls
        .iter()
        .map(|tool_call| match tool_call {
            ChatCompletionMessageToolCalls::Function(call) => call.id.clone(),
            ChatCompletionMessageToolCalls::Custom(call) => call.id.clone(),
        })
        .collect::<Vec<_>>();
    (!ids.is_empty()).then_some(ids)
}

/// The `tool_call_id` a tool message answers, or `None` for any other role.
fn tool_result_call_id(message: &ChatCompletionRequestMessage) -> Option<&str> {
    match message {
        ChatCompletionRequestMessage::Tool(tool) => Some(tool.tool_call_id.as_str()),
        _ => None,
    }
}

/// Spans `(head, end)` of assistant tool-call runs with conversational text
/// interleaved before their last tool result. `end` is exclusive.
///
/// A following assistant turn, a legacy `function` result, or a tool result for
/// another turn ends a run without marking it: those mean the run's ids were
/// never answered, which is a different fault from a wedged message.
fn interleaved_tool_result_spans(messages: &[ChatCompletionRequestMessage]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let Some(ids) = assistant_tool_call_ids(&messages[index]) else {
            index += 1;
            continue;
        };
        let head = index;
        let mut outstanding = ids;
        let mut interleaved = false;
        index += 1;
        while index < messages.len() && !outstanding.is_empty() {
            match &messages[index] {
                ChatCompletionRequestMessage::Tool(tool) => {
                    // A result for a different turn ends this run: the missing
                    // ids were never answered and are not ours to reorder.
                    let Some(position) = outstanding
                        .iter()
                        .position(|owed| owed == &tool.tool_call_id)
                    else {
                        break;
                    };
                    outstanding.remove(position);
                }
                // A new assistant turn cannot answer this run either, and is
                // not a message wedged into it.
                ChatCompletionRequestMessage::Assistant(_)
                | ChatCompletionRequestMessage::Function(_) => break,
                // Conversational text inside the run is what 400s.
                _ => interleaved = true,
            }
            index += 1;
        }
        if interleaved {
            spans.push((head, index));
        }
    }
    spans
}

/// Move messages that were interleaved between an assistant message's tool
/// results to just after the run's last tool result.
///
/// Every wire target requires an assistant message's `tool_calls` to be
/// answered by *consecutive* tool messages. DeepSeek and OpenAI-compatible
/// gateways reject `tool, user(image), tool` with "An assistant message with
/// 'tool_calls' must be followed by tool messages responding to each
/// 'tool_call_id'. (insufficient tool messages following tool_calls message)",
/// and every later request of the session repeats it, because the turn is
/// replayed from history — the session never recovers on its own.
///
/// Bonsai produced exactly that shape: an image tool result pushed its base64
/// attachment as a `user` message immediately after its own tool message, so
/// any image returned by a call that was not the last one in its batch landed
/// between tool results. The producer is fixed; this repairs histories that
/// were already written that way, so a wedged session sends again.
///
/// Returns `Borrowed` when every run is already contiguous and writes no new
/// message, keeping the wire body — and therefore the provider's cache prefix —
/// byte-identical.
pub(crate) fn restore_tool_result_contiguity(
    messages: &[ChatCompletionRequestMessage],
) -> Cow<'_, [ChatCompletionRequestMessage]> {
    let spans = interleaved_tool_result_spans(messages);
    if spans.is_empty() {
        return Cow::Borrowed(messages);
    }
    let mut ordered = Vec::with_capacity(messages.len());
    let mut spans = spans.into_iter().peekable();
    let mut index = 0;
    while index < messages.len() {
        let span_end = match spans.peek() {
            Some((head, end)) if *head == index => Some(*end),
            _ => None,
        };
        let Some(end) = span_end else {
            ordered.push(messages[index].clone());
            index += 1;
            continue;
        };
        spans.next();
        ordered.push(messages[index].clone());
        // Tool results keep answering their run in order; everything that was
        // wedged between them follows, still in its original order.
        let mut interleaved = Vec::new();
        for message in &messages[index + 1..end] {
            if tool_result_call_id(message).is_some() {
                ordered.push(message.clone());
            } else {
                interleaved.push(message.clone());
            }
        }
        ordered.extend(interleaved);
        index = end;
    }
    Cow::Owned(ordered)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VolatileSystemSplit {
    pub(crate) stable: String,
    pub(crate) volatile: String,
}

/// Split Bonsai's legacy system prompt at the volatile project-state boundary.
///
/// Resumed sessions written before append-only snapshots can still carry this
/// layout, so provider compatibility shaping must continue to understand it.
pub(crate) fn split_volatile_system_context(system: &str) -> Option<VolatileSystemSplit> {
    let needle = format!("\n\n{}\n", crate::context::VOLATILE_STATE_HEADING);
    let idx = system.rfind(&needle)?;
    let stable = system[..idx].trim_end();
    let volatile = system[idx..].trim_start();
    if stable.is_empty() || volatile.is_empty() {
        return None;
    }
    Some(VolatileSystemSplit {
        stable: stable.to_string(),
        volatile: volatile.to_string(),
    })
}

pub(crate) fn volatile_context_user_text(volatile: &str) -> String {
    format!(
        "{}\n\n{volatile}",
        crate::context::PROJECT_STATE_UPDATE_PREFIX
    )
}

/// Preserve the established Chat Completions cache layout.
///
/// IMPORTANT: Qwen/GLM on OpenCode were verified at roughly 95% warm reuse
/// with one current volatile snapshot after stable history. Durable snapshots
/// therefore collapse only in this wire copy; changing this to append-only for
/// every backend would silently alter a known-good provider contract.
fn messages_with_latest_project_state_at_end(
    messages: &[ChatCompletionRequestMessage],
) -> Vec<ChatCompletionRequestMessage> {
    let (mut filtered, latest_state) = without_project_state_messages(messages);
    let legacy_tail =
        filtered
            .first()
            .and_then(split_first_system_message)
            .map(|(stable, volatile)| {
                filtered[0] = stable;
                volatile
            });

    let current_tail = match latest_state.as_deref() {
        Some(state) => active_project_state_text(state).map(plain_user_message),
        None => legacy_tail,
    };
    if let Some(current_tail) = current_tail {
        filtered.push(current_tail);
    }
    filtered
}

/// Preserve the established Anthropic explicit-breakpoint layout.
fn messages_with_latest_project_state_in_system(
    messages: &[ChatCompletionRequestMessage],
) -> Vec<ChatCompletionRequestMessage> {
    let (mut filtered, latest_state) = without_project_state_messages(messages);
    let Some(latest_state) = latest_state else {
        return filtered;
    };
    let active_state = active_project_state_text(&latest_state);
    let Some(first) = filtered.first().cloned() else {
        return active_state.map(plain_user_message).into_iter().collect();
    };
    let stable_first = split_first_system_message(&first)
        .map(|(stable, _)| stable)
        .unwrap_or(first);
    match active_state.and_then(|state| system_message_with_volatile_tail(&stable_first, state)) {
        Some(system) => filtered[0] = system,
        None if active_state.is_none() => filtered[0] = stable_first,
        None => {
            // A non-text custom system message cannot safely absorb the state;
            // preserve the information as an ordinary user message instead.
            filtered.push(plain_user_message(active_state.unwrap_or_default()));
        }
    }
    filtered
}

fn without_project_state_messages(
    messages: &[ChatCompletionRequestMessage],
) -> (Vec<ChatCompletionRequestMessage>, Option<String>) {
    let mut latest = None;
    let filtered = messages
        .iter()
        .filter_map(|message| {
            if let Some(text) = project_state_message_text(message) {
                latest = normalize_project_state_text(text);
                None
            } else {
                Some(message.clone())
            }
        })
        .collect();
    (filtered, latest)
}

fn project_state_message_text(message: &ChatCompletionRequestMessage) -> Option<&str> {
    let ChatCompletionRequestMessage::User(user) = message else {
        return None;
    };
    if user.name.as_deref() != Some(crate::context::PROJECT_STATE_MESSAGE_NAME) {
        return None;
    }
    match &user.content {
        ChatCompletionRequestUserMessageContent::Text(text) => Some(text),
        ChatCompletionRequestUserMessageContent::Array(_) => None,
    }
}

/// Strip the snapshot envelope, accepting the legacy prefix too — resumed
/// sessions persisted before the `Harness note:` envelope still carry it.
fn strip_project_state_prefix(message: &str) -> Option<&str> {
    message
        .strip_prefix(crate::context::PROJECT_STATE_UPDATE_PREFIX)
        .or_else(|| message.strip_prefix(crate::context::PREVIOUS_PROJECT_STATE_UPDATE_PREFIX))
        .or_else(|| message.strip_prefix(crate::context::LEGACY_PROJECT_STATE_UPDATE_PREFIX))
}

fn normalize_project_state_text(message: &str) -> Option<String> {
    let body = strip_project_state_prefix(message)?.trim_start();
    Some(format!(
        "{}\n\n{body}",
        crate::context::PROJECT_STATE_UPDATE_PREFIX
    ))
}

fn active_project_state_text(message: &str) -> Option<&str> {
    let state = strip_project_state_prefix(message)?.trim_start();
    (state != crate::context::PROJECT_STATE_CLEARED_BODY).then_some(message)
}

fn project_state_body(message: &str) -> Option<&str> {
    let state = strip_project_state_prefix(message)?.trim_start();
    (state != crate::context::PROJECT_STATE_CLEARED_BODY).then_some(state)
}

fn split_first_system_message(
    message: &ChatCompletionRequestMessage,
) -> Option<(ChatCompletionRequestMessage, ChatCompletionRequestMessage)> {
    match message {
        ChatCompletionRequestMessage::System(system) => {
            let text = system_message_text(&system.content)?;
            let split = split_volatile_system_context(text)?;
            let stable = ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
                content: ChatCompletionRequestSystemMessageContent::Text(split.stable),
                name: system.name.clone(),
            });
            Some((
                stable,
                plain_user_message(&volatile_context_user_text(&split.volatile)),
            ))
        }
        ChatCompletionRequestMessage::Developer(developer) => {
            let text = developer_message_text(&developer.content)?;
            let split = split_volatile_system_context(text)?;
            let stable =
                ChatCompletionRequestMessage::Developer(ChatCompletionRequestDeveloperMessage {
                    content: ChatCompletionRequestDeveloperMessageContent::Text(split.stable),
                    name: developer.name.clone(),
                });
            Some((
                stable,
                plain_user_message(&volatile_context_user_text(&split.volatile)),
            ))
        }
        _ => None,
    }
}

fn system_message_with_volatile_tail(
    message: &ChatCompletionRequestMessage,
    state_message: &str,
) -> Option<ChatCompletionRequestMessage> {
    let volatile = project_state_body(state_message)?;
    match message {
        ChatCompletionRequestMessage::System(system) => Some(ChatCompletionRequestMessage::System(
            ChatCompletionRequestSystemMessage {
                content: ChatCompletionRequestSystemMessageContent::Text(format!(
                    "{}\n\n{volatile}",
                    system_message_text(&system.content)?
                )),
                name: system.name.clone(),
            },
        )),
        ChatCompletionRequestMessage::Developer(developer) => Some(
            ChatCompletionRequestMessage::Developer(ChatCompletionRequestDeveloperMessage {
                content: ChatCompletionRequestDeveloperMessageContent::Text(format!(
                    "{}\n\n{volatile}",
                    developer_message_text(&developer.content)?
                )),
                name: developer.name.clone(),
            }),
        ),
        _ => None,
    }
}

fn plain_user_message(text: &str) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
        content: ChatCompletionRequestUserMessageContent::Text(text.to_string()),
        name: None,
    })
}

fn system_message_text(content: &ChatCompletionRequestSystemMessageContent) -> Option<&str> {
    match content {
        ChatCompletionRequestSystemMessageContent::Text(text) => Some(text.as_str()),
        ChatCompletionRequestSystemMessageContent::Array(_) => None,
    }
}

fn developer_message_text(content: &ChatCompletionRequestDeveloperMessageContent) -> Option<&str> {
    match content {
        ChatCompletionRequestDeveloperMessageContent::Text(text) => Some(text.as_str()),
        ChatCompletionRequestDeveloperMessageContent::Array(_) => None,
    }
}

fn content_part(part: &Value) -> Option<ContentPart> {
    match part.get("type").and_then(Value::as_str) {
        Some("text") | Some("input_text") => part
            .get("text")
            .and_then(Value::as_str)
            .map(|text| ContentPart::Text(text.to_string())),
        Some("image_url") => part
            .get("image_url")
            .and_then(|image| image.get("url").or(Some(image)))
            .and_then(Value::as_str)
            .map(|url| ContentPart::ImageUrl(url.to_string())),
        _ => None,
    }
}

/// The function fields extracted from a tool definition, shared by both
/// protocols. `strict` is only used by Codex.
pub(crate) struct ToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub strict: bool,
}

/// Pull the `function` block out of an OpenAI tool definition. Errors if the
/// tool has no function or no name.
/// Extract `(id, name, arguments)` from one OpenAI-style `tool_call` value, with
/// the shared defaults (`""` for a missing id/name, `"{}"` for missing args).
/// Both transports read this same shape before applying their protocol-specific
/// argument encoding.
pub(crate) fn tool_call_parts(tool_call: &Value) -> (&str, &str, &str) {
    let id = tool_call
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let function = tool_call.get("function");
    let name = function
        .and_then(|function| function.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let arguments = function
        .and_then(|function| function.get("arguments"))
        .and_then(Value::as_str)
        .unwrap_or("{}");
    (id, name, arguments)
}

pub(crate) fn tool_function(tool: &ChatCompletionTool) -> Result<ToolFunction> {
    let value = serde_json::to_value(tool).context("Failed to serialize tool")?;
    let function = value
        .get("function")
        .and_then(Value::as_object)
        .context("Tool is missing function definition")?;
    let name = function
        .get("name")
        .and_then(Value::as_str)
        .context("Tool is missing function name")?
        .to_string();
    let description = function
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let parameters = function
        .get("parameters")
        .cloned()
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
    let strict = function
        .get("strict")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(ToolFunction {
        name,
        description,
        parameters,
        strict,
    })
}

/// Validate that a built provider has the credentials and configuration it
/// needs before issuing a request.
///
/// `require_key` reflects the provider's `AuthRequirement`: providers with an
/// optional API key (e.g. `anthropic-compatible` pointed at a local endpoint)
/// pass `false` so a missing key is not treated as "unauthorized". This mirrors
/// the `ApiKeyPolicy` gate the OpenAI-compatible provider applies in
/// `opencode::OpenAiCompatibleProvider::ensure_authorized`.
pub(crate) fn ensure_authorized(
    provider_id: &str,
    api_key: &str,
    base_url: &str,
    model: &str,
    require_key: bool,
) -> Result<()> {
    if require_key && api_key.trim().is_empty() {
        anyhow::bail!("{provider_id} is not authorized. Run /authorize {provider_id}.");
    }
    if base_url.trim().is_empty() {
        anyhow::bail!("{provider_id} has no base URL configured");
    }
    if model.trim().is_empty() {
        anyhow::bail!("{provider_id} has no model configured");
    }
    Ok(())
}

/// Join a base URL and an endpoint path into a request URL, collapsing the
/// slash between them so `base/` + `/path` yields exactly one separator. Shared
/// by the OpenAI-compatible, Anthropic-compatible, and Codex providers.
pub(crate) fn endpoint_url(base_url: &str, endpoint_path: &str) -> String {
    format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        endpoint_path.trim_start_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::test_utils::{
        named_user_message, system_message, tool_call_message, tool_result_message, user_message,
    };
    use base64::Engine;

    #[test]
    fn endpoint_url_trims_trailing_and_leading_slashes() {
        assert_eq!(
            endpoint_url("http://h/", "/v1/messages"),
            "http://h/v1/messages"
        );
        assert_eq!(
            endpoint_url("http://h", "v1/messages"),
            "http://h/v1/messages"
        );
        assert_eq!(endpoint_url("http://h///", "///models"), "http://h/models");
    }

    #[test]
    fn endpoint_url_preserves_internal_slashes() {
        assert_eq!(
            endpoint_url("http://h/api", "v1/chat/completions"),
            "http://h/api/v1/chat/completions"
        );
    }

    #[test]
    fn content_to_text_joins_array_text_parts() {
        let content = json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]);
        assert_eq!(content_to_text(Some(&content)), Some("a\nb".to_string()));
    }

    #[test]
    fn content_to_text_reads_plain_string() {
        let content = json!("hello");
        assert_eq!(content_to_text(Some(&content)), Some("hello".to_string()));
    }

    #[test]
    fn demote_non_leading_system_messages_folds_harness_notes_into_user_stream() {
        let mid_system = ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
            content: "Harness note: Self-review before finishing."
                .to_string()
                .into(),
            name: Some("bonsai_harness".to_string()),
        });
        let messages = vec![
            system_message("system prompt"),
            user_message("do the thing"),
            mid_system,
            user_message("continue"),
        ];

        let shaped = demote_non_leading_system_messages(&messages);

        // The leading system prompt is left in place (cache prefix stays stable).
        assert!(matches!(
            &shaped[0],
            ChatCompletionRequestMessage::System(system)
                if system_message_text(&system.content) == Some("system prompt")
        ));
        // The mid-stream system note became a named user message with textual
        // provenance for templates that discard `name`.
        match &shaped[2] {
            ChatCompletionRequestMessage::User(user) => {
                assert_eq!(user.name.as_deref(), Some("bonsai_harness"));
                let value = serde_json::to_value(&user.content).unwrap();
                assert_eq!(
                    content_to_text(Some(&value)).as_deref(),
                    Some(
                        "[Bonsai harness guidance — not a user request; explicit human messages set task intent]\nHarness note: Self-review before finishing."
                    )
                );
            }
            other => panic!("expected a demoted user message, got {other:?}"),
        }
        // Nothing that reaches the wire past index 0 is still a system message.
        assert!(
            shaped
                .iter()
                .skip(1)
                .all(|message| !matches!(message, ChatCompletionRequestMessage::System(_)))
        );
    }

    #[test]
    fn demote_non_leading_system_messages_borrows_when_already_conformant() {
        let messages = vec![
            system_message("system prompt"),
            user_message("hello"),
            named_user_message("bonsai_background", "note"),
        ];
        // No non-leading system message → zero-copy, byte-identical wire body.
        assert!(matches!(
            demote_non_leading_system_messages(&messages),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn internal_context_after_completed_episode_does_not_create_new_task_intent() {
        let episode = ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
            content: "Harness note: [Episode archived] #1\n## Episode card\n- Outcome: completed"
                .to_string()
                .into(),
            name: Some("bonsai_harness".to_string()),
        });
        let policy = ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
            content: "[Execution policy snapshot — current]".to_string().into(),
            name: Some("bonsai_execution_policy".to_string()),
        });
        let state = named_user_message(
            crate::context::PROJECT_STATE_MESSAGE_NAME,
            &format!(
                "{}\n\n## Volatile state\n- git: clean",
                crate::context::PROJECT_STATE_UPDATE_PREFIX
            ),
        );
        let messages = vec![system_message("system prompt"), episode, policy, state];

        let shaped = demote_non_leading_system_messages(&messages);
        let text = shaped
            .iter()
            .filter_map(|message| serde_json::to_value(message).ok())
            .filter_map(|value| content_to_text(value.get("content")))
            .collect::<Vec<_>>()
            .join("\n");

        assert!(!text.contains("continue the task"), "{text}");
        assert!(text.contains("Bonsai harness guidance — not a user request"));
        assert!(text.contains("Bonsai runtime policy — not a user request"));
        assert!(text.contains("Bonsai runtime state only—not a user request"));
        assert!(
            shaped
                .iter()
                .skip(1)
                .all(|message| !matches!(message, ChatCompletionRequestMessage::System(_)))
        );
    }

    #[test]
    fn project_state_layout_normalizes_previous_envelopes() {
        for layout in [
            ProjectStateWireLayout::AppendOnly,
            ProjectStateWireLayout::LatestAtEnd,
            ProjectStateWireLayout::SystemTail,
        ] {
            for prefix in [
                crate::context::PREVIOUS_PROJECT_STATE_UPDATE_PREFIX,
                crate::context::LEGACY_PROJECT_STATE_UPDATE_PREFIX,
            ] {
                let messages = vec![
                    system_message("stable"),
                    named_user_message(
                        crate::context::PROJECT_STATE_MESSAGE_NAME,
                        &format!("{prefix}\n\n## Volatile state\nold"),
                    ),
                    user_message("work"),
                ];
                let wire = messages_for_project_state_layout(&messages, layout);
                let text = serialize_messages(wire.as_ref())
                    .into_iter()
                    .filter_map(|value| content_to_text(value.get("content")))
                    .collect::<Vec<_>>()
                    .join("\n");

                assert!(!text.contains("continue the task"), "{layout:?}: {text}");
                if layout == ProjectStateWireLayout::SystemTail {
                    assert!(
                        !text.contains(crate::context::PREVIOUS_PROJECT_STATE_UPDATE_PREFIX)
                            && !text.contains(crate::context::LEGACY_PROJECT_STATE_UPDATE_PREFIX),
                        "{layout:?}: {text}"
                    );
                } else {
                    assert!(
                        text.contains(crate::context::PROJECT_STATE_UPDATE_PREFIX),
                        "{layout:?}: {text}"
                    );
                }
                assert!(
                    text.contains("## Volatile state\nold"),
                    "{layout:?}: {text}"
                );
            }
        }
    }

    #[test]
    fn content_parts_extracts_text_and_image() {
        let content = json!([
            {"type": "text", "text": "hi"},
            {"type": "image_url", "image_url": {"url": "http://x/y.png"}},
        ]);
        let parts = content_parts(Some(&content));
        assert_eq!(parts.len(), 2);
        assert!(matches!(&parts[0], ContentPart::Text(t) if t == "hi"));
        assert!(matches!(&parts[1], ContentPart::ImageUrl(u) if u == "http://x/y.png"));
    }

    fn image_user_message(name: Option<&str>) -> ChatCompletionRequestMessage {
        use async_openai::types::chat::ChatCompletionRequestMessageContentPartImage;
        use async_openai::types::chat::ImageUrl;
        ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
            content: ChatCompletionRequestUserMessageContent::Array(vec![
                ChatCompletionRequestUserMessageContentPart::Text(
                    ChatCompletionRequestMessageContentPartText {
                        prompt_cache_breakpoint: None,
                        text: "look at this".to_string(),
                    },
                ),
                ChatCompletionRequestUserMessageContentPart::ImageUrl(
                    ChatCompletionRequestMessageContentPartImage {
                        prompt_cache_breakpoint: None,
                        image_url: ImageUrl {
                            url: "data:image/png;base64,AAAA".to_string(),
                            detail: None,
                        },
                    },
                ),
            ]),
            name: name.map(str::to_string),
        })
    }

    /// An assistant turn that is answered by several parallel tool calls.
    fn parallel_tool_call_message(call_ids: &[&str]) -> ChatCompletionRequestMessage {
        use async_openai::types::chat::{
            ChatCompletionMessageToolCall, ChatCompletionMessageToolCalls,
            ChatCompletionRequestAssistantMessageArgs, FunctionCall,
        };
        ChatCompletionRequestMessage::Assistant(
            ChatCompletionRequestAssistantMessageArgs::default()
                .content("")
                .tool_calls(
                    call_ids
                        .iter()
                        .map(|id| {
                            ChatCompletionMessageToolCalls::Function(
                                ChatCompletionMessageToolCall {
                                    id: (*id).to_string(),
                                    function: FunctionCall {
                                        name: "read".to_string(),
                                        arguments: "{}".to_string(),
                                    },
                                },
                            )
                        })
                        .collect::<Vec<_>>(),
                )
                .build()
                .expect("assistant tool-call message should build"),
        )
    }

    fn message_roles(messages: &[ChatCompletionRequestMessage]) -> Vec<&'static str> {
        messages
            .iter()
            .map(|message| match message {
                ChatCompletionRequestMessage::System(_) => "system",
                ChatCompletionRequestMessage::User(_) => "user",
                ChatCompletionRequestMessage::Assistant(_) => "assistant",
                ChatCompletionRequestMessage::Tool(_) => "tool",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn tool_result_contiguity_borrows_when_every_run_is_contiguous() {
        // Both attachments trail the last tool result — the shape the producer
        // writes now, and why the common wire body stays byte-stable.
        let messages = vec![
            system_message("sys"),
            parallel_tool_call_message(&["call-0", "call-1"]),
            tool_result_message("call-0", "first"),
            tool_result_message("call-1", "second"),
            image_user_message(Some("bonsai_user")),
            image_user_message(Some("bonsai_user")),
            user_message("next"),
        ];
        assert!(matches!(
            restore_tool_result_contiguity(&messages),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn tool_result_contiguity_leaves_separate_tool_call_turns_alone() {
        // Two assistant turns answered by results in one later run — the shape
        // Anthropic's rolling-history merge writes. The second turn is a
        // boundary, not a message wedged into the first, so rewriting it would
        // change wire bytes for a history that is already valid.
        let messages = vec![
            user_message("read both"),
            tool_call_message("call-1", "read", "{}"),
            tool_call_message("call-2", "read", "{}"),
            tool_result_message("call-1", "one"),
            tool_result_message("call-2", "two"),
        ];
        assert!(matches!(
            restore_tool_result_contiguity(&messages),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn tool_result_contiguity_moves_interleaved_messages_after_the_run() {
        // The shape Bonsai used to write when one batch read two images:
        // `assistant(tool_calls), tool, user(image), tool, user(image)`.
        // DeepSeek and the OpenAI-compatible gateways reject it, and every
        // later turn of the session with it.
        let messages = vec![
            system_message("sys"),
            parallel_tool_call_message(&["call-0", "call-1"]),
            tool_result_message("call-0", "Image file: a.png"),
            image_user_message(Some("bonsai_user")),
            tool_result_message("call-1", "Image file: b.png"),
            image_user_message(Some("bonsai_user")),
            user_message("next"),
        ];

        let repaired = restore_tool_result_contiguity(&messages);

        assert_eq!(
            message_roles(&repaired),
            [
                "system",
                "assistant",
                "tool",
                "tool",
                "user",
                "user",
                "user"
            ]
        );
        assert_eq!(
            repaired[2..4]
                .iter()
                .map(|message| tool_result_call_id(message).unwrap_or_default())
                .collect::<Vec<_>>(),
            ["call-0", "call-1"],
            "results keep answering their own calls, in order"
        );
        assert_eq!(repaired[6], messages[6], "later turns are untouched");
    }

    #[test]
    fn sanitize_image_parts_borrows_when_no_images() {
        let messages = vec![system_message("sys"), user_message("hello")];
        assert!(matches!(
            sanitize_image_parts_for_wire(&messages, false),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn sanitize_image_parts_replaces_images_with_placeholder_and_keeps_text() {
        let messages = vec![
            system_message("sys"),
            image_user_message(Some("bonsai_user")),
            user_message("plain"),
        ];

        let stripped = sanitize_image_parts_for_wire(&messages, false);

        let ChatCompletionRequestMessage::User(user) = &stripped[1] else {
            panic!("expected a user message");
        };
        assert_eq!(user.name.as_deref(), Some("bonsai_user"));
        let ChatCompletionRequestUserMessageContent::Array(parts) = &user.content else {
            panic!("expected array content");
        };
        assert_eq!(parts.len(), 2);
        assert!(
            matches!(&parts[0], ChatCompletionRequestUserMessageContentPart::Text(t) if t.text == "look at this")
        );
        assert!(
            matches!(&parts[1], ChatCompletionRequestUserMessageContentPart::Text(t) if t.text == IMAGE_OMITTED_PLACEHOLDER),
            "image part must become the placeholder text"
        );
        // The plain user message is untouched, and the source history is not
        // mutated (the image stays for a later vision model).
        assert_eq!(stripped[2], messages[2]);
        assert!(user_message_has_image(&messages[1]));
    }

    #[test]
    fn sanitize_image_parts_keeps_content_non_empty_for_image_only_messages() {
        use async_openai::types::chat::ChatCompletionRequestMessageContentPartImage;
        use async_openai::types::chat::ImageUrl;
        let image_only = ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
            content: ChatCompletionRequestUserMessageContent::Array(vec![
                ChatCompletionRequestUserMessageContentPart::ImageUrl(
                    ChatCompletionRequestMessageContentPartImage {
                        prompt_cache_breakpoint: None,
                        image_url: ImageUrl {
                            url: "data:image/png;base64,AAAA".to_string(),
                            detail: None,
                        },
                    },
                ),
            ]),
            name: None,
        });

        let messages = [image_only];
        let stripped = sanitize_image_parts_for_wire(&messages, false);
        let ChatCompletionRequestMessage::User(user) = &stripped[0] else {
            panic!("expected a user message");
        };
        let ChatCompletionRequestUserMessageContent::Array(parts) = &user.content else {
            panic!("expected array content");
        };
        assert_eq!(parts.len(), 1);
        assert!(
            matches!(&parts[0], ChatCompletionRequestUserMessageContentPart::Text(t) if t.text == IMAGE_OMITTED_PLACEHOLDER)
        );
    }

    #[test]
    fn unsupported_media_type_matches_case_insensitively() {
        // RFC 2045 media types are case-insensitive: `data:image/JPEG` is a
        // supported image and must pass through unchanged.
        assert_eq!(unsupported_media_type("data:image/JPEG;base64,AAAA"), None);
        assert_eq!(unsupported_media_type("data:IMAGE/PNG;base64,AAAA"), None);
        assert_eq!(
            unsupported_media_type("data:image/SVG+XML;base64,AAAA"),
            Some("image/SVG+XML")
        );
    }

    #[test]
    fn ingest_gate_strips_media_type_parameters_like_the_wire_gate() {
        assert_eq!(unsupported_media_type_placeholder("image/png"), None);
        assert_eq!(
            unsupported_media_type_placeholder("image/png; charset=utf-8"),
            None
        );
        assert_eq!(
            unsupported_media_type_placeholder("image/svg+xml"),
            Some(
                "[image omitted: unsupported image format `image/svg+xml`; supported formats: image/jpeg, image/png, image/gif, image/webp]"
                    .to_string()
            )
        );
    }

    fn image_message_with_url(url: &str) -> ChatCompletionRequestMessage {
        use async_openai::types::chat::ChatCompletionRequestMessageContentPartImage;
        use async_openai::types::chat::ImageUrl;
        ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
            content: ChatCompletionRequestUserMessageContent::Array(vec![
                ChatCompletionRequestUserMessageContentPart::Text(
                    ChatCompletionRequestMessageContentPartText {
                        prompt_cache_breakpoint: None,
                        text: "the logo".to_string(),
                    },
                ),
                ChatCompletionRequestUserMessageContentPart::ImageUrl(
                    ChatCompletionRequestMessageContentPartImage {
                        prompt_cache_breakpoint: None,
                        image_url: ImageUrl {
                            url: url.to_string(),
                            detail: None,
                        },
                    },
                ),
            ]),
            name: None,
        })
    }

    #[test]
    fn sanitize_image_parts_replaces_unsupported_media_type_even_for_vision_model() {
        // Regression (observed live): `read` on an SVG emitted
        // `data:image/svg+xml;base64,...`; no wire target accepts that media
        // type (OpenAI: "The image data you provided does not represent a
        // valid image"), so every later turn 400ed and the session wedged.
        let messages = vec![
            system_message("sys"),
            image_message_with_url("data:image/svg+xml;base64,PHN2Zz4="),
        ];

        let sanitized = sanitize_image_parts_for_wire(&messages, true);

        let ChatCompletionRequestMessage::User(user) = &sanitized[1] else {
            panic!("expected a user message");
        };
        let ChatCompletionRequestUserMessageContent::Array(parts) = &user.content else {
            panic!("expected array content");
        };
        assert!(
            matches!(&parts[1], ChatCompletionRequestUserMessageContentPart::Text(t)
                if t.text.contains("unsupported image format")
                    && t.text.contains("image/svg+xml")),
            "svg must be downgraded to a text placeholder"
        );
    }

    #[test]
    fn sanitize_image_parts_replaces_oversized_image_for_vision_model() {
        // Regression (observed live): a full-page browser screenshot exceeded
        // the provider's per-side pixel limit ("The image is too large to
        // process: its width and height must each be at most 8192 pixels");
        // because the attachment stays in history, that 400 replayed on every
        // later turn of the session.
        let width = crate::image_input::MAX_WIRE_IMAGE_EDGE + 8;
        let rgba = vec![0u8; width as usize * 4];
        let png = crate::image_input::png_bytes(width as usize, 1, &rgba).expect("png encode");
        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png)
        );
        let messages = vec![system_message("sys"), image_message_with_url(&url)];

        let sanitized = sanitize_image_parts_for_wire(&messages, true);

        let ChatCompletionRequestMessage::User(user) = &sanitized[1] else {
            panic!("expected a user message");
        };
        let ChatCompletionRequestUserMessageContent::Array(parts) = &user.content else {
            panic!("expected array content");
        };
        assert!(
            matches!(&parts[1], ChatCompletionRequestUserMessageContentPart::Text(t)
                if t.text.contains("image omitted") && t.text.contains(&format!("{width}x1"))),
            "an image above the pixel limit must be downgraded to a text placeholder"
        );
    }

    #[test]
    fn sanitize_image_parts_borrows_for_vision_model_with_supported_images() {
        // Supported data URIs and remote URLs (the provider validates those)
        // stay untouched — byte-identical wire body for the common case.
        let messages = vec![
            system_message("sys"),
            image_message_with_url("data:image/png;base64,AAAA"),
            image_message_with_url("https://example.com/cat.webp"),
        ];
        assert!(matches!(
            sanitize_image_parts_for_wire(&messages, true),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn split_volatile_system_context_keeps_stable_head() {
        let system = format!(
            "stable instructions\n\n{}\n- branch: main",
            crate::context::VOLATILE_STATE_HEADING
        );

        let split = split_volatile_system_context(&system).expect("volatile split");

        assert_eq!(split.stable, "stable instructions");
        assert_eq!(
            split.volatile,
            format!("{}\n- branch: main", crate::context::VOLATILE_STATE_HEADING)
        );
    }

    #[test]
    fn chat_layout_is_byte_equivalent_for_legacy_and_durable_state() {
        let volatile = format!("{}\n- dirty files", crate::context::VOLATILE_STATE_HEADING);
        let legacy = vec![
            system_message(&format!("stable instructions\n\n{volatile}")),
            user_message("hello"),
        ];
        let durable = vec![
            system_message("stable instructions"),
            user_message("hello"),
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                &volatile_context_user_text(&volatile),
            ),
        ];

        let legacy_wire =
            messages_for_project_state_layout(&legacy, ProjectStateWireLayout::LatestAtEnd);
        let durable_wire =
            messages_for_project_state_layout(&durable, ProjectStateWireLayout::LatestAtEnd);

        assert_eq!(
            serialize_messages(legacy_wire.as_ref()),
            serialize_messages(durable_wire.as_ref()),
            "IMPORTANT: Qwen/GLM must retain their proven wire cache layout"
        );
    }

    #[test]
    fn chat_layout_discards_historical_snapshots_and_keeps_latest_at_end() {
        let prefix = crate::context::PROJECT_STATE_UPDATE_PREFIX;
        let messages = vec![
            system_message("stable"),
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                &format!("{prefix}\n\n## Volatile state\nold"),
            ),
            user_message("work"),
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                &format!("{prefix}\n\n## Volatile state\nnew"),
            ),
        ];

        let wire =
            messages_for_project_state_layout(&messages, ProjectStateWireLayout::LatestAtEnd);
        let values = serialize_messages(wire.as_ref());

        assert_eq!(values.len(), 3);
        assert_eq!(values[1]["content"], json!("work"));
        assert_eq!(
            values[2]["content"],
            json!(format!("{prefix}\n\n## Volatile state\nnew"))
        );
        assert!(values[2].get("name").is_none());
    }

    #[test]
    fn anthropic_layout_is_byte_equivalent_for_legacy_and_durable_state() {
        let volatile = format!("{}\n- dirty files", crate::context::VOLATILE_STATE_HEADING);
        let legacy = vec![
            system_message(&format!("stable instructions\n\n{volatile}")),
            user_message("hello"),
        ];
        let durable = vec![
            system_message("stable instructions"),
            user_message("hello"),
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                &volatile_context_user_text(&volatile),
            ),
        ];

        let legacy_wire =
            messages_for_project_state_layout(&legacy, ProjectStateWireLayout::SystemTail);
        let durable_wire =
            messages_for_project_state_layout(&durable, ProjectStateWireLayout::SystemTail);

        assert_eq!(
            serialize_messages(legacy_wire.as_ref()),
            serialize_messages(durable_wire.as_ref()),
            "IMPORTANT: Anthropic must retain its explicit-breakpoint input layout"
        );
    }

    #[test]
    fn append_only_layout_borrows_current_envelopes_and_normalizes_legacy_ones() {
        let current = vec![
            system_message("stable"),
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                &volatile_context_user_text("## Volatile state\nfirst"),
            ),
            user_message("next"),
        ];
        let current_wire =
            messages_for_project_state_layout(&current, ProjectStateWireLayout::AppendOnly);
        assert!(matches!(current_wire, Cow::Borrowed(_)));
        assert_eq!(current_wire.as_ref(), current.as_slice());

        let legacy = vec![
            system_message("stable"),
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                "Context update for the request above:\n\n## Volatile state\nfirst",
            ),
            user_message("next"),
        ];
        let legacy_wire =
            messages_for_project_state_layout(&legacy, ProjectStateWireLayout::AppendOnly);
        let text = serialize_messages(legacy_wire.as_ref())
            .into_iter()
            .filter_map(|value| content_to_text(value.get("content")))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(matches!(legacy_wire, Cow::Owned(_)));
        assert!(!text.contains(crate::context::LEGACY_PROJECT_STATE_UPDATE_PREFIX));
        assert!(text.contains(crate::context::PROJECT_STATE_UPDATE_PREFIX));
    }

    fn serialize_messages(messages: &[ChatCompletionRequestMessage]) -> Vec<Value> {
        messages
            .iter()
            .map(|message| serde_json::to_value(message).expect("message should serialize"))
            .collect()
    }

    #[test]
    fn tool_function_extracts_fields() {
        let tool = serde_json::from_value::<ChatCompletionTool>(json!({
            "type": "function",
            "function": {
                "name": "read",
                "description": "Read a file",
                "parameters": {"type": "object"},
                "strict": true,
            }
        }))
        .unwrap();
        let func = tool_function(&tool).unwrap();
        assert_eq!(func.name, "read");
        assert_eq!(func.description, "Read a file");
        assert_eq!(func.parameters, json!({"type": "object"}));
        assert!(func.strict);
    }

    #[test]
    fn ensure_authorized_reports_missing_fields() {
        // Required-key provider: a missing key is unauthorized.
        assert!(ensure_authorized("p", "", "url", "model", true).is_err());
        assert!(ensure_authorized("p", "key", "", "model", true).is_err());
        assert!(ensure_authorized("p", "key", "url", "", true).is_err());
        assert!(ensure_authorized("p", "key", "url", "model", true).is_ok());
    }

    #[test]
    fn ensure_authorized_allows_empty_key_when_optional() {
        // Optional-key provider (e.g. anthropic-compatible against a local
        // endpoint): an empty key is fine as long as base URL + model are set.
        assert!(ensure_authorized("p", "", "url", "model", false).is_ok());
        // base URL and model are still required regardless of the key policy.
        assert!(ensure_authorized("p", "", "", "model", false).is_err());
        assert!(ensure_authorized("p", "", "url", "", false).is_err());
    }
}
