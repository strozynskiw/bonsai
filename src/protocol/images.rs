//! Durable references to user-provided images; bytes stay out of chat streams.
use serde::{Deserialize, Serialize};

/// A session-owned image. The id identifies encoded bytes, never a filesystem path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageReference {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub byte_len: usize,
    pub width: u32,
    pub height: u32,
}

/// Plain-text representation for surfaces that cannot display thumbnails.
pub(crate) fn image_message_text(text: &str, images: &[ImageReference]) -> String {
    let mut result = text.to_owned();
    for image in images {
        if !result.is_empty() {
            result.push('\n');
        }
        use std::fmt::Write as _;
        let _ = write!(
            result,
            "[Image: {} ({}×{})]",
            image.name, image.width, image.height
        );
    }
    result
}
