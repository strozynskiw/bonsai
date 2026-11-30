//! Size gates for images that travel to a model as an image content part.
//!
//! Providers reject an image whose width or height exceeds their per-side pixel
//! limit — Anthropic answers `The image is too large to process: its width and
//! height must each be at most 8192 pixels` (its documented limit is 8000 px
//! per side) with a 400 that fails the whole turn. Because the image stays in
//! the persisted history, it then fails *every* later turn of that session,
//! which is unrecoverable from inside the session.
//!
//! Two gates keep that from happening:
//!
//! - **Ingest** ([`fit_for_wire`], [`fit_rgba_for_wire`]) downscales an
//!   oversized image before it is base64-encoded, so `read` on a huge
//!   screenshot or a large paste still reaches the model.
//! - **Wire-only** ([`oversized_image_note`], called from
//!   `provider::transform::sanitize_image_parts_for_wire`) replaces an image
//!   that is *already* persisted and oversized with a text note, so resuming
//!   such a session works again.

use anyhow::{Context, Result, bail};
use base64::Engine;

/// Largest edge, in pixels, an image may have once it is on the wire. Provider
/// limits are 8000 (Anthropic's documented value) to 8192 (the value its
/// rejection message quotes); 8000 satisfies both with no margin games.
pub(crate) const MAX_WIRE_IMAGE_EDGE: u32 = 8000;

/// Upper bound on encoded image bytes before base64, to avoid token/cost
/// blowup. Shared by the read tool and the clipboard paste path so both attach
/// images under one ceiling.
pub(crate) const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Ceiling on decoded pixels for an image we are willing to decode in order to
/// downscale it. A full-page browser screenshot is tens of megapixels; past a
/// point the RGBA buffer (4 bytes/pixel) is a memory hazard, so we refuse with
/// guidance instead of allocating.
const MAX_DECODE_PIXELS: u64 = 50_000_000;

/// How much of a `data:` payload the wire gate decodes when sniffing
/// dimensions. Every container carries its size in the first few dozen bytes;
/// the headroom exists only for JPEGs whose start-of-frame marker sits behind
/// an EXIF thumbnail or a large ICC profile.
const WIRE_SNIFF_BYTES: usize = 128 * 1024;

/// An image ready to be attached to a model message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FittedImage {
    /// Media type of [`bytes`](Self::bytes) — `image/png` when re-encoded.
    pub mime_type: String,
    /// Encoded image bytes, within [`MAX_WIRE_IMAGE_EDGE`] and
    /// [`MAX_IMAGE_BYTES`].
    pub bytes: Vec<u8>,
    /// Original dimensions when the image had to be downscaled to fit.
    pub downscaled_from: Option<(u32, u32)>,
}

impl FittedImage {
    /// Width/height after fitting, read from the encoded header. Used by tests
    /// and diagnostics; the read tool reports them in its description instead.
    #[cfg(test)]
    pub(crate) fn dimensions(&self) -> Option<(u32, u32)> {
        dimensions(&self.bytes)
    }
}

/// True when the dimensions are accepted by every wire target.
pub(crate) fn fits_wire_limits(width: u32, height: u32) -> bool {
    width <= MAX_WIRE_IMAGE_EDGE && height <= MAX_WIRE_IMAGE_EDGE
}

/// Width and height from the encoded header alone — no pixel buffer is
/// allocated, and a truncated prefix of the file is enough (the wire gate
/// sniffs a bounded prefix rather than the whole payload).
///
/// Covers exactly the four media types every wire target accepts; anything
/// else returns `None` and is passed through untouched.
pub(crate) fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return png_dimensions(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return gif_dimensions(bytes);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return webp_dimensions(bytes);
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return jpeg_dimensions(bytes);
    }
    None
}

/// PNG: signature (8 bytes), then the `IHDR` chunk carries width and height as
/// big-endian `u32`s at offsets 16 and 20.
fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be_u32(bytes, 16)?, be_u32(bytes, 20)?))
}

/// GIF: the logical screen descriptor holds width and height as little-endian
/// `u16`s at offsets 6 and 8.
fn gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    Some((u32::from(le_u16(bytes, 6)?), u32::from(le_u16(bytes, 8)?)))
}

/// WebP: the RIFF chunk at offset 12 says which of the three layouts follows.
fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    match bytes.get(12..16)? {
        // Lossy: a 3-byte frame tag, the `0x9d 0x01 0x2a` start code, then the
        // 14-bit dimensions.
        b"VP8 " => {
            if bytes.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width = u32::from(le_u16(bytes, 26)? & 0x3FFF);
            let height = u32::from(le_u16(bytes, 28)? & 0x3FFF);
            Some((width, height))
        }
        // Lossless: `0x2f` signature, then 14 bits of (width - 1) followed by
        // 14 bits of (height - 1).
        b"VP8L" => {
            if *bytes.get(20)? != 0x2F {
                return None;
            }
            let bits = le_u32(bytes, 21)?;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        // Extended: 24-bit (canvas size - 1) on each axis after the header.
        b"VP8X" => Some((le_u24(bytes, 24)? + 1, le_u24(bytes, 27)? + 1)),
        _ => None,
    }
}

/// JPEG: walk the marker chain from the `SOI` to the first start-of-frame
/// segment, which carries precision (1 byte), height (2) and width (2).
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut index = 2;
    while index + 9 <= bytes.len() {
        if bytes[index] != 0xFF {
            return None;
        }
        let marker = bytes[index + 1];
        // Fill bytes (0xFF runs) and standalone markers carry no length.
        if marker == 0xFF {
            index += 1;
            continue;
        }
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            index += 2;
            continue;
        }
        let length = usize::from(u16::from_be_bytes(
            bytes.get(index + 2..index + 4)?.try_into().ok()?,
        ));
        if length < 2 {
            return None;
        }
        // SOF0..SOF15 minus DHT (C4), JPG (C8) and DAC (CC).
        let is_start_of_frame =
            (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_start_of_frame {
            let height = u16::from_be_bytes(bytes.get(index + 5..index + 7)?.try_into().ok()?);
            let width = u16::from_be_bytes(bytes.get(index + 7..index + 9)?.try_into().ok()?);
            return Some((u32::from(width), u32::from(height)));
        }
        // Reaching the scan data without a frame header means the prefix does
        // not cover it.
        if marker == 0xDA {
            return None;
        }
        index += 2 + length;
    }
    None
}

fn be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn le_u24(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 3)?;
    Some(u32::from(slice[0]) | u32::from(slice[1]) << 8 | u32::from(slice[2]) << 16)
}

/// Prepare encoded image bytes for the wire: unchanged when they already fit,
/// otherwise decoded, downscaled to [`MAX_WIRE_IMAGE_EDGE`], re-encoded as PNG
/// and shrunk by half until the result is under [`MAX_IMAGE_BYTES`]. An image
/// under the edge but over the byte ceiling is only re-encoded and, if needed,
/// halved — never enlarged.
///
/// Bytes we cannot parse are passed through untouched — the provider's own
/// validation stays authoritative for anything unmeasurable, and inventing a
/// failure here would break formats that merely lack a header parser.
pub(crate) fn fit_for_wire(mime_type: &str, bytes: &[u8]) -> Result<FittedImage> {
    let unchanged = FittedImage {
        mime_type: mime_type.to_string(),
        bytes: bytes.to_vec(),
        downscaled_from: None,
    };
    let Some((width, height)) = dimensions(bytes) else {
        return Ok(unchanged);
    };
    let over_edge = !fits_wire_limits(width, height);
    let over_bytes = bytes.len() > MAX_IMAGE_BYTES;
    if !over_edge && !over_bytes {
        return Ok(unchanged);
    }

    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_DECODE_PIXELS {
        bail!(
            "image is {width}x{height} ({pixels} pixels), too large to downscale (limit {MAX_DECODE_PIXELS} pixels); read a smaller crop"
        );
    }

    let original = (width, height);
    let decoded =
        image::load_from_memory(bytes).context("failed to decode image for downscaling")?;
    let source = decoded.to_rgba8();
    // Only ever shrink: an image that fits the edge but not the byte ceiling is
    // re-encoded at its own size (scaling it up to the edge would add bytes, not
    // remove them).
    let (fitted_width, fitted_height) =
        proportional_fit(source.width() as usize, source.height() as usize);
    let scaled = image::imageops::resize(
        &source,
        fitted_width,
        fitted_height,
        image::imageops::FilterType::Triangle,
    );
    let (mut width, mut height) = (scaled.width() as usize, scaled.height() as usize);
    let mut pixels_rgba = scaled.into_raw();

    // The re-encode can still exceed the byte ceiling (a noisy page-sized PNG
    // is large even at 8000 px), so halve until it fits or nothing is left.
    loop {
        let png = png_bytes(width, height, &pixels_rgba)?;
        if png.len() <= MAX_IMAGE_BYTES || (width <= 1 && height <= 1) {
            return Ok(FittedImage {
                mime_type: "image/png".to_string(),
                bytes: png,
                downscaled_from: Some(original),
            });
        }
        let (next_width, next_height, next) = downscale_half(width, height, &pixels_rgba);
        width = next_width;
        height = next_height;
        pixels_rgba = next;
    }
}

/// Downscale raw RGBA8 to fit [`MAX_WIRE_IMAGE_EDGE`], preserving aspect ratio.
/// `None` when the image already fits (or the buffer is malformed), so callers
/// can skip the copy in the common case.
pub(crate) fn fit_rgba_for_wire(
    width: usize,
    height: usize,
    rgba: &[u8],
) -> Option<(usize, usize, Vec<u8>)> {
    let fits = width <= MAX_WIRE_IMAGE_EDGE as usize && height <= MAX_WIRE_IMAGE_EDGE as usize;
    if fits || rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    let source = image::RgbaImage::from_raw(width as u32, height as u32, rgba.to_vec())?;
    let (fitted_width, fitted_height) = proportional_fit(width, height);
    let scaled = image::imageops::resize(
        &source,
        fitted_width,
        fitted_height,
        image::imageops::FilterType::Triangle,
    );
    Some((
        scaled.width() as usize,
        scaled.height() as usize,
        scaled.into_raw(),
    ))
}

/// Scale `width`x`height` down so the long edge is at most
/// [`MAX_WIRE_IMAGE_EDGE`], keeping the aspect ratio (a wide banner shrinks on
/// both axes, so it does not come out vertically squashed).
fn proportional_fit(width: usize, height: usize) -> (u32, u32) {
    let longest = width.max(height).max(1);
    let edge = MAX_WIRE_IMAGE_EDGE as usize;
    if longest <= edge {
        return (width.max(1) as u32, height.max(1) as u32);
    }
    let scaled = |axis: usize| {
        // Round to nearest so a short axis keeps its height instead of losing a
        // pixel to truncation (`6 * 8000 / 8200` stays 6, not 5).
        let fitted = (axis.saturating_mul(edge) + longest / 2) / longest;
        fitted.clamp(1, edge) as u32
    };
    (scaled(width), scaled(height))
}

/// Encode raw RGBA8 as PNG, fast compression (these are one-shot ingests, not
/// archival output).
pub(crate) fn png_bytes(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut buffer, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .context("failed to write PNG header")?;
        writer
            .write_image_data(rgba)
            .context("failed to encode image as PNG")?;
    }
    Ok(buffer)
}

/// Average each 2x2 block into one output pixel. Odd dimensions leave a
/// partial edge block, which is averaged over however many source pixels it
/// covers, so no bytes are read out of bounds.
pub(crate) fn downscale_half(width: usize, height: usize, rgba: &[u8]) -> (usize, usize, Vec<u8>) {
    let new_width = (width / 2).max(1);
    let new_height = (height / 2).max(1);
    let mut out = vec![0u8; new_width * new_height * 4];

    for y in 0..new_height {
        for x in 0..new_width {
            for channel in 0..4 {
                let mut sum = 0u32;
                let mut count = 0u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let src_x = x * 2 + dx;
                        let src_y = y * 2 + dy;
                        if src_x < width && src_y < height {
                            sum += u32::from(rgba[(src_y * width + src_x) * 4 + channel]);
                            count += 1;
                        }
                    }
                }
                out[(y * new_width + x) * 4 + channel] = (sum / count.max(1)) as u8;
            }
        }
    }

    (new_width, new_height, out)
}

/// The text that replaces an oversized `data:` image on the wire, or `None`
/// when the image fits, is unparseable, or is not a `data:` URI (a remote
/// http(s) URL is fetched and validated by the provider itself).
///
/// Deterministic for a given image, so prompt-cache prefixes stay byte-stable.
pub(crate) fn oversized_image_note(url: &str) -> Option<String> {
    let (width, height) = data_uri_dimensions(url)?;
    if fits_wire_limits(width, height) {
        return None;
    }
    Some(format!(
        "[image omitted: {width}x{height} exceeds the {MAX_WIRE_IMAGE_EDGE} px per-side limit providers accept; read the file again to get a downscaled copy]"
    ))
}

/// Dimensions of a `data:` image URI, sniffed from a bounded prefix of the
/// base64 payload.
fn data_uri_dimensions(url: &str) -> Option<(u32, u32)> {
    let (_, payload) = url.split_once(";base64,")?;
    let bytes = decode_prefix(payload, WIRE_SNIFF_BYTES)?;
    dimensions(&bytes)
}

/// Decode at most `max_bytes` of a base64 payload. Truncation is aligned to a
/// 4-character quantum and stops at the first padding, so a prefix of a valid
/// payload decodes on its own.
fn decode_prefix(payload: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let payload = payload.as_bytes();
    let enough_chars = max_bytes / 3 * 4 + 4;
    let take = payload.len().min(enough_chars);
    let end = payload[..take]
        .iter()
        .position(|byte| *byte == b'=')
        .unwrap_or(take);
    let end = end - (end % 4);
    if end == 0 {
        return None;
    }
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(&payload[..end])
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `width`x`height` opaque image encoded as PNG.
    fn encoded_png(width: u32, height: u32) -> Vec<u8> {
        let rgba: Vec<u8> = (0..(width as usize * height as usize * 4))
            .map(|index| (index * 7 % 251) as u8)
            .collect();
        png_bytes(width as usize, height as usize, &rgba).expect("PNG encode should succeed")
    }

    fn data_uri(mime: &str, bytes: &[u8]) -> String {
        format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    }

    #[test]
    fn dimensions_read_from_header_only() {
        assert_eq!(dimensions(&encoded_png(37, 11)), Some((37, 11)));
        assert_eq!(dimensions(b"not an image"), None);
    }

    /// Deterministic RGBA pixels, so an encoder's output is a real image with a
    /// real header and the sniffed size can be checked against the source.
    fn rgba_image(width: u32, height: u32) -> image::RgbaImage {
        image::RgbaImage::from_raw(
            width,
            height,
            (0..(width as usize * height as usize * 4))
                .map(|index| (index * 11 % 251) as u8)
                .collect(),
        )
        .expect("buffer matches dimensions")
    }

    #[test]
    fn dimensions_sniffed_for_jpeg_and_gif() {
        // A swapped width/height in the sniffers would silently let an
        // oversized image through to the provider, so the source is
        // deliberately non-square.
        let (width, height) = (37, 21);
        let source = rgba_image(width, height);

        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::DynamicImage::ImageRgba8(source.clone()))
            .expect("JPEG encode");
        assert_eq!(dimensions(&jpeg), Some((width, height)));

        let mut gif = Vec::new();
        image::codecs::gif::GifEncoder::new(&mut gif)
            .encode(
                source.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .expect("GIF encode");
        assert_eq!(dimensions(&gif), Some((width, height)));
    }

    #[test]
    fn dimensions_sniffed_for_webp() {
        use image::ImageEncoder;

        let (width, height) = (23, 9);
        let source = rgba_image(width, height);
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .write_image(
                source.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .expect("WebP encode");
        assert_eq!(dimensions(&webp), Some((width, height)));
    }

    #[test]
    fn image_within_limits_passes_through_untouched() {
        let bytes = encoded_png(64, 32);
        let fitted = fit_for_wire("image/png", &bytes).expect("fit should succeed");
        assert_eq!(fitted.bytes, bytes);
        assert_eq!(fitted.mime_type, "image/png");
        assert_eq!(fitted.downscaled_from, None);
    }

    #[test]
    fn oversized_image_is_downscaled_to_the_wire_edge() {
        // Two pixels past the edge on the long axis keeps the decode cheap
        // while still crossing the limit.
        let width = MAX_WIRE_IMAGE_EDGE + 2;
        let bytes = encoded_png(width, 8);
        let fitted = fit_for_wire("image/png", &bytes).expect("fit should succeed");
        assert_eq!(fitted.downscaled_from, Some((width, 8)));
        assert_eq!(fitted.mime_type, "image/png");
        let (fitted_width, fitted_height) = fitted.dimensions().expect("dimensions");
        assert!(fitted_width <= MAX_WIRE_IMAGE_EDGE, "{fitted_width}");
        assert!(fitted_height <= MAX_WIRE_IMAGE_EDGE, "{fitted_height}");
        // Aspect ratio is preserved by a proportional fit.
        assert!(fitted_width > fitted_height, "wide image stays wide");
    }

    #[test]
    fn oversized_bytes_are_shrunk_under_the_ceiling_without_enlarging() {
        // Noise defeats PNG compression, so a modest pixel count still produces
        // a multi-megabyte file: the case where the byte ceiling, not the pixel
        // edge, drives the downscale.
        let (width, height) = (1400u32, 1400u32);
        // xorshift64 noise: high entropy, so the PNG is as large as its raw
        // pixels and cannot slip under the ceiling by compressing well.
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let rgba: Vec<u8> = (0..(width as usize * height as usize * 4))
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 33) as u8
            })
            .collect();
        let png = png_bytes(width as usize, height as usize, &rgba).expect("png encode");
        assert!(
            png.len() > MAX_IMAGE_BYTES,
            "noise PNG should exceed the ceiling: {} bytes",
            png.len()
        );

        let fitted = fit_for_wire("image/png", &png).expect("fit should succeed");

        assert!(fitted.bytes.len() <= MAX_IMAGE_BYTES);
        assert_eq!(fitted.downscaled_from, Some((width, height)));
        // Never enlarged past the source, and box-halving keeps it square.
        let (fitted_width, fitted_height) = fitted.dimensions().expect("dimensions");
        assert_eq!(
            fitted_width, fitted_height,
            "{fitted_width}x{fitted_height}"
        );
        assert!(fitted_width <= width);
    }

    #[test]
    fn unparseable_bytes_pass_through() {
        let fitted = fit_for_wire("image/jpeg", b"definitely not a jpeg").expect("passthrough");
        assert_eq!(fitted.bytes, b"definitely not a jpeg");
        assert_eq!(fitted.downscaled_from, None);
    }

    #[test]
    fn rgba_beyond_the_edge_is_scaled_proportionally() {
        let width = MAX_WIRE_IMAGE_EDGE as usize + 100;
        let rgba = vec![9u8; width * 4 * 4];
        let (new_width, new_height, out) =
            fit_rgba_for_wire(width, 4, &rgba).expect("oversized buffer should be scaled");
        assert!(new_width <= MAX_WIRE_IMAGE_EDGE as usize);
        assert_eq!(new_height, 4);
        assert_eq!(out.len(), new_width * new_height * 4);
    }

    #[test]
    fn rgba_within_the_edge_is_left_alone() {
        let rgba = vec![1u8; 16];
        assert_eq!(fit_rgba_for_wire(2, 2, &rgba), None);
    }

    #[test]
    fn wire_note_flags_oversized_persisted_images() {
        let oversized = data_uri("image/png", &encoded_png(MAX_WIRE_IMAGE_EDGE + 1, 4));
        let note = oversized_image_note(&oversized).expect("oversized image should be flagged");
        assert!(note.contains("image omitted"), "{note}");
        assert!(
            note.contains(&format!("{}x4", MAX_WIRE_IMAGE_EDGE + 1)),
            "{note}"
        );

        let fits = data_uri("image/png", &encoded_png(16, 16));
        assert_eq!(oversized_image_note(&fits), None);
        assert_eq!(oversized_image_note("https://example.com/a.png"), None);
        assert_eq!(oversized_image_note("data:image/png;base64,AAAA"), None);
    }

    #[test]
    fn prefix_decode_reads_a_truncated_payload() {
        let bytes = encoded_png(12, 5);
        let payload = base64::engine::general_purpose::STANDARD.encode(&bytes);
        // A prefix shorter than the file still carries the PNG header.
        let decoded = decode_prefix(&payload, 32).expect("prefix should decode");
        assert!(decoded.len() < bytes.len());
        assert_eq!(dimensions(&decoded), Some((12, 5)));
    }
}
