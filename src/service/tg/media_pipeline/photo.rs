//! Image preparation for photo messages. Never flatten an animation or crop
//! a panorama just to fit the photo endpoint: keep its bytes as a document.
use super::{bounded_file_name, image_budget, media_io, pipeline_error, PreparedMedia};
use crate::common::error::Result;
use image::{
    AnimationDecoder, DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader,
    RgbImage,
};
use std::{fs::File, io::BufReader, path::Path};

const MAX_PHOTO_SIZE: u64 = 10 * 1024 * 1024;

pub(super) fn with_extension(name: &str, extension: &str, template: bool) -> String {
    let path = Path::new(name);
    let matches = |name: &str| {
        Path::new(name).extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case(extension)
                || (extension == "jpg" && ext.eq_ignore_ascii_case("jpeg"))
        })
    };
    // A numeric suffix can be an episode number even if mime_guess knows it.
    let mut corrected = if matches(name) {
        name.to_owned()
    } else if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.bytes().all(|b| b.is_ascii_digit())
                || (!ext.eq_ignore_ascii_case("bin")
                    && mime_guess::from_path(path).first().is_none())
        })
    {
        format!("{name}.{extension}")
    } else {
        path.with_extension(extension)
            .to_string_lossy()
            .into_owned()
    };
    // A literal suffix after {original_filename} may duplicate the source
    // suffix, including after correction of a conflicting template suffix.
    if template {
        while let Some((base, _)) = corrected.rsplit_once('.') {
            if !matches(base) {
                break;
            }
            corrected.truncate(base.len());
        }
    }
    bounded_file_name(corrected)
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

// Insist on a complete raster before either converting it or sending the
// original. Reading metadata alone admits truncated files with a valid header.
#[derive(Default)]
pub(super) struct Inspection {
    pub extension: Option<&'static str>,
    pub animated: bool,
    pub transparent: bool,
    pub fits: bool,
}

fn verify_frames(frames: image::Frames<'_>) -> Result<()> {
    let mut any = false;
    for frame in frames {
        frame.map_err(|_| pipeline_error("图片动画帧解码失败，请检查文件完整性"))?;
        any = true;
    }
    if !any {
        return Err(pipeline_error("动图中没有可解码的帧"));
    }
    Ok(())
}

fn inspect(path: &Path) -> Result<Inspection> {
    let size = path.metadata()?.len();
    if size == 0 {
        return Err(pipeline_error("待发送的图片为空"));
    }
    let reader = || File::open(path).map(BufReader::new);
    let mut input = ImageReader::new(reader()?).with_guessed_format()?;
    let format = input.format();
    let extension = match format {
        Some(ImageFormat::Jpeg) => "jpg",
        Some(ImageFormat::Png) => "png",
        Some(ImageFormat::WebP) => "webp",
        Some(ImageFormat::Gif) => "gif",
        _ => return Ok(Inspection::default()),
    };
    let mut limits = image::Limits::default();
    if let Some(max) = image_budget() {
        limits.max_alloc = Some(max);
    }
    input.limits(limits.clone());
    let invalid = || pipeline_error(format!("{extension} 图片解码失败，请检查文件完整性"));
    match format {
        Some(ImageFormat::WebP) => super::integrity::check_webp(path)?,
        Some(ImageFormat::Jpeg) if !super::integrity::has_trailer(path, b"\xff\xd9")? => {
            return Err(invalid())
        }
        _ => (),
    }
    let decoder = input.into_decoder().map_err(|_| invalid())?;
    let (w, h) = decoder.dimensions();
    let animated = animated_type(path, format)?.is_some();
    let bytes = decoder
        .total_bytes()
        .max((u64::from(w) * u64::from(h)).saturating_mul(4));
    if limits
        .max_alloc
        .is_some_and(|max| bytes.saturating_mul(if animated { 3 } else { 1 }) > max)
    {
        return Err(pipeline_error("图片解码超过内存预算，已保留原件"));
    }
    drop(decoder);
    let mut info = Inspection {
        extension: Some(extension),
        animated,
        transparent: false,
        fits: fits(w, h, size),
    };
    if animated {
        match format {
            Some(ImageFormat::Gif) => {
                let mut decoder =
                    image::codecs::gif::GifDecoder::new(reader()?).map_err(|_| invalid())?;
                decoder.set_limits(limits).map_err(|_| invalid())?;
                verify_frames(decoder.into_frames())?;
            }
            Some(ImageFormat::Png) => {
                let decoder = image::codecs::png::PngDecoder::with_limits(reader()?, limits)
                    .map_err(|_| invalid())?;
                verify_frames(decoder.apng().map_err(|_| invalid())?.into_frames())?;
            }
            Some(ImageFormat::WebP) => {
                let decoder =
                    image::codecs::webp::WebPDecoder::new(reader()?).map_err(|_| invalid())?;
                verify_frames(decoder.into_frames())?;
            }
            _ => unreachable!(),
        }
    } else if format != Some(ImageFormat::Jpeg) {
        let mut input = ImageReader::new(reader()?).with_guessed_format()?;
        input.limits(limits);
        let pixels = input.decode().map_err(|_| invalid())?;
        info.transparent =
            pixels.color().has_alpha() && pixels.pixels().any(|(_, _, p)| p[3] != 255);
    }
    Ok(info)
}

pub(super) async fn inspect_image(path: &Path) -> Result<Inspection> {
    let input = path.to_owned();
    let info = media_io(move || inspect(&input)).await?;
    if info.extension == Some("jpg") {
        // JPEG decoders may conceal entropy errors even in strict mode.
        let mut cmd = super::ffmpeg(path);
        cmd.args([
            "-xerror",
            "-abort_on",
            "empty_output_stream",
            "-map",
            "0:V:0",
            "-frames:v",
            "1",
            "-f",
            "null",
            "-",
        ]);
        super::integrity::checked_ffmpeg(&mut cmd, "JPEG 解码校验").await?;
    }
    Ok(info)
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

pub(super) async fn classify(item: &mut PreparedMedia) -> Result<()> {
    let info = inspect_image(&item.processed_path).await?;
    if let Some(ext) = info.extension {
        item.file_name = with_extension(&item.file_name, ext, false);
    } else if matches!(
        super::attachment_mime(&item.file_name),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) {
        return Err(pipeline_error("图片头与文件格式不符，请检查文件完整性"));
    }
    if !info.fits || info.animated || info.transparent || info.extension == Some("webp") {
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
