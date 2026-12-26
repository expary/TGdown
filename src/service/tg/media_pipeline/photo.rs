//! Image preparation for photo messages. Never flatten an animation or crop
//! a panorama just to fit the photo endpoint: keep its bytes as a document.
use super::{bounded_file_name, image_budget, media_io, pipeline_error, PreparedMedia};
use crate::common::error::Result;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Rgb, RgbImage};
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
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let blend =
            |v: u8| ((u32::from(v) * u32::from(a) + 255 * (255 - u32::from(a)) + 127) / 255) as u8;
        Rgb([blend(r), blend(g), blend(b)])
    })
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
