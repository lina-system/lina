use std::fs::File;
use std::io::{BufReader, Cursor};

use image::{DynamicImage, ImageFormat, ImageReader, Limits};

use super::MAX_AGENT_AVATAR_BYTES;

const MAX_THUMBNAIL_SIDE: u32 = 480;

pub(super) fn fit(file: File) -> Option<(&'static str, Vec<u8>)> {
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    let thumb = picture.thumbnail(
        picture.width().min(MAX_THUMBNAIL_SIDE),
        picture.height().min(MAX_THUMBNAIL_SIDE),
    );
    let (media, image) = match format {
        ImageFormat::Png => ("image/png", DynamicImage::ImageRgba8(thumb.into_rgba8())),
        ImageFormat::Jpeg => ("image/jpeg", DynamicImage::ImageRgb8(thumb.into_rgb8())),
        _ => return None,
    };
    let mut output = Cursor::new(Vec::new());
    image.write_to(&mut output, format).ok()?;
    let bytes = output.into_inner();
    (bytes.len() as u64 <= MAX_AGENT_AVATAR_BYTES).then_some((media, bytes))
}
