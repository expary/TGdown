//! Describe the *displayed* video once for both Telegram APIs. The source
//! pixels and container are never rewritten as a side effect of sending.
use super::{
    decode_image, ffmpeg_seek, ffprobe, image_budget, media_io, photo, pipeline_error, resize_image,
};
use crate::common::error::Result;
use image::{imageops, DynamicImage, Rgb, RgbImage};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

const COVER_EDGE: u32 = 1280;
const THUMB_EDGE: u32 = 320;
const THUMB_BYTES: usize = 200_000;
const MAX_DIMENSION: u32 = 65_535;
const PROBE_FIELDS: &str = concat!(
    "stream=index,codec_type,codec_name,pix_fmt,width,height,",
    "sample_aspect_ratio,display_aspect_ratio,duration:",
    "stream_disposition=attached_pic,timed_thumbnails,still_image:",
    "stream_tags=rotate:stream_side_data=rotation:",
    "format=duration,format_name:format_tags=major_brand"
);

#[derive(Clone, Debug)]
pub(crate) struct Video {
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
    pub silent: bool,
    pub mime: &'static str,
    pub extension: &'static str,
    pub streaming: bool,
    // A strict requirement for a fresh x264 encode, not a playback test.
    h264_mp4: bool,
    /// Audio stream ordinals, not container stream indices.
    pub(super) audio_to_aac: Vec<usize>,
    pub(super) preserve_as_file: bool,
    audio_tracks: usize,
    subtitles: usize,
    pub codec: Option<&'static str>,
    stream: u32,
    artwork: Option<Artwork>,
}

#[derive(Clone, Debug)]
struct Artwork {
    index: u32,
    width: u32,
    height: u32,
}

pub(crate) struct Posters {
    pub thumbnail: Vec<u8>,
    pub cover: Vec<u8>,
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn ratio(value: &Value) -> Option<f64> {
    let (a, b) = value.as_str()?.split_once(':')?;
    let a = a.parse::<u32>().ok()?;
    let b = b.parse::<u32>().ok()?;
    (a > 0 && b > 0).then(|| f64::from(a) / f64::from(b))
}

fn display_size(stream: &Value) -> Result<(u32, u32)> {
    let dimension = |name: &str| {
        stream[name]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| (1..=MAX_DIMENSION).contains(v))
            .ok_or_else(|| pipeline_error("视频宽高无效"))
    };
    let (width, height) = (dimension("width")?, dimension("height")?);
    // ffprobe reports SAR/DAR in coded coordinates. Apply it exactly once,
    // before the display matrix. JPEG and Telegram both use square pixels.
    let width = ratio(&stream["sample_aspect_ratio"])
        .map(|sar| width as f64 * sar)
        .or_else(|| ratio(&stream["display_aspect_ratio"]).map(|dar| height as f64 * dar))
        .unwrap_or(width as f64)
        .round();
    if !(1.0..=MAX_DIMENSION as f64).contains(&width) {
        return Err(pipeline_error("视频像素比例超出可用范围"));
    }
    let rotate = stream["side_data_list"]
        .as_array()
        .and_then(|data| data.iter().find_map(|v| number(&v["rotation"])))
        .or_else(|| number(&stream["tags"]["rotate"]))
        .unwrap_or_default()
        .rem_euclid(360.0);
    let turns = (rotate / 90.0).round();
    if (rotate - turns * 90.0).abs() > 0.5 {
        return Err(pipeline_error(
            "视频含非直角旋转，请先校正方向或选择文件发送",
        ));
    }
    Ok(if turns as u32 % 2 == 1 {
        (height, width as u32)
    } else {
        (width as u32, height)
    })
}

// ffprobe uses one demuxer name for MP4, QuickTime, 3GP and several other
// formats. A template extension (or a missing Telegram filename) is not a MIME.
fn container(value: &Value) -> Result<(&'static str, &'static str)> {
    let format = value["format_name"]
        .as_str()
        .unwrap_or_default()
        .split(',')
        .next()
        .unwrap_or_default();
    let brand = value["tags"]["major_brand"]
        .as_str()
        .unwrap_or_default()
        .trim();
    Ok(match format {
        "mov" | "mp4" if brand == "qt" => ("video/quicktime", "mov"),
        "mov" | "mp4" if brand.starts_with("3gp") => ("video/3gpp", "3gp"),
        "mov" | "mp4" if brand.starts_with("3g2") => ("video/3gpp2", "3g2"),
        "mov" | "mp4" => ("video/mp4", "mp4"),
        "matroska" => ("video/x-matroska", "mkv"),
        "webm" => ("video/webm", "webm"),
        "avi" => ("video/x-msvideo", "avi"),
        "mpegts" => ("video/mp2t", "ts"),
        "mpeg" => ("video/mpeg", "mpg"),
        "flv" => ("video/x-flv", "flv"),
        "asf" => ("video/x-ms-wmv", "wmv"),
        "ogg" => ("video/ogg", "ogv"),
        "mxf" => ("application/mxf", "mxf"),
        "nut" => ("video/x-nut", "nut"),
        _ => {
            return Err(pipeline_error(
                "视频容器无法识别，请使用 MP4 转码或选择文件发送",
            ))
        }
    })
}

// Walk top-level boxes only. A string search can mistake arbitrary media
// bytes for an index. Skip large payloads without loading them into memory.
fn fast_start(mut input: impl Read + Seek) -> std::io::Result<bool> {
    let end = input.seek(SeekFrom::End(0))?;
    let (mut offset, mut moov) = (0u64, false);
    for _ in 0..128 {
        if end - offset < 8 {
            return Ok(false);
        }
        input.seek(SeekFrom::Start(offset))?;
        let mut header = [0; 8];
        input.read_exact(&mut header)?;
        let size = u32::from_be_bytes(header[..4].try_into().unwrap());
        let (size, minimum) = match size {
            0 => (end - offset, 8),
            1 => {
                let mut n = [0; 8];
                input.read_exact(&mut n)?;
                (u64::from_be_bytes(n), 16)
            }
            n => (n as u64, 8),
        };
        if size < minimum || size > end - offset {
            return Ok(false);
        }
        match &header[4..] {
            b"moov" => moov = size > minimum,
            b"mdat" => return Ok(moov && size > minimum),
            _ => (),
        }
        offset += size;
    }
    Ok(false)
}

impl Video {
    pub(in crate::service::tg) fn parse(value: &Value) -> Result<Self> {
        let streams = value["streams"]
            .as_array()
            .ok_or_else(|| pipeline_error("视频缺少媒体信息"))?;
        let main = streams
            .iter()
            .find(|s| {
                s["codec_type"] == "video"
                    && s["disposition"]["attached_pic"] != 1
                    && s["disposition"]["timed_thumbnails"] != 1
                    && s["disposition"]["still_image"] != 1
            })
            .ok_or_else(|| pipeline_error("没有可播放的视频轨道，不能将内嵌封面作为视频发送"))?;
        let artwork = streams.iter().find_map(|s| {
            if s["codec_type"] != "video"
                || s["disposition"]["attached_pic"] != 1
                || s["disposition"]["timed_thumbnails"] == 1
                || !matches!(s["codec_name"].as_str(), Some("png" | "mjpeg"))
            {
                return None;
            }
            let (width, height) = display_size(s).ok()?;
            let index = u32::try_from(s["index"].as_u64()?).ok()?;
            Some(Artwork {
                index,
                width,
                height,
            })
        });
        let stream = main["index"]
            .as_u64()
            .and_then(|i| u32::try_from(i).ok())
            .ok_or_else(|| pipeline_error("视频轨道编号无效"))?;
        let (width, height) = display_size(main)?;
        let duration = [&main["duration"], &value["format"]["duration"]]
            .into_iter()
            .filter_map(number)
            .filter_map(|n| Duration::try_from_secs_f64(n).ok())
            .find(|d| !d.is_zero() && d.as_secs_f64() <= i32::MAX as f64)
            .ok_or_else(|| pipeline_error("视频时长无效"))?;
        let (mime, extension) = container(&value["format"])?;
        let codec = match main["codec_name"].as_str() {
            Some("h264") => Some("h264"),
            Some("hevc") => Some("h265"),
            Some("av1") => Some("av1"),
            _ => None,
        };
        let mut audio = streams
            .iter()
            .filter(|s| s["codec_type"] == "audio")
            .peekable();
        let silent = audio.peek().is_none();
        let audio_tracks = audio.clone().count();
        let subtitles = streams
            .iter()
            .filter(|s| s["codec_type"] == "subtitle")
            .count();
        // An automatic conversion must not discard another playable track,
        // embedded fonts or bitmap subtitles that MP4 cannot represent.
        let preserve_as_file = streams.iter().any(|s| match s["codec_type"].as_str() {
            Some("attachment") => true,
            Some("subtitle") => !matches!(
                s["codec_name"].as_str(),
                Some("subrip" | "mov_text" | "webvtt" | "text")
            ),
            Some("video") => {
                s["index"] != main["index"]
                    && !artwork.as_ref().is_some_and(|a| s["index"] == a.index)
            }
            _ => false,
        });
        let h264_mp4 = mime == "video/mp4"
            && codec == Some("h264")
            && matches!(main["pix_fmt"].as_str(), Some("yuv420p" | "yuvj420p"))
            && audio.clone().all(|s| s["codec_name"] == "aac")
            && ratio(&main["sample_aspect_ratio"]).is_none_or(|v| (v - 1.0).abs() < 0.0001);
        let audio_to_aac: Vec<_> = audio
            .enumerate()
            .filter_map(|(i, stream)| {
                (!matches!(stream["codec_name"].as_str(), Some("aac" | "mp3" | "opus")))
                    .then_some(i)
            })
            .collect();
        // These are the codecs recognized by Telegram's documentAttributeVideo.
        // The container index still has to pass fast_start before advertising streaming.
        let streaming = mime == "video/mp4" && codec.is_some() && audio_to_aac.is_empty();
        Ok(Self {
            width,
            height,
            duration,
            silent,
            mime,
            extension,
            streaming,
            h264_mp4,
            audio_to_aac,
            preserve_as_file,
            audio_tracks,
            subtitles,
            codec,
            stream,
            artwork,
        })
    }

    pub(crate) async fn probe(path: &Path) -> Result<Self> {
        let output = super::local::timed_output(
            ffprobe()
                .args([
                    "-v",
                    "error",
                    "-protocol_whitelist",
                    "file,pipe",
                    "-show_entries",
                    PROBE_FIELDS,
                    "-of",
                    "json",
                    "-i",
                ])
                .arg(path),
            "读取视频信息超时，已保留原件",
        )
        .await
        .map_err(|e| pipeline_error(format!("无法启动 ffprobe 读取视频信息: {e}")))?;
        if !output.status.success() {
            return Err(pipeline_error("无法读取视频，请检查文件格式或选择文件发送"));
        }
        let mut info = Self::parse(
            &serde_json::from_slice(&output.stdout)
                .map_err(|_| pipeline_error("无法解析视频信息"))?,
        )?;
        let file = path.to_path_buf();
        if info.streaming {
            info.streaming = media_io(move || {
                Ok(std::fs::File::open(file)
                    .and_then(fast_start)
                    .unwrap_or(false))
            })
            .await?;
        } else if info.extension == "mkv" {
            // Matroska and WebM share a demuxer. The EBML DocType identifies WebM.
            let webm = media_io(move || {
                let mut buf = [0; 4096];
                let len = std::fs::File::open(file)?.read(&mut buf)?;
                Ok(buf[..len].windows(7).any(|s| s == b"\x42\x82\x84webm"))
            })
            .await?;
            if webm {
                info.mime = "video/webm";
                info.extension = "webm";
            }
        }
        Ok(info)
    }

    pub(super) fn check_output(&self, output: &Self, transcode: bool) -> Result<()> {
        if self.audio_tracks != output.audio_tracks
            || self.subtitles != output.subtitles
            || (self.artwork.is_some() && output.artwork.is_none())
        {
            return Err(pipeline_error(
                "处理后视频缺少音轨、字幕或内嵌封面，已保留原件",
            ));
        }
        // Allow for container timebase rounding and audio encoder padding.
        if output.duration + Duration::from_millis(250) < self.duration {
            return Err(pipeline_error(
                "视频处理后时长明显缩短，已停止发送并保留原件",
            ));
        }
        if transcode && (!output.h264_mp4 || !output.streaming) {
            return Err(pipeline_error("转码结果不符合 MP4 播放要求，已保留原件"));
        }
        Ok(())
    }

    pub(super) fn mapping(&self) -> String {
        format!("0:{}", self.stream)
    }

    // Telegram may resize media. Compare aspect ratios, allowing for a pixel
    // of rounding and minor differences in the server's reported dimensions.
    fn matches_aspect(&self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let x = u64::from(self.width) * u64::from(height);
        let y = u64::from(self.height) * u64::from(width);
        x.abs_diff(y) <= (x.max(y) / 100).max(u64::from(self.width.max(self.height)))
    }

    // A valid message ID is already a delivery receipt. A missing field or
    // server-side transformation must never turn it into a second publish.
    pub(in crate::service::tg) fn check_receipt(
        &self,
        api: &'static str,
        position: usize,
        size: Option<(u32, u32)>,
        cover: bool,
    ) {
        let aspect_ok = size.is_some_and(|(w, h)| self.matches_aspect(w, h));
        if !aspect_ok || !cover {
            tracing::warn!(
                api, position, expected_width = self.width, expected_height = self.height,
                returned_size = ?size, aspect_ok, cover,
                "Telegram 视频回执的类型、宽高或独立封面与请求不符或未返回，已保留回执，不会重复发送"
            );
        }
    }

    // A max width is a ceiling. Give the encoder even-sized square pixels,
    // including sources with odd dimensions or rotation metadata.
    pub(super) fn encode_filter(&self, max_width: u32) -> String {
        self.encode_filter_for(
            max_width,
            crate::config::APPCOFIG.workers.tg_max_encode_edge,
        )
    }

    fn encode_filter_for(&self, max_width: u32, edge: Option<u16>) -> String {
        let mut width = if max_width == 0 {
            self.width
        } else {
            self.width.min(max_width)
        };
        let edge = edge.map(|n| u32::from(n) / 2 * 2).unwrap_or(u32::MAX);
        if self.width.max(self.height) > edge {
            // Use displayed geometry after rotation/SAR correction. A portrait
            // clip must not get a full-width 1920 x 3414 encoder allocation.
            width = width.min(
                (u64::from(edge) * u64::from(self.width) / u64::from(self.width.max(self.height)))
                    as u32,
            );
        }
        let w = (width / 2 * 2).max(2);
        let h = ((self.height as f64 * w as f64 / self.width as f64 / 2.).round() as u32 * 2)
            .clamp(2, edge);
        format!("scale={w}:{h},setsar=1,format=yuv420p")
    }

    pub(super) fn artwork_mapping(&self) -> Option<String> {
        self.artwork.as_ref().map(|art| format!("0:{}", art.index))
    }

    pub(super) fn jpeg_filter(&self, limit: u32) -> String {
        let (w, h) = fit(self.width, self.height, limit);
        format!("scale={w}:{h}:out_range=full,setsar=1,format=yuvj420p")
    }

    async fn sample(
        path: &Path,
        seconds: f64,
        track: u32,
        (w, h): (u32, u32),
    ) -> Result<Option<RgbImage>> {
        let output = super::local::timed_output(
            ffmpeg_seek(path, seconds).args([
                "-map",
                &format!("0:{track}"),
                "-frames:v",
                "1",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &format!("scale={w}:{h},setsar=1"),
                "-c:v",
                "rawvideo",
                "-threads:v",
                "1",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "pipe:1",
            ]),
            "视频封面取帧超时",
        )
        .await
        .map_err(|e| pipeline_error(format!("无法启动 ffmpeg 生成视频封面: {e}")))?;
        if !output.status.success() || output.stdout.len() != w as usize * h as usize * 3 {
            return Ok(None);
        }
        Ok(RgbImage::from_raw(w, h, output.stdout))
    }

    pub(crate) async fn posters(
        &self,
        path: &Path,
        source_cover: Option<&Path>,
    ) -> Result<Posters> {
        let dims = fit(self.width, self.height, COVER_EDGE);
        if let Some(cover) = source_cover {
            let cover = cover.to_owned();
            let original = media_io(move || {
                let image = decode_image(&cover, "原视频封面", image_budget())?;
                fitted_posters(image, dims)
            })
            .await;
            if original.is_ok() {
                return original;
            }
            tracing::warn!("独立视频封面不可用，尝试内嵌封面或本视频画面");
        }
        if let Some(art) = &self.artwork {
            let size = fit_inside(art.width, art.height, dims.0, dims.1);
            if let Ok(Some(image)) = Self::sample(path, 0.0, art.index, size).await {
                return media_io(move || fitted_posters(DynamicImage::ImageRgb8(image), dims))
                    .await;
            }
            tracing::warn!("内嵌视频封面不可用，改用该视频的画面");
        }
        let duration = self.duration.as_secs_f64();
        let mut best = None;
        // A title fade, black first frame or a very short clip should not
        // create a blank cover or pick up another video's old on-disk frame.
        for time in [(duration * 0.1).min(2.0), duration * 0.5, 0.0] {
            let Some(frame) = Self::sample(path, time, self.stream, dims).await? else {
                continue;
            };
            // Ignore isolated hot pixels and small codec artifacts in a fade.
            let samples = frame.pixels().step_by(31);
            let min_visible = samples.len().div_ceil(100);
            let visible = samples
                .filter(|p| p.0.iter().any(|&c| c > 30))
                .take(min_visible)
                .count()
                >= min_visible;
            if visible || best.is_none() {
                best = Some(frame);
            }
            if visible {
                break;
            }
        }
        let best =
            best.ok_or_else(|| pipeline_error("无法从本视频取得有效封面，已停止发送并保留原件"))?;
        media_io(move || posters(best)).await
    }
}

fn fitted_posters(image: DynamicImage, dims: (u32, u32)) -> Result<Posters> {
    let (w, h) = fit_inside(image.width(), image.height(), dims.0, dims.1);
    let resized = photo::opaque_rgb(resize_image(image, w, h, image_budget())?);
    if (w, h) == dims {
        return posters(resized);
    }
    let mut canvas = RgbImage::from_pixel(dims.0, dims.1, Rgb([24, 24, 24]));
    imageops::overlay(
        &mut canvas,
        &resized,
        ((dims.0 - w) / 2).into(),
        ((dims.1 - h) / 2).into(),
    );
    posters(canvas)
}

fn fit_inside(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    (
        ((w as f64 * scale).round() as u32).clamp(1, max_w),
        ((h as f64 * scale).round() as u32).clamp(1, max_h),
    )
}
fn fit(w: u32, h: u32, limit: u32) -> (u32, u32) {
    if w.max(h) <= limit {
        (w, h)
    } else {
        fit_inside(w, h, limit, limit)
    }
}
fn jpeg(img: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
        .encode_image(img)
        .map_err(|e| pipeline_error(format!("生成 JPEG 封面失败: {e}")))?;
    Ok(bytes)
}
fn posters(frame: RgbImage) -> Result<Posters> {
    let (width, height) = frame.dimensions();
    // The independent cover goes through the photo endpoint. For a strip
    // wider than its limit, pad only that photo, never the actual video.
    let cover = if width.max(height) > width.min(height) * 20 {
        let w = width.max(height.div_ceil(20));
        let h = height.max(width.div_ceil(20));
        let mut canvas = RgbImage::from_pixel(w, h, Rgb([24, 24, 24]));
        imageops::overlay(
            &mut canvas,
            &frame,
            ((w - width) / 2).into(),
            ((h - height) / 2).into(),
        );
        jpeg(&canvas, 88)?
    } else {
        jpeg(&frame, 88)?
    };
    let (w, h) = fit(width, height, THUMB_EDGE);
    let small = resize_image(DynamicImage::ImageRgb8(frame), w, h, image_budget())?.into_rgb8();
    for quality in [84, 70, 55] {
        let thumbnail = jpeg(&small, quality)?;
        if thumbnail.len() < THUMB_BYTES {
            return Ok(Posters { thumbnail, cover });
        }
    }
    Err(pipeline_error("生成的缩略图超过 200 kB"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn display_matrix_takes_precedence_and_sar_is_applied_once() {
        let mut track = json!({"width":720,"height":576,"sample_aspect_ratio":"64:45",
            "display_aspect_ratio":"16:9", "tags":{"rotate":"90"}});
        assert_eq!(display_size(&track).unwrap(), (576, 1024));
        for (angle, dims) in [
            (0, (1024, 576)),
            (-90, (576, 1024)),
            (180, (1024, 576)),
            (270, (576, 1024)),
        ] {
            track["side_data_list"] = json!([{}, {"rotation":angle}]);
            assert_eq!(display_size(&track).unwrap(), dims);
        }
        track["sample_aspect_ratio"] = json!("0:1");
        assert_eq!(display_size(&track).unwrap(), (576, 1024));
        track["side_data_list"] = json!([{"rotation":44}]);
        assert!(display_size(&track).is_err());
        for w in [0, -1, 1_000_000] {
            assert!(display_size(&json!({"width":w,"height":20})).is_err());
        }
        assert!(
            display_size(&json!({"width":256,"height":20,"sample_aspect_ratio":"9999:1"})).is_err()
        );
    }

    #[test]
    fn encode_edge_preserves_portrait_landscape_template_and_original_size() {
        for (width, height, user, edge, expected) in [
            (3840, 2160, 0, Some(1920), "1920:1080"),
            (2160, 3840, 0, Some(1920), "1080:1920"),
            (2160, 3840, 720, Some(1920), "720:1280"),
            (3840, 2160, 1280, Some(1920), "1280:720"),
            (4096, 2160, 0, None, "4096:2160"),
            (320, 240, 0, Some(1920), "320:240"),
            (2000, 2000, 0, Some(1025), "1024:1024"),
        ] {
            let v = Video::parse(&json!({"streams":[{"index":0,"codec_type":"video","width":width,"height":height,"duration":1}],"format":{"format_name":"mp4"}})).unwrap();
            assert_eq!(
                v.encode_filter_for(user, edge),
                format!("scale={expected},setsar=1,format=yuv420p")
            );
            assert_eq!((v.width, v.height), (width, height));
        }
    }

    #[test]
    fn skips_artwork_and_uses_the_selected_track_timing_and_real_container() {
        let mut probe = json!({"streams":[
            {"index":0,"codec_type":"video","disposition":{"attached_pic":1},"width":200,"height":200},
            {"index":1,"codec_type":"video","disposition":{"timed_thumbnails":1}},
            {"index":2,"codec_type":"video","disposition":{"still_image":1}},
            {"index":3,"codec_type":"video","width":1920,"height":1080,"duration":"12.375",
            "codec_name":"h264","pix_fmt":"yuv420p"},
            {"index":4,"codec_type":"audio","codec_name":"aac"}],
            "format":{"duration":"13.9","format_name":"mov,mp4,m4a,3gp,3g2,mj2","tags":{"major_brand":"isom"}}});
        let info = Video::parse(&probe).unwrap();
        assert_eq!(info.mapping(), "0:3");
        assert_eq!((info.width, info.height), (1920, 1080));
        assert_eq!(info.duration, Duration::from_millis(12375));
        assert_eq!(info.mime, "video/mp4");
        assert!(info.matches_aspect(1280, 720));
        assert!(info.matches_aspect(854, 480));
        assert!(!info.matches_aspect(720, 1280));
        assert!(!info.matches_aspect(0, 0));
        assert!(!info.silent && info.streaming);
        assert_eq!(
            info.encode_filter(721),
            "scale=720:406,setsar=1,format=yuv420p"
        );
        probe["streams"][4]["codec_name"] = json!("ac3");
        assert!(!Video::parse(&probe).unwrap().streaming);
        probe["streams"][3]["duration"] = json!("N/A");
        probe["format"]["tags"]["major_brand"] = json!("qt  ");
        let mov = Video::parse(&probe).unwrap();
        assert_eq!(mov.duration, Duration::from_millis(13900));
        assert_eq!((mov.mime, mov.extension), ("video/quicktime", "mov"));
        assert!(!mov.streaming);
        probe["format"]["duration"] = json!("NaN");
        assert!(Video::parse(&probe).is_err());
        probe["format"]["duration"] = json!("1.5");
        probe["streams"][3]["disposition"] = json!({"attached_pic":1});
        assert!(Video::parse(&probe).is_err());
    }

    #[test]
    fn mxf_and_nut_keep_their_container_identity_without_claiming_mp4_playback() {
        for (format, codec, mime) in [
            ("mxf", "mpeg2video", "application/mxf"),
            ("nut", "ffv1", "video/x-nut"),
        ] {
            let info = Video::parse(&json!({
                "format": {"format_name": format, "duration": "1.2"},
                "streams": [{"index": 0, "codec_type": "video",
                    "codec_name": codec, "width": 720, "height": 576}]
            }))
            .unwrap();
            assert_eq!((info.mime, info.extension), (mime, format));
            assert_eq!(info.codec, None);
            assert!(!info.streaming);
            assert!(info.silent);
        }
        assert!(container(&json!({"format_name": "unknown"})).is_err());
    }

    #[test]
    fn streaming_requires_a_valid_top_level_moov_before_payload() {
        let moov = b"\0\0\0\x09moovx";
        let mdat = b"\0\0\0\x09mdaty";
        let extended = b"\0\0\0\x01moov\0\0\0\0\0\0\0\x11x";
        let check = |parts: &[&[u8]]| fast_start(Cursor::new(parts.concat())).unwrap_or(false);
        assert!(check(&[moov, mdat]));
        assert!(check(&[b"\0\0\0\x08ftyp", extended, b"\0\0\0\0mdaty"]));
        assert!(!check(&[mdat, moov]));
        assert!(!check(&[b"\0\0\0\x0cfreemoov", mdat]));
        assert!(!check(&[moov, b"\0\0\0\x10mdat"]));
        assert!(!check(&[b"\0\0\0\x01moov"]));
        assert!(!check(&[b"\0\0\0\x07free", moov, mdat]));
        assert!(!check(&[moov]));
    }

    #[test]
    fn jpeg_bounds_apply_to_both_edges_without_upscaling() {
        for (w, h, dims) in [
            (720, 1280, (180, 320)),
            (1280, 720, (320, 180)),
            (1024, 576, (320, 180)),
            (48, 32, (48, 32)),
            (1, 2048, (1, 320)),
        ] {
            assert_eq!(fit(w, h, THUMB_EDGE), dims);
        }
        let mut state = 91u32;
        let noise = RgbImage::from_fn(320, 320, |_, _| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            Rgb([(state >> 24) as u8, (state >> 16) as u8, (state >> 8) as u8])
        });
        let pair = posters(noise).unwrap();
        for bytes in [&pair.cover, &pair.thumbnail] {
            assert_eq!(
                image::guess_format(bytes).unwrap(),
                image::ImageFormat::Jpeg
            );
        }
        assert!(pair.thumbnail.len() < THUMB_BYTES);
        let strip = posters(RgbImage::new(960, 32)).unwrap();
        let cover = image::load_from_memory(&strip.cover).unwrap();
        assert_eq!((cover.width(), cover.height()), (960, 48));
        assert!(photo::fits(
            cover.width(),
            cover.height(),
            strip.cover.len() as u64
        ));
    }
}
