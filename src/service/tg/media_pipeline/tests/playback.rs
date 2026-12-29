// Exercises the real file pipeline without a Telegram session. Check the encoded
// packets, not only codec names: an x264 re-encode can still report H.264.
async fn video_packets(path: &Path) -> Vec<u8> {
    let probe = ffprobe()
        .args([
            "-v",
            "error",
            "-select_streams",
            "V:0",
            "-show_packets",
            "-show_data_hash",
            "sha256",
            "-show_entries",
            "packet=data_hash",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .await
        .unwrap();
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    assert!(String::from_utf8_lossy(&probe.stdout).contains("SHA256:"));
    probe.stdout
}

fn video_row(dir: &TempDir, id: i32, path: &Path, telegram: bool) -> TgDownloadRecord {
    let mut r = file_record(dir, id, "video");
    r.original_file_name = path.file_name().unwrap().to_string_lossy().into_owned();
    r.size = Some(path.metadata().unwrap().len());
    r.source_tg_video = telegram;
    r.local_path = Some(path.to_string_lossy().into_owned());
    r
}

#[tokio::test]
#[ignore = "requires local FFmpeg with x264, x265 and AV1; no account"]
async fn real_playable_video_retains_original_bytes_and_codec_for_both_routes() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "individual".into();
    task.rules.video_mode = "compatible".into();
    task.rules.video_width = 64; // An encoder would visibly resize the picture.
    for (id, expected, args) in [
        (1, "h264", &["-movflags", "+faststart"][..]),
        (
            2,
            "h265",
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "pools=none:frame-threads=1:log-level=error",
                "-pix_fmt",
                "yuv420p10le",
                "-movflags",
                "+faststart",
            ][..],
        ),
        (
            3,
            "av1",
            &[
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                "-movflags",
                "+faststart",
            ][..],
        ),
    ] {
        let path = fixture_video(
            &dir,
            &format!("movie-{id}.mp4"),
            "testsrc2=s=160x96:r=5:d=1",
            args,
        )
        .await;
        let row = video_row(&dir, id, &path, false);
        for mode in ["account", "bot"] {
            task.rules.upload_mode = mode.into();
            let mut prepared = prepare_media(&task, std::slice::from_ref(&row))
                .await
                .unwrap();
            let item = &mut prepared[0];
            preflight(item, &task.rules, mode == "bot").await.unwrap();
            assert_eq!(
                std::fs::read(&item.processed_path).unwrap(),
                std::fs::read(&path).unwrap()
            );
            let info = item.video.as_ref().unwrap();
            assert_eq!(info.codec, Some(expected));
            assert_eq!(info.width, 160);
            assert!(info.streaming);
            if mode == "bot" {
                let (publisher, requests, handle) = mock_publisher(vec![reply(901)]).await;
                let mut batch = [row.clone()];
                assert!(publish_prepared(
                    &task,
                    &publisher,
                    &mut batch,
                    &prepared,
                    &Checkpoints::default()
                )
                .await
                .unwrap());
                let log = requests.lock().unwrap();
                assert_eq!(log.len(), 1);
                assert_eq!(log[0].0, "sendVideo");
                assert!(log[0].1.contains("Content-Type: video/mp4"));
                assert!(!batch[0].sent_as_document);
                handle.abort();
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires local FFmpeg with x264, PCM and AAC; no account"]
async fn real_mp4_index_container_and_audio_repairs_never_reencode_video_packets() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.video_mode = "compatible".into();
    task.rules.upload_mode = "bot".into();
    task.rules.video_width = 64;
    task.rules.filename_mode = "template".into();
    task.rules.filename_template = "第{index}集.mkv".into();
    let slow = fixture_video(&dir, "index-at-end.mp4", "testsrc2=s=160x96:r=8:d=1", &[]).await;
    assert!(!Video::probe(&slow).await.unwrap().streaming);
    let mkv = fixture_video(&dir, "movie.mkv", "testsrc2=s=160x96:r=8:d=1", &[]).await;
    let audio = dir.0.join("audio.mkv");
    let mixed = ffmpeg(&slow)
        .args([
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo:d=1",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-map",
            "1:a:0",
            "-c:v",
            "copy",
            "-c:a:0",
            "aac",
            "-c:a:1",
            "pcm_s16le",
        ])
        .arg(&audio)
        .output()
        .await
        .unwrap();
    assert!(
        mixed.status.success(),
        "{}",
        String::from_utf8_lossy(&mixed.stderr)
    );
    assert_eq!(Video::probe(&audio).await.unwrap().audio_to_aac, [1]);
    let batch = [
        video_row(&dir, 10, &slow, false),
        video_row(&dir, 11, &mkv, true),
        video_row(&dir, 12, &audio, false),
    ];
    let mut prepared = prepare_media(&task, &batch).await.unwrap();
    for (input, item) in [&slow, &mkv, &audio].into_iter().zip(&mut prepared) {
        assert_eq!(item.processed_path.extension().unwrap(), "mp4");
        assert_eq!(
            video_packets(input).await,
            video_packets(&item.processed_path).await
        );
        preflight(item, &task.rules, true).await.unwrap();
        let output = item.video.as_ref().unwrap();
        assert_eq!(output.codec, Some("h264"));
        assert!(output.streaming && output.audio_to_aac.is_empty());
        assert_eq!(output.width, 160);
    }
    assert!(!prepared[2].video.as_ref().unwrap().silent);
    task.rules.upload_mode = "account".into();
    let original = prepare_media(&task, &batch[1..2]).await.unwrap();
    assert_eq!(
        std::fs::read(&original[0].processed_path).unwrap(),
        std::fs::read(&mkv).unwrap()
    );
}

#[tokio::test]
#[ignore = "requires local FFmpeg with MPEG-4 Part 2 and x264; no account"]
async fn real_telegram_video_hint_differs_from_mime_and_respects_explicit_modes() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.video_width = 64;
    let src = fixture_video(
        &dir,
        "sample.mp4",
        "testsrc2=s=160x96:r=8:d=1",
        &["-c:v", "mpeg4"],
    )
    .await;
    assert!(Video::probe(&src).await.unwrap().codec.is_none());
    for (native, mode, send, encode) in [
        (true, "compatible", "video", false),
        (false, "compatible", "video", true),
        (false, "compatible", "document", false),
        (false, "original", "video", false),
        (true, "transcode", "video", true),
    ] {
        task.rules.video_mode = mode.into();
        task.rules.video_send_mode = send.into();
        let row = video_row(&dir, 7, &src, native);
        let mut prepared = prepare_media(&task, &[row]).await.unwrap();
        let item = &mut prepared[0];
        preflight(item, &task.rules, false).await.unwrap();
        if encode {
            assert_eq!(item.video.as_ref().unwrap().codec, Some("h264"));
            assert_eq!(item.video.as_ref().unwrap().width, 64);
        } else {
            assert_eq!(
                std::fs::read(&item.processed_path).unwrap(),
                std::fs::read(&src).unwrap()
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires local FFmpeg with MPEG-2, FFV1 and x264; no account"]
async fn real_mxf_and_nut_transcode_compatibly_and_preserve_original_documents() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "individual".into();
    task.rules.upload_mode = "bot".into();
    task.rules.video_send_mode = "video".into();
    task.rules.video_width = 64;
    task.rules.filename_mode = "original".into();
    for (id, name, filter, options) in [
        (
            31,
            "sample.mxf",
            "testsrc2=s=720x576:r=25:d=0.4",
            &["-c:v", "mpeg2video", "-b:v", "5M"][..],
        ),
        (
            32,
            "sample.nut",
            "testsrc2=s=160x96:r=5:d=1",
            &["-c:v", "ffv1"][..],
        ),
    ] {
        let source = fixture_video(&dir, name, filter, options).await;
        let original = std::fs::read(&source).unwrap();
        let row = video_row(&dir, id, &source, false);
        let source_info = Video::probe(&source).await.unwrap();
        assert!(!source_info.streaming);
        for mode in ["original", "compatible"] {
            task.rules.video_mode = mode.into();
            let prepared = prepare_media(&task, std::slice::from_ref(&row))
                .await
                .unwrap();
            // Publication records the source identity before classifying a
            // video as a document. Inspect a copy so publish_prepared receives
            // the same unclassified input as the production pipeline.
            let mut item = prepared[0].clone();
            preflight(&mut item, &task.rules, true).await.unwrap();
            let method = if mode == "original" {
                assert_eq!(item.media_type, "file");
                assert!(item.video.is_none());
                assert_eq!(item.file_name, name);
                assert_eq!(std::fs::read(&item.processed_path).unwrap(), original);
                "sendDocument"
            } else {
                assert_eq!(item.media_type, "video");
                assert!(item.file_name.ends_with(".mp4"));
                let info = item.video.as_ref().unwrap();
                assert_eq!(info.mime, "video/mp4");
                assert_eq!(info.codec, Some("h264"));
                assert!(info.streaming);
                assert_eq!(info.width, 64);
                assert_ne!(std::fs::read(&item.processed_path).unwrap(), original);
                "sendVideo"
            };
            let (publisher, requests, handle) = mock_publisher(vec![reply(903)]).await;
            let mut batch = [row.clone()];
            assert!(publish_prepared(
                &task,
                &publisher,
                &mut batch,
                &prepared,
                &Checkpoints::default()
            )
            .await
            .unwrap());
            let log = requests.lock().unwrap();
            assert_eq!(log.len(), 1);
            assert_eq!(log[0].0, method);
            assert_eq!(batch[0].sent_as_document, mode == "original");
            handle.abort();
        }
    }
}
