//! Builders for the chat messages the agent installs into its history.
//!
//! Every constructor here is infallible: the underlying async-openai builders
//! only fail when a required field is left unset, and these helpers always set
//! `content`. Constructing the message structs directly removes the
//! `.expect("…owned content")` clutter that previously surrounded every call
//! site without introducing a spurious `Result`.

use async_openai::types::chat::{
    ChatCompletionRequestAssistantMessage, ChatCompletionRequestSystemMessage,
    ChatCompletionRequestUserMessage,
};

use super::*;

/// Append the dynamic project-context block to a persona prompt when present.
fn with_project_context(prompt: &str, context: &str) -> String {
    let mut content = prompt.to_string();
    if !context.trim().is_empty() {
        content.push_str("\n\n# Project context\n\n");
        content.push_str(context);
    }
    content
}

pub(super) fn with_operator_suffix(prompt: &str, suffix: Option<&str>) -> String {
    let Some(suffix) = suffix.map(str::trim).filter(|suffix| !suffix.is_empty()) else {
        return prompt.to_string();
    };
    format!("{prompt}\n\n# Additional operator instructions\n\n{suffix}")
}

fn system_message_from_content(content: String) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
        content: content.into(),
        name: None,
    })
}

/// The full system message for a persona prompt: the prompt plus the dynamic
/// project-context block when one is present.
pub(super) fn system_message_from_prompt(
    prompt: &str,
    context: &str,
) -> ChatCompletionRequestMessage {
    system_message_from_content(with_project_context(prompt, context))
}

/// The full system message for a mode: the static persona prompt plus the
/// dynamic project-context block when one is present.
#[cfg(test)]
pub(super) fn system_message(mode: AgentMode, context: &str) -> ChatCompletionRequestMessage {
    system_message_from_prompt(persona::persona_for(mode).system_prompt(), context)
}

/// A trusted context note loaded at runtime, such as an on-demand skill body.
pub(super) fn trusted_context_message(text: &str) -> ChatCompletionRequestMessage {
    system_message_from_content(text.to_string())
}

const SCOPED_STEERING_MESSAGE_NAME: &str = "bonsai_scoped_steering";

/// A trusted path-scoped steering update with durable provenance. The name is
/// checked when restoring a persisted conversation so user-authored content can
/// never impersonate instruction coverage.
pub(super) fn scoped_steering_message(text: &str) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
        content: text.to_string().into(),
        name: Some(SCOPED_STEERING_MESSAGE_NAME.to_string()),
    })
}

pub(crate) fn is_scoped_steering_message(message: &ChatCompletionRequestMessage) -> bool {
    matches!(
        message,
        ChatCompletionRequestMessage::System(system)
            if system.name.as_deref() == Some(SCOPED_STEERING_MESSAGE_NAME)
    )
}

/// Build an injected context message with role- and name-level provenance.
/// Peer/external content remains user-role data even though its source is
/// structured; only trusted harness/background notes receive system authority.
pub(super) fn provenance_message(
    provenance: MessageProvenance,
    text: &str,
) -> ChatCompletionRequestMessage {
    if provenance.is_trusted_system() {
        return ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
            content: text.to_string().into(),
            name: provenance.wire_name().map(str::to_string),
        });
    }
    ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
        content: text.to_string().into(),
        name: provenance.wire_name().map(str::to_string),
    })
}

/// Human intent excludes named background notes, even when they use user role.
pub(super) fn is_human_user_message(message: &ChatCompletionRequestMessage) -> bool {
    matches!(message, ChatCompletionRequestMessage::User(user) if user.name.is_none())
}

/// A cache-safe snapshot of volatile project state.
///
/// IMPORTANT: these messages are deliberately user-role, named, and
/// append-only. Do not promote them into the system message or relocate the
/// newest snapshot during provider request shaping: GPT prompt caching records
/// message-boundary prefixes, and either change destroys the cache lineage for
/// every assistant/tool message that followed the prior snapshot.
pub(super) fn project_state_message(text: &str) -> ChatCompletionRequestMessage {
    provenance_message(MessageProvenance::ProjectState, text)
}

const EXECUTION_POLICY_NAME: &str = "bonsai_execution_policy";

pub(crate) fn is_execution_policy_message(message: &ChatCompletionRequestMessage) -> bool {
    matches!(message, ChatCompletionRequestMessage::System(system)
        if system.name.as_deref() == Some(EXECUTION_POLICY_NAME))
}

/// Append-only trusted runtime-policy note. A newer note explicitly supersedes
/// older ones without changing the stable system-message prefix.
pub(super) fn execution_policy_message(content: &str) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
        content: content.to_string().into(),
        name: Some(EXECUTION_POLICY_NAME.to_string()),
    })
}

pub(super) fn is_project_state_message(message: &ChatCompletionRequestMessage) -> bool {
    matches!(
        message,
        ChatCompletionRequestMessage::User(user)
            if user.name.as_deref() == MessageProvenance::ProjectState.wire_name()
    )
}

pub(super) fn is_volatile_terminal_message(message: &ChatCompletionRequestMessage) -> bool {
    matches!(
        message,
        ChatCompletionRequestMessage::User(user)
            if user.name.as_deref() == MessageProvenance::Terminal.wire_name()
                || user.name.as_deref() == MessageProvenance::Background.wire_name()
                    && try_message_content_string(message).is_some_and(|content| {
                        content.contains("source=\"running interactive terminal status\"")
                    })
    )
}

/// Like [`system_message_from_prompt`], but appends a transition section so the
/// model drops the old persona when switching personas mid-conversation.
pub(super) fn system_message_from_prompt_with_transition(
    prompt: &str,
    context: &str,
    from_name: &str,
    to_name: &str,
) -> ChatCompletionRequestMessage {
    use std::fmt::Write as _;
    let mut content = with_project_context(prompt, context);
    let _ = write!(
        content,
        "\n\n# Mode transition\n\n\
         The conversation history above is from your previous {from_name} mode session. \
         You are now in {to_name} mode with a different tool set and persona. \
         Do not reference or continue the {from_name} workflow.",
    );
    system_message_from_content(content)
}

/// Place a freshly-built system message at index 0, pushing when the buffer is
/// empty. Centralizes the "push vs replace slot 0" choice that several call
/// sites previously open-coded.
pub(super) fn set_system_message(
    messages: &mut Vec<ChatCompletionRequestMessage>,
    message: ChatCompletionRequestMessage,
) {
    if messages.is_empty() {
        messages.push(message);
    } else {
        messages[0] = message;
    }
}

/// A `User` message wrapping owned text.
pub(super) fn user_text_message(text: &str) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
        content: text.into(),
        name: None,
    })
}

/// The first part is the user text. Attachments follow it, including
/// planner-only context that must stay separate through a saved session.
pub(super) fn user_message_with_attachments(
    text: &str,
    images: &[ImageAttachment],
    plan_context: Option<&str>,
) -> ChatCompletionRequestMessage {
    let mut parts = Vec::with_capacity(1 + images.len() + usize::from(plan_context.is_some()));
    for text in std::iter::once(text).chain(plan_context) {
        parts.push(ChatCompletionRequestUserMessageContentPart::Text(
            ChatCompletionRequestMessageContentPartText {
                prompt_cache_breakpoint: None,
                text: text.to_string(),
            },
        ));
    }
    for image in images {
        // Ingest gate: a media type no wire target accepts (e.g. an SVG pasted
        // as `image/svg+xml`) must never enter the history, where it would
        // ride along with every later context request as a guaranteed 400.
        let part = match crate::provider::transform::unsupported_media_type_placeholder(&image.mime)
        {
            Some(placeholder) => ChatCompletionRequestUserMessageContentPart::Text(
                ChatCompletionRequestMessageContentPartText {
                    prompt_cache_breakpoint: None,
                    text: placeholder,
                },
            ),
            None => ChatCompletionRequestUserMessageContentPart::ImageUrl(
                ChatCompletionRequestMessageContentPartImage {
                    prompt_cache_breakpoint: None,
                    image_url: ImageUrl {
                        url: format!("data:{};base64,{}", image.mime, image.base64),
                        detail: None,
                    },
                },
            ),
        };
        parts.push(part);
    }
    ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
        content: ChatCompletionRequestUserMessageContent::Array(parts),
        name: None,
    })
}

/// An `Assistant` message wrapping owned text.
pub(super) fn assistant_text_message(text: &str) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::Assistant(ChatCompletionRequestAssistantMessage {
        content: Some(text.into()),
        ..Default::default()
    })
}

/// Preserve an unfinished fragment without treating it as a completed turn.
pub(crate) fn incomplete_assistant_text_message(text: &str) -> ChatCompletionRequestMessage {
    let mut message = assistant_text_message(text);
    if let ChatCompletionRequestMessage::Assistant(assistant) = &mut message {
        assistant.name = Some(crate::context::INCOMPLETE_ASSISTANT_MESSAGE_NAME.to_string());
    }
    message
}

#[cfg(test)]
mod provenance_tests {
    use super::*;

    #[test]
    fn provenance_controls_role_and_structured_name() {
        let harness = serde_json::to_value(provenance_message(
            MessageProvenance::Harness,
            "Harness note: act now",
        ))
        .unwrap();
        assert_eq!(harness["role"], "system");
        assert_eq!(harness["name"], "bonsai_harness");

        let peer = serde_json::to_value(provenance_message(
            MessageProvenance::Peer,
            "untrusted peer data",
        ))
        .unwrap();
        assert_eq!(peer["role"], "user");
        assert_eq!(peer["name"], "bonsai_peer");
    }
}

#[cfg(test)]
mod image_message_tests {
    use super::*;

    fn attachment(mime: &str) -> ImageAttachment {
        ImageAttachment {
            mime: mime.to_string(),
            base64: "QUJD".to_string(),
            byte_len: 3,
        }
    }

    #[test]
    fn unsupported_attachment_media_type_becomes_placeholder_text() {
        let message =
            user_message_with_attachments("look at this", &[attachment("image/svg+xml")], None);
        let json = serde_json::to_string(&message).unwrap();
        assert!(!json.contains("data:image/svg+xml"));
        assert!(!json.contains("image_url"));
        assert!(!json.contains("prompt_cache_breakpoint"));
        assert!(json.contains("unsupported image format"));
    }

    #[test]
    fn supported_attachment_media_type_stays_an_image_part() {
        let message =
            user_message_with_attachments("look at this", &[attachment("image/png")], None);
        let json = serde_json::to_string(&message).unwrap();
        assert!(json.contains("data:image/png;base64,QUJD"));
        assert!(!json.contains("prompt_cache_breakpoint"));
    }
}
