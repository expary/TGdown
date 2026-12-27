//! Image preparation for photo messages. Never flatten an animation or crop
//! a panorama just to fit the photo endpoint: keep its bytes as a document.
use super::{bounded_file_name, image_budget, media_io, pipeline_error, PreparedMedia};
use crate::common::error::Result;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};
use std::{fs::File, io::BufReader, path::Path};

const MAX_PHOTO_SIZE: u64 = 10 * 1024 * 1024;

pub(super) fn with_extension(name: &str, extension: &str) -> String {
    let path = Path::new(name);
    if path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case(extension)
            || (extension == "jpg" && ext.eq_ignore_ascii_case("jpeg"))
    }) {
        return bounded_file_name(name.into());
    }
    // Templates may end in a date or episode number rather than a suffix.
    if path.extension().is_some_and(|ext| {
        !ext.eq_ignore_ascii_case("bin") && mime_guess::from_path(path).first().is_none()
    }) {
        return bounded_file_name(format!("{name}.{extension}"));
    }
    bounded_file_name(
        path.with_extension(extension)
            .to_string_lossy()
            .into_owned(),
    )
}

// Converting RGBA straight to RGB exposes invisible pixels. Composite onto
// white for JPEG; PNG/WebP conversions retain their alpha channel.
pub(super) fn opaque_rgb(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut data = rgba.into_raw();
    // Load all four channels before overwriting the three output bytes.
    // The destination never extends beyond the current source pixel, so a
    // single forward pass keeps the RGBA allocation without a second image.
    let pixels = width as usize * height as usize;
    for i in 0..pixels {
        let src = i * 4;
        let alpha = u32::from(data[src + 3]);
        let background = 255 * (255 - alpha) + 127;
        let blend = |v: u8| ((u32::from(v) * alpha + background) / 255) as u8;
        let rgb = [blend(data[src]), blend(data[src + 1]), blend(data[src + 2])];
        data[i * 3..i * 3 + 3].copy_from_slice(&rgb);
    }
    data.truncate(pixels * 3);
    RgbImage::from_raw(width, height, data).expect("three output bytes per pixel")
}

pub(super) fn fits(w: u32, h: u32, bytes: u64) -> bool {
    w > 0
        && h > 0
        && w.saturating_add(h) <= 10_000
        && w.max(h) <= w.min(h).saturating_mul(20)
        && (1..=MAX_PHOTO_SIZE).contains(&bytes)
}

fn inspect(path: &Path) -> Result<(Option<&'static str>, bool)> {
    let size = path.metadata()?.len();
    if size == 0 {
        return Err(pipeline_error("待发送的图片为空"));
    }
    let file = File::open(path)?;
    let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    let format = reader.format();
    let extension = match format {
        Some(ImageFormat::Jpeg) => "jpg",
        Some(ImageFormat::Png) => "png",
        Some(ImageFormat::WebP) => "webp",
        Some(ImageFormat::Gif) => "gif",
        _ => return Ok((None, false)),
    };
    if size > MAX_PHOTO_SIZE || format == Some(ImageFormat::Gif) {
        return Ok((Some(extension), false));
    }
    let mut limits = image::Limits::default();
    if let Some(max) = image_budget() {
        limits.max_alloc = Some(max);
    }
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|_| pipeline_error("读取图片尺寸失败，请检查图片是否完整"))?;
    let (w, h) = decoder.dimensions();
    if !fits(w, h, size) {
        return Ok((Some(extension), false));
    }
    let animated = animated_type(path, format)?.is_some();
    Ok((Some(extension), !animated))
}

// Detect animation before an optional static-image conversion or cover
// layout can discard all but its first frame. Keep GIFs intact as well.
fn animated_type(path: &Path, format: Option<ImageFormat>) -> Result<Option<&'static str>> {
    Ok(match format {
        Some(ImageFormat::Gif) => Some("gif"),
        Some(ImageFormat::Png) => {
            image::codecs::png::PngDecoder::new(BufReader::new(File::open(path)?))
                .and_then(|decoder| decoder.is_apng())
                .map_err(|_| pipeline_error("读取 PNG 帧信息失败"))?
                .then_some("png")
        }
        Some(ImageFormat::WebP) => {
            image::codecs::webp::WebPDecoder::new(BufReader::new(File::open(path)?))
                .map_err(|_| pipeline_error("读取 WebP 帧信息失败"))?
                .has_animation()
                .then_some("webp")
        }
        _ => None,
    })
}

pub(super) fn animation_type(path: &Path) -> Result<Option<&'static str>> {
    let format = ImageReader::open(path)?.with_guessed_format()?.format();
    animated_type(path, format)
}

pub(super) async fn animation(path: &Path) -> Result<Option<&'static str>> {
    let path = path.to_path_buf();
    media_io(move || animation_type(&path)).await
}

pub(super) async fn classify(item: &mut PreparedMedia) -> Result<()> {
    let path = item.processed_path.clone();
    let (ext, photo) = media_io(move || inspect(&path)).await?;
    if let Some(ext) = ext {
        item.file_name = with_extension(&item.file_name, ext);
    }
    if !photo {
        // Set this on the send copy only, before computing album boundaries.
        // The persisted attachment and its original file type stay intact.
        item.media_type = "file".to_string();
        tracing::info!("该图片不适合静态照片模式，保留原件并按文件发送");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Luma, LumaA, Rgb, Rgba};

    fn check(input: DynamicImage) {
        let rgba = input.to_rgba8();
        let result = opaque_rgb(input);
        assert_eq!(result.dimensions(), rgba.dimensions());
        for (source, destination) in rgba.pixels().zip(result.pixels()) {
            let a = u32::from(source[3]);
            for channel in 0..3 {
                let original = u32::from(source[channel]);
                assert_eq!(
                    destination[channel],
                    ((original * a + 255 * (255 - a) + 127) / 255) as u8
                );
            }
        }
    }

    #[test]
    fn rgba_to_jpeg_reuses_the_buffer_for_every_alpha_and_non_square_orientation() {
        let image = image::RgbaImage::from_fn(256, 3, |x, y| {
            Rgba([7 + x as u8 / 2, 129 + y as u8, 255 - x as u8, x as u8])
        });
        let mut input = DynamicImage::ImageRgba8(image);
        check(input.clone());
        input.apply_orientation(image::metadata::Orientation::Rotate90);
        check(input.clone());
        let ptr = input.as_bytes().as_ptr();
        let rgb = opaque_rgb(input);
        assert_eq!(ptr, rgb.as_ptr());
        assert_eq!(rgb.dimensions(), (3, 256));
        assert_eq!(rgb.as_raw().len(), 3 * 3 * 256);
    }

    #[test]
    fn jpeg_white_background_matches_all_integer_input_types() {
        check(DynamicImage::ImageLuma8(ImageBuffer::from_pixel(
            2,
            3,
            Luma([55]),
        )));
        check(DynamicImage::ImageLumaA8(ImageBuffer::from_fn(
            256,
            2,
            |x, _| LumaA([63, x as u8]),
        )));
        check(DynamicImage::ImageLuma16(ImageBuffer::from_pixel(
            5,
            2,
            Luma([22000]),
        )));
        check(DynamicImage::ImageLumaA16(ImageBuffer::from_pixel(
            4,
            2,
            LumaA([4100, 34400]),
        )));
        check(DynamicImage::ImageRgba16(ImageBuffer::from_pixel(
            9,
            3,
            Rgba([0, 65535, 12288, 32454]),
        )));
        check(DynamicImage::ImageRgb16(ImageBuffer::from_pixel(
            2,
            2,
            Rgb([0, 65535, 4001]),
        )));
        let rgb = image::RgbImage::from_pixel(3, 7, Rgb([1, 2, 3]));
        let ptr = rgb.as_ptr();
        let out = opaque_rgb(DynamicImage::ImageRgb8(rgb));
        assert_eq!(ptr, out.as_ptr());
    }
}
