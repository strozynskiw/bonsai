//! Clipboard runtime actions.

use super::*;
use crate::tui::event::InputAction;

/// Read the system clipboard and paste it into the composer: an image (encoded
/// and gated on the active model's vision capability) when present, otherwise
/// the clipboard text. Surfaced errors and the no-vision refusal go to the meta
/// line rather than silently dropping the paste. Shared by the Ctrl+V key path
/// and the empty-bracketed-paste fallback in the event loop.
pub(in crate::tui) fn paste_from_clipboard(
    app: &mut AppState,
    registry: &ProviderRegistry,
    catalog: Option<&ModelCatalog>,
) {
    use crate::tui::app::CopyNoticeKind;

    match app.clipboard().get_image() {
        Ok(Some(image)) => {
            if !crate::model_resolution::model_supports_vision(
                registry,
                catalog,
                &app.provider,
                &app.model,
            ) {
                app.set_copy_notice(
                    format!(
                        "{} can't see images — image paste ignored.",
                        crate::tui::pickers::short_model_label(&app.model)
                    ),
                    CopyNoticeKind::Error,
                );
                return;
            }
            match crate::tui::image_paste::encode_clipboard_image(
                &image,
                crate::tui::image_paste::MAX_ENCODED_IMAGE_BYTES,
            ) {
                Ok(encoded) => app.reduce(AppAction::Input(InputAction::PasteImage {
                    base64: encoded.base64,
                    byte_len: encoded.byte_len,
                    width: encoded.width,
                    height: encoded.height,
                })),
                Err(err) => app.set_copy_notice(err.to_string(), CopyNoticeKind::Error),
            }
        }
        // No image on the clipboard: fall back to text so Ctrl+V is a universal
        // paste in terminals that route it here instead of to bracketed paste.
        Ok(None) => match app.clipboard().get_text() {
            Ok(Some(text)) if !text.is_empty() => {
                app.reduce(AppAction::Input(InputAction::PasteText(text)))
            }
            Ok(_) => {}
            Err(err) => app.set_copy_notice(err.to_string(), CopyNoticeKind::Error),
        },
        Err(err) => app.set_copy_notice(err.to_string(), CopyNoticeKind::Error),
    }
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Input(InputAction::PasteFromClipboard) => {
            paste_from_clipboard(app, &deps.registry, Some(deps.model_catalog.as_ref()));
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
