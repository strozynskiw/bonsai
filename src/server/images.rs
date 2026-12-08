//! Bounded user images. This module never opens workspace paths or remote URLs.
use std::io::Cursor;

use base64::Engine as _;
use image::{DynamicImage, ImageDecoder, ImageFormat};
use serde::Deserialize;

use crate::protocol::ImageReference;
use crate::storage::SessionImage;

pub(crate) const MAX_IMAGES: usize = 4;
pub(crate) const MAX_IMAGE_BYTES: usize = crate::image_input::MAX_IMAGE_BYTES;
pub(crate) const MAX_MESSAGE_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub(crate) const MAX_QUEUED_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub(crate) const MESSAGE_BODY_LIMIT: usize = 15 * 1024 * 1024;
const MAX_PIXELS: u64 = 16_777_216;
const THUMBNAIL_EDGE: u32 = 240;

/// Inline message input; derived lengths and dimensions are never client claims.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageUpload {
    pub(crate) name: String,
    pub(crate) mime_type: String,
    pub(crate) data_base64: String,
}

/// Stable errors that the HTTP boundary can expose without decoder diagnostics.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ImageError {
    #[error("Attach up to four images")]
    Count,
    #[error("Images exceed the attachment size limit")]
    Size,
    #[error("Use a static PNG, JPEG or WebP image")]
    Format,
    #[error("The image could not be decoded")]
    Invalid,
    #[error("Use an image within 8000 pixels per side and 16 megapixels")]
    Dimensions,
    #[error("The image name is invalid")]
    Name,
}

/// Validate actual bytes and produce thumbnails on a blocking worker.
///
/// # Errors
/// Rejects unsupported, invalid, oversized or animated images and invalid names.
pub(crate) fn prepare(uploads: Vec<ImageUpload>) -> Result<Vec<SessionImage>, ImageError> {
    if uploads.len() > MAX_IMAGES {
        return Err(ImageError::Count);
    }
    let mut total = 0usize;
    let mut prepared = Vec::with_capacity(uploads.len());
    for upload in uploads {
        if upload.name.is_empty()
            || upload.name.chars().count() > 128
            || upload.name.chars().any(char::is_control)
        {
            return Err(ImageError::Name);
        }
        if upload.data_base64.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
            return Err(ImageError::Size);
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&upload.data_base64)
            .map_err(|_| ImageError::Invalid)?;
        total = total.checked_add(bytes.len()).ok_or(ImageError::Size)?;
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES || total > MAX_MESSAGE_IMAGE_BYTES {
            return Err(ImageError::Size);
        }
        let format = match upload.mime_type.as_str() {
            "image/png" => ImageFormat::Png,
            "image/jpeg" => ImageFormat::Jpeg,
            "image/webp" => ImageFormat::WebP,
            _ => return Err(ImageError::Format),
        };
        if image::guess_format(&bytes).map_err(|_| ImageError::Invalid)? != format {
            return Err(ImageError::Format);
        }
        let decoded = decode_static(&bytes, format)?;
        let thumbnail = decoded.thumbnail(THUMBNAIL_EDGE, THUMBNAIL_EDGE).to_rgba8();
        let thumbnail_png = crate::image_input::png_bytes(
            thumbnail.width() as usize,
            thumbnail.height() as usize,
            thumbnail.as_raw(),
        )
        .map_err(|_| ImageError::Invalid)?;
        let reference = ImageReference {
            id: blake3::hash(&bytes).to_hex().to_string(),
            name: upload.name,
            mime_type: upload.mime_type,
            byte_len: bytes.len(),
            width: decoded.width(),
            height: decoded.height(),
        };
        prepared.push(SessionImage {
            reference,
            bytes,
            thumbnail_png,
        });
    }
    Ok(prepared)
}

fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(crate::image_input::MAX_WIRE_IMAGE_EDGE);
    limits.max_image_height = Some(crate::image_input::MAX_WIRE_IMAGE_EDGE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits
}

fn decode_static(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage, ImageError> {
    match format {
        ImageFormat::Png => {
            let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits())
                .map_err(|_| ImageError::Invalid)?;
            if decoder.is_apng().map_err(|_| ImageError::Invalid)? {
                return Err(ImageError::Format);
            }
            decode(decoder)
        }
        ImageFormat::Jpeg => decode(
            image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes))
                .map_err(|_| ImageError::Invalid)?,
        ),
        ImageFormat::WebP => {
            let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
                .map_err(|_| ImageError::Invalid)?;
            if decoder.has_animation() {
                return Err(ImageError::Format);
            }
            decode(decoder)
        }
        _ => Err(ImageError::Format),
    }
}

fn decode(mut decoder: impl ImageDecoder) -> Result<DynamicImage, ImageError> {
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || u64::from(width) * u64::from(height) > MAX_PIXELS
        || !crate::image_input::fits_wire_limits(width, height)
    {
        return Err(ImageError::Dimensions);
    }
    decoder
        .set_limits(limits())
        .map_err(|_| ImageError::Dimensions)?;
    let orientation = decoder.orientation().map_err(|_| ImageError::Invalid)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| ImageError::Invalid)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// Translate validated user content into the shared engine's image parts.
pub(crate) fn user_input(text: &str, images: &[SessionImage]) -> crate::agent::UserInput {
    let mut input = crate::agent::UserInput::from_text(text);
    input.images = images
        .iter()
        .map(|image| crate::agent::ImageAttachment {
            mime: image.reference.mime_type.clone(),
            base64: base64::engine::general_purpose::STANDARD.encode(&image.bytes),
            byte_len: image.bytes.len(),
        })
        .collect();
    input
}

/// Images require the same catalog/provider capability as the terminal surface.
#[derive(Debug, thiserror::Error)]
#[error(
    "The selected model does not support images. Choose a vision model or remove the attachments."
)]
pub(crate) struct UnsupportedModel;

/// Bound the image payloads waiting for the engine's next safe delivery point.
#[derive(Debug, thiserror::Error)]
#[error(
    "Queued images exceed 20 MB. Wait for the earlier images to be delivered or remove an attachment."
)]
pub(crate) struct QueueFull;

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn png_upload() -> ImageUpload {
        upload(
            "image/png",
            &crate::image_input::png_bytes(32, 16, &[180; 32 * 16 * 4]).unwrap(),
        )
    }

    fn upload(mime: &str, bytes: &[u8]) -> ImageUpload {
        ImageUpload {
            name: "screenshot.png".into(),
            mime_type: mime.into(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn validated_bytes_and_thumbnails_reach_shared_user_input() {
        let images = prepare(vec![png_upload()]).unwrap();
        let image = &images[0];
        assert_eq!((image.reference.width, image.reference.height), (32, 16));
        assert_eq!(
            image.reference.id,
            blake3::hash(&image.bytes).to_hex().as_str()
        );
        assert_eq!(image.reference.byte_len, image.bytes.len());
        let thumbnail = image::load_from_memory(&image.thumbnail_png).unwrap();
        assert!(thumbnail.width() <= 240 && thumbnail.height() <= 240);
        let input = user_input("", &images);
        assert!(
            input.text.is_empty(),
            "image-only input invents no instructions"
        );
        assert_eq!(input.images[0].mime, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&input.images[0].base64)
                .unwrap(),
            image.bytes
        );
    }

    #[test]
    fn rejects_mismatched_mime_corrupt_data_animation_and_excessive_dimensions() {
        let png = png_upload();
        assert!(matches!(
            prepare(vec![ImageUpload {
                mime_type: "image/jpeg".into(),
                ..png
            }]),
            Err(ImageError::Format)
        ));
        assert!(matches!(
            prepare(vec![upload("image/png", b"not an image")]),
            Err(ImageError::Invalid)
        ));
        assert!(matches!(
            prepare(vec![upload("image/svg+xml", b"<svg/>")]),
            Err(ImageError::Format)
        ));
        let mut animated = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut animated, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_animated(1, 0).unwrap();
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[0, 0, 0, 255])
                .unwrap();
        }
        assert!(matches!(
            prepare(vec![upload("image/png", &animated)]),
            Err(ImageError::Format)
        ));
        let wide = crate::image_input::png_bytes(8001, 1, &vec![0; 8001 * 4]).unwrap();
        assert!(prepare(vec![upload("image/png", &wide)]).is_err());
        let megapixels =
            crate::image_input::png_bytes(4097, 4096, &vec![0; 4097 * 4096 * 4]).unwrap();
        assert!(matches!(
            prepare(vec![upload("image/png", &megapixels)]),
            Err(ImageError::Dimensions)
        ));
    }

    #[test]
    fn rejects_count_size_and_names_before_admission() {
        assert!(matches!(
            prepare((0..5).map(|_| png_upload()).collect()),
            Err(ImageError::Count)
        ));
        assert!(matches!(
            prepare(vec![upload("image/png", &vec![0; MAX_IMAGE_BYTES + 1])]),
            Err(ImageError::Size)
        ));
        let mut padded = base64::engine::general_purpose::STANDARD
            .decode(png_upload().data_base64)
            .unwrap();
        padded.resize(4 * 1024 * 1024, 0);
        assert!(matches!(
            prepare((0..3).map(|_| upload("image/png", &padded)).collect()),
            Err(ImageError::Size)
        ));
        let mut invalid_name = png_upload();
        invalid_name.name = "line\nname.png".into();
        assert!(matches!(prepare(vec![invalid_name]), Err(ImageError::Name)));
    }

    #[test]
    fn jpeg_and_webp_are_supported_without_changing_original_bytes() {
        use image::ImageEncoder as _;
        let source = image::RgbaImage::from_raw(8, 4, vec![120; 8 * 4 * 4]).unwrap();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&DynamicImage::ImageRgba8(source.clone()))
            .unwrap();
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .write_image(source.as_raw(), 8, 4, image::ExtendedColorType::Rgba8)
            .unwrap();
        for (mime, bytes) in [("image/jpeg", jpeg), ("image/webp", webp)] {
            let images = prepare(vec![upload(mime, &bytes)]).unwrap();
            assert_eq!(images[0].bytes, bytes);
            assert_eq!(images[0].reference.mime_type, mime);
        }
    }
}
