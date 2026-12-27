//! Choose a single operation for the primary video. Playback, progressive
//! streaming and the stricter contract of a requested H.264 encode are separate.
use super::{ffmpeg, integrity, local, pipeline_error, transfer, Phase, TgTemplateRules, Video};
use crate::common::error::Result;
use std::path::Path;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Remux,
    CopyToMp4,
    AudioToAac,
    Transcode,
}

/// Keep a native video as received if this upload route accepts its container.
/// A normal document (and every legacy snapshot) instead relies on the actual
/// media streams. Never choose a video encoder for an audio or index problem.
fn automatic(info: &Video, telegram_video: bool, bot: bool) -> Option<Action> {
    if info.preserve_as_file {
        return None;
    }
    let mp4 = info.mime == "video/mp4";
    if telegram_video && (mp4 || (!bot && info.mime != "video/webm")) {
        return None;
    }
    if info.codec.is_none() {
        // A native video in an unsupported container is still deliverable as a
        // document. Never silently re-encode it or claim MP4 streaming support.
        return (!telegram_video).then_some(Action::Transcode);
    }
    if !info.audio_to_aac.is_empty() {
        return Some(Action::AudioToAac);
    }
    if !mp4 || !info.streaming {
        return Some(Action::CopyToMp4);
    }
    None
}

pub(super) struct VideoJob {
    action: Action,
    info: Video,
}

impl VideoJob {
    pub(super) async fn plan(
        source: &Path,
        rules: &TgTemplateRules,
        telegram_video: bool,
        message_id: i32,
    ) -> Result<Option<Self>> {
        let mode = rules.video_mode.as_str();
        if mode == "original"
            || (mode == "compatible"
                && (matches!(rules.publish_mode.as_str(), "none" | "forward")
                    || rules.video_send_mode != "video"))
        {
            return Ok(None);
        }
        let _stage = transfer::processing(message_id, Phase::Probing);
        let info = Video::probe(source).await?;
        let action = match mode {
            "compatible" => automatic(&info, telegram_video, rules.upload_mode == "bot"),
            "transcode" => Some(Action::Transcode),
            "remux" => Some(Action::Remux),
            _ => return Err(pipeline_error("视频处理方式不受支持")),
        };
        Ok(action.map(|action| Self { action, info }))
    }

    /// Only the explicit remux mode allows a filename template to select a container.
    pub(super) fn manual_remux(&self) -> bool {
        self.action == Action::Remux
    }

    pub(super) fn extension(&self, name: &str) -> Option<&'static str> {
        if self.manual_remux() {
            super::needs_remux_suffix(name).then_some(self.info.extension)
        } else {
            Some("mp4")
        }
    }

    pub(super) async fn run(
        &self,
        message_id: i32,
        source: &Path,
        destination: &Path,
        rules: &TgTemplateRules,
        lookahead: Option<u8>,
    ) -> Result<()> {
        let info = &self.info;
        let phase = match self.action {
            Action::Remux | Action::CopyToMp4 => Phase::Remuxing,
            Action::AudioToAac => Phase::AudioTranscoding,
            Action::Transcode => Phase::Transcoding,
        };
        let scope = transfer::processing(message_id, phase);
        let mut command = ffmpeg(source);
        command.args(["-xerror", "-abort_on", "empty_output_stream"]);
        if self.action != Action::Transcode {
            // Stream copying alone does not notice damaged frames.
            integrity::decode_streams(source, true).await?;
        }
        // An index-only repair retains every stream, including timed metadata.
        if self.manual_remux() || (self.action == Action::CopyToMp4 && info.mime == "video/mp4") {
            command.args(["-map", "0", "-c", "copy"]);
            if destination
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mpg"))
            {
                // MPEG-PS emits non-fatal buffer diagnostics. Verify the output below.
                command.args(["-loglevel", "fatal"]);
            }
        } else {
            command.args([
                "-map",
                &info.mapping(),
                "-map",
                "0:a?",
                "-map",
                "0:s?",
                "-c:s",
                "mov_text",
            ]);
            if self.action == Action::Transcode {
                command.args([
                    "-fps_mode:v:0",
                    "passthrough",
                    "-c:v:0",
                    "libx264",
                    "-preset:v:0",
                    "medium",
                ]);
                main_video_rate_control(&mut command, rules.video_crf, lookahead);
                command.args([
                    "-filter:v:0",
                    &info.encode_filter(rules.video_width),
                    "-c:a",
                    "aac",
                ]);
            } else {
                command.args(["-c:v:0", "copy", "-c:a", "copy"]);
                for index in &info.audio_to_aac {
                    command.arg(format!("-c:a:{index}")).arg("aac");
                }
            }
            // Keep a compatible attached JPEG/PNG as artwork, never as the
            // playback track or as a second album item.
            if let Some(mapping) = info.artwork_mapping() {
                command.args([
                    "-map",
                    &mapping,
                    "-c:v:1",
                    "copy",
                    "-disposition:v:1",
                    "attached_pic",
                ]);
            }
        }
        if destination
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
        {
            command.args(["-movflags", "+faststart"]);
        }
        let output = local::encode(
            command.arg(destination),
            scope.as_ref(),
            Some(info.duration),
        )
        .await
        .map_err(|error| pipeline_error(format!("无法启动 ffmpeg，视频原件已保留: {error}")))?;
        if !output.status.success() || !output.stderr.is_empty() {
            // The owner of the temporary output handles cleanup on every exit.
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(pipeline_error(format!(
                "ffmpeg 视频处理失败，视频原件已保留: {}",
                if detail.is_empty() {
                    "请查看处理日志"
                } else {
                    detail.as_str()
                }
            )));
        }
        let _stage = transfer::processing(message_id, Phase::Probing);
        let output = Video::probe(destination).await?;
        info.check_output(&output, self.action == Action::Transcode)?;
        if matches!(self.action, Action::CopyToMp4 | Action::AudioToAac)
            && (output.codec != info.codec || !output.streaming)
        {
            return Err(pipeline_error(
                "重封装结果未保留视频编码或不支持 MP4 流式播放，已保留原件",
            ));
        }
        if self.manual_remux()
            && destination
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mpg"))
        {
            integrity::decode_streams(destination, true).await?;
        }
        Ok(())
    }
}

fn main_video_rate_control(command: &mut Command, crf: u8, lookahead: Option<u8>) {
    command.arg("-crf:v:0").arg(crf.min(51).to_string());
    if let Some(frames) = lookahead {
        command.arg("-rc-lookahead:v:0").arg(frames.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lookahead_is_specific_to_the_main_video_stream_and_keeps_the_old_default() {
        for frames in [None, Some(0), Some(8)] {
            let mut command = Command::new("ffmpeg");
            main_video_rate_control(&mut command, 23, frames);
            let mut args = command.as_std().get_args();
            assert!(args.by_ref().take(2).eq(["-crf:v:0", "23"]));
            if let Some(n) = frames {
                assert!(args
                    .by_ref()
                    .take(2)
                    .eq(["-rc-lookahead:v:0", &n.to_string()]));
            }
            assert!(args.next().is_none());
        }
    }

    fn probe(container: &str, codec: &str, audio: &str) -> Video {
        Video::parse(
            &json!({"format":{"format_name":container,"duration":"2"},"streams":[
                {"index":0,"codec_type":"video","width":640,"height":360,"codec_name":codec,
                 "pix_fmt":"yuv420p10le", "sample_aspect_ratio":"4:3"},
                {"index":1,"codec_type":"audio","codec_name":audio}
            ]}),
        )
        .unwrap()
    }

    #[test]
    fn playback_and_initial_seek_are_independent_of_encode_target() {
        for codec in ["h264", "hevc", "av1"] {
            let mut mp4 = probe("mp4", codec, "aac");
            assert!(mp4.streaming);
            assert_eq!(automatic(&mp4, false, false), None);
            assert_eq!(automatic(&mp4, false, true), None);
            assert!(mp4.check_output(&mp4, true).is_err());
            mp4.streaming = false;
            assert_eq!(automatic(&mp4, false, false), Some(Action::CopyToMp4));
            assert_eq!(automatic(&mp4, true, false), None);
            let mkv = probe("matroska", codec, "aac");
            assert_eq!(automatic(&mkv, true, false), None);
            assert_eq!(automatic(&mkv, true, true), Some(Action::CopyToMp4));
            assert_eq!(automatic(&mkv, false, false), Some(Action::CopyToMp4));
            let pcm = probe("matroska", codec, "pcm_s16le");
            assert_eq!(automatic(&pcm, false, true), Some(Action::AudioToAac));
        }
    }

    #[test]
    fn only_unknown_non_native_video_needs_a_picture_encoder() {
        let mut other = probe("mp4", "mpeg4", "aac");
        assert_eq!(automatic(&other, true, false), None);
        assert_eq!(automatic(&other, true, true), None);
        assert_eq!(automatic(&other, false, false), Some(Action::Transcode));
        other.preserve_as_file = true;
        assert_eq!(automatic(&other, false, false), None);
        let webm = probe("webm", "vp9", "opus");
        assert_eq!(automatic(&webm, true, true), None);
        assert_eq!(automatic(&webm, true, false), None);
        assert_eq!(automatic(&webm, false, true), Some(Action::Transcode));
    }
}
