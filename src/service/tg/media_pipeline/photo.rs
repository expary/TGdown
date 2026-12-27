//! Image preparation for photo messages. Never flatten an animation or crop
//! a panorama just to fit the photo endpoint: keep its bytes as a document.
use super::{bounded_file_name, image_budget, media_io, pipeline_error, PreparedMedia};
use crate::common::error::Result;
use image::{
    AnimationDecoder, DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Rgb,
    RgbImage,
};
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
        item.file_name = with_extension(&item.file_name, ext);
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
