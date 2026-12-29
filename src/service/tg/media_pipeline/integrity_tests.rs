use super::super::{preflight, TgTemplateRules};
use super::*;

async fn ogg_fixture(path: &Path, video: bool, audio: bool) {
    let mut command = Command::new(crate::service::tg::local_tools::ffmpeg());
    command.args(["-nostdin", "-v", "error"]);
    if video {
        command.args(["-f", "lavfi", "-i", "color=c=red:s=160x96:r=5:d=2"]);
    }
    if audio {
        command.args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:a",
            "libvorbis",
        ]);
    }
    if video {
        command.args(["-c:v", "libtheora", "-threads", "1"]);
    }
    let output = command
        .args(["-f", "ogg"])
        .arg(path)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn attachment(path: &Path, kind: &str) -> PreparedMedia {
    PreparedMedia {
        message_id: 1,
        processed_path: path.into(),
        processed_size: Some(path.metadata().unwrap().len()),
        source_cover: None,
        video: None,
        file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
        media_type: kind.into(),
        caption: Default::default(),
        checksum: None,
        checksum_algorithm: None,
    }
}

#[tokio::test]
#[ignore = "requires local FFmpeg and ffprobe with Theora and Vorbis; no Telegram account"]
async fn real_ogg_video_preflight_uses_streams_instead_of_the_audio_extension() {
    let dir = tempfile::tempdir().unwrap();
    let rules = TgTemplateRules {
        publish_mode: "individual".into(),
        video_mode: "original".into(),
        ..Default::default()
    };
    for (name, audio) in [("silent.ogg", false), ("with-audio.OGG", true)] {
        let path = dir.path().join(name);
        ogg_fixture(&path, true, audio).await;
        let original = std::fs::read(&path).unwrap();
        assert!(ogg_has_video(&path).await.unwrap());
        // Also validate video content when it is being sent as a plain document.
        before_send(&attachment(&path, "file")).await.unwrap();
        for bot in [false, true] {
            let mut item = attachment(&path, "video");
            preflight(&mut item, &rules, bot).await.unwrap();
            assert!(item.file_name.ends_with(".ogv"));
            if bot {
                assert_eq!(item.media_type, "file");
            } else {
                assert_eq!(item.video.as_ref().unwrap().mime, "video/ogg");
            }
            assert_eq!(std::fs::read(&item.processed_path).unwrap(), original);
        }
    }
}

#[tokio::test]
#[ignore = "requires local FFmpeg and ffprobe with Vorbis; no Telegram account"]
async fn real_ogg_audio_preflight_still_requires_decodable_audio() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audio.ogg");
    ogg_fixture(&path, false, true).await;
    assert!(!ogg_has_video(&path).await.unwrap());
    before_send(&attachment(&path, "file")).await.unwrap();

    // A video label cannot turn an audio-only file into a playable video.
    let rules = TgTemplateRules {
        publish_mode: "individual".into(),
        ..Default::default()
    };
    assert!(preflight(&mut attachment(&path, "video"), &rules, false)
        .await
        .is_err());

    // FFmpeg may exit successfully after skipping a page with a bad CRC. The
    // existing diagnostic check must still reject this damaged audio payload.
    let mut bytes = std::fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 0x80;
    let damaged = dir.path().join("damaged.ogg");
    std::fs::write(&damaged, bytes).unwrap();
    assert!(!ogg_has_video(&damaged).await.unwrap());
    for kind in ["file", "video"] {
        let error = before_send(&attachment(&damaged, kind)).await.unwrap_err();
        assert!(error.to_string().contains("音频解码校验失败"));
    }
    let invalid = dir.path().join("invalid.ogg");
    std::fs::write(&invalid, b"OggS incomplete media").unwrap();
    assert!(before_send(&attachment(&invalid, "file")).await.is_err());
}
