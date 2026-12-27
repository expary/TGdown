// End-to-end attachment checks. All requests go to the loopback publisher.
#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_mixed_album_can_replace_the_photo_with_a_video_frame() {
    let dir = TempDir::new();
    let clip = fixture_video(&dir, "clip.mp4", "color=c=red:s=160x96:r=8:d=1", &[]).await;
    for source in ["auto", "video"] {
        let mut task = filter_task();
        task.rules.publish_mode = "cover_reply".into();
        task.rules.cover_source = source.into();
        task.rules.cover_layout = "original".into();
        task.rules.cover_count = 1;
        task.rules.video_mode = "compatible".into();
        task.rules.upload_mode = "bot".into();
        task.rules.validate_rules().unwrap();
        let mut batch = [
            file_record(&dir, 1, "image"), // Blue, with the album's only caption.
            video_row(&dir, 2, &clip, true),
        ];
        batch[0].caption = "相册标题".into();
        let media = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, handle) = mock_publisher(vec![reply(71), reply(72)]).await;
        let journal = Checkpoints::default();
        assert!(
            publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .unwrap()
        );
        let log = requests.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].0, "sendPhoto");
        assert!(log[0].1.contains("相册标题"));
        assert_eq!(log[1].0, "sendVideo");
        assert!(log[1]
            .1
            .contains("name=\"reply_to_message_id\"\r\n\r\n71\r\n"));
        assert!(!log[1].1.contains("相册标题"));
        assert_eq!(batch[1].published_message_ids, [72]);
        assert_eq!(
            std::fs::read(&media[1].processed_path).unwrap(),
            std::fs::read(&clip).unwrap()
        );
        let regenerated = source == "video";
        let cover = if regenerated {
            assert!(batch[0].published_message_ids.is_empty());
            assert!(!batch[0].cover_image_confirmed);
            assert_eq!(batch[1].cover_message_ids, [71]);
            covers::frame(&media[1].processed_path, 2, 1, "")
        } else {
            assert_eq!(batch[0].published_message_ids, [71]);
            assert!(batch[0].cover_image_confirmed);
            assert!(batch[1].cover_message_ids.is_empty());
            media[0].processed_path.clone()
        };
        let bytes = std::fs::read(cover).unwrap();
        assert!(log[0].1.contains(String::from_utf8_lossy(&bytes).as_ref()));
        let pixel = image::load_from_memory(&bytes)
            .unwrap()
            .to_rgb8()
            .get_pixel(0, 0)
            .0;
        assert!(if regenerated {
            pixel[0] > 220
        } else {
            pixel[2] > 180
        });
        assert!(batch.iter().all(|r| !needs_primary(r, &task.rules)));
        handle.abort();
    }
}

#[tokio::test]
async fn template_suffix_is_stable_across_uploads_and_local_recovery() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.filename_mode = "template".into();
    task.rules.checksum_mode = "sha256".into();
    let mut batch = [file_record(&dir, 41, "file")];
    batch[0].original_file_name = "报告.pdf".into();
    let path = PathBuf::from(batch[0].local_path.as_ref().unwrap());
    let original = b"%PDF-1.4\n%%EOF\n";
    std::fs::write(&path, original).unwrap();
    for (template, expected) in [
        ("作品_{index}", "作品_1.pdf"),
        ("作品.123", "作品.123.pdf"),
        ("{original_filename}.PDF", "报告.pdf"),
        ("{original_filename}.txt", "报告.pdf"),
        ("作品_{index}.txt", "作品_1.pdf"),
    ] {
        task.rules.filename_template = template.into();
        batch[0].processed_path = None;
        let media = prepare_media(&task, &batch).await.unwrap();
        assert_eq!(media[0].file_name, expected);
        let upload = account_upload_item(&media[0], &task.rules);
        assert_eq!(upload.file_name, expected);
        assert_eq!(attachment_mime(&upload.file_name), "application/pdf");
        record_prepared(&mut batch, &media, &task.rules).unwrap();
        let bytes = serde_json::to_vec(&batch).unwrap();
        let restored: Vec<TgDownloadRecord> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored[0].file_name, expected);
        assert_eq!(restored[0].original_file_name, "报告.pdf");
        assert!(valid_local_copy(&task, &restored[0], &restored, &path, true).unwrap());
        assert_eq!(std::fs::read(&media[0].processed_path).unwrap(), original);
    }
    task.rules.filename_mode = "original".into();
    batch[0].processed_path = None;
    batch[0].original_file_name = "报告.pdf.pdf".into();
    let media = prepare_media(&task, &batch).await.unwrap();
    assert_eq!(media[0].file_name, "报告.pdf.pdf");
    assert_eq!(
        photo::with_extension("片名.MP4.mp4", "mp4", true),
        "片名.MP4"
    );
    assert_eq!(
        photo::with_extension("资料.tar.gz", "gz", true),
        "资料.tar.gz"
    );
    let long = photo::with_extension(&format!("{}.zip.ZIP", "🎬剧集".repeat(60)), "zip", true);
    assert!(long.len() <= 255 && long.ends_with(".zip"));
}

#[test]
fn document_uploads_recover_only_recognized_container_suffixes_for_placeholder_names() {
    let dir = TempDir::new();
    let path = dir.0.join("clip.bin");
    for (brand, ext) in [(b"isom", "mp4"), (b"mp42", "mp4"), (b"M4A ", "m4a")] {
        let mut bytes = b"\x00\x00\x00\x18ftyp".to_vec();
        bytes.extend(brand);
        std::fs::write(&path, bytes).unwrap();
        for name in ["clip", "clip.bin"] {
            assert_eq!(
                integrity::original_extension(&path, name, "file").unwrap(),
                Some(ext)
            );
        }
        assert_eq!(
            integrity::original_extension(&path, "clip.m4v", "file").unwrap(),
            Some("m4v")
        );
    }
    std::fs::write(&path, b"\x00\x00\x00\x18ftypabcd").unwrap();
    assert_eq!(
        integrity::original_extension(&path, "clip", "file").unwrap(),
        None
    );
}

#[tokio::test]
#[ignore = "requires local FFmpeg with VP9 and H.264"]
async fn real_webm_is_a_document_while_mkv_and_mp4_share_a_video_album() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.video_mode = "original".into();
    task.rules.filename_mode = "template".into();
    task.rules.filename_template = "作品_{index}".into();
    let mut rows = Vec::new();
    for (id, name, args) in [
        (
            16,
            "test.webm",
            &["-c:v", "libvpx-vp9", "-deadline", "realtime"][..],
        ),
        (17, "test.mp4", &["-movflags", "+faststart"][..]),
        (18, "test.mkv", &[][..]),
    ] {
        let src = fixture_video(&dir, name, "testsrc2=s=128x72:r=12:d=1", args).await;
        let mut row = file_record(&dir, id, "video");
        row.original_file_name = name.into();
        row.local_path = Some(src.to_string_lossy().into_owned());
        row.size = Some(src.metadata().unwrap().len());
        rows.push(row);
    }
    let mut account = prepare_media(&task, &rows).await.unwrap();
    for (item, source) in account.iter_mut().zip(&rows) {
        preflight(item, &task.rules, false).await.unwrap();
        assert_eq!(
            std::fs::read(&item.processed_path).unwrap(),
            std::fs::read(source.local_path.as_ref().unwrap()).unwrap()
        );
    }
    let groups = account_publish::compatible_album_ranges(&account, |item| {
        account_publish::album_class(
            &item.media_type,
            media_send_mode(item, &task.rules),
            &item.file_name,
        )
    });
    assert_eq!(groups, [0..1, 1..3]);
    let webm = account_upload_item(&account[0], &task.rules);
    assert_eq!(webm.send_mode, "document");
    assert_eq!(webm.file_name, "作品_1.webm");
    assert!(webm.video.is_none());
    assert_eq!(account[1].video.as_ref().unwrap().mime, "video/mp4");
    assert_eq!(account[2].video.as_ref().unwrap().mime, "video/x-matroska");

    // The first member has a receipt before the pause. Resume only the MP4.
    let mut batch = rows[..2].to_vec();
    let media = prepare_media(&task, &batch).await.unwrap();
    let (publisher, requests, server) = mock_publisher(vec![reply(501), reply(502)]).await;
    let pause = Checkpoints {
        pause_after: Some(1),
        ..Default::default()
    };
    assert!(
        !publish_prepared(&task, &publisher, &mut batch, &media, &pause)
            .await
            .unwrap()
    );
    let mut restored = pause.saved.lock().unwrap().last().unwrap().clone();
    assert!(restored[0].sent_as_document);
    assert_eq!(restored[0].media_type, "video");
    assert_eq!(restored[0].file_name, "作品_1.webm");
    assert!(restored[1].published_message_ids.is_empty());
    let pending = prepare_media(&task, &restored).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].file_name, "作品_2.mp4");
    assert!(publish_prepared(
        &task,
        &publisher,
        &mut restored,
        &pending,
        &Checkpoints::default()
    )
    .await
    .unwrap());
    assert_eq!(restored[0].published_message_ids, [501]);
    assert_eq!(restored[1].published_message_ids, [502]);
    assert!(restored[0].sent_as_document && !restored[1].sent_as_document);
    let log = requests.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].0, "sendDocument");
    assert!(log[0].1.contains("video/webm"));
    assert_eq!(log[1].0, "sendVideo");
    server.abort();
}

#[tokio::test]
#[ignore = "requires local FFmpeg with MP3 and FLAC encoders"]
async fn real_legacy_hash_rewrite_preserves_audio_text_and_compressed_attachments() {
    use std::io::Write;
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "individual".into();
    task.rules.filename_mode = "template".into();
    task.rules.filename_template = "作品_{index}".into();
    task.rules.checksum_mode = "sha256".into();
    task.rules.checksum_rewrite = true;
    let mut rows = Vec::new();
    for (id, name, encoder) in [
        (41, "tone.mp3", "libmp3lame"),
        (42, "tone.flac", "flac"),
        (43, "正文.txt", ""),
        (44, "图形.tgs", ""),
    ] {
        let mut row = file_record(&dir, id, if id == 44 { "sticker" } else { "file" });
        row.original_file_name = name.into();
        let path = dir.0.join(name);
        if !encoder.is_empty() {
            let result = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=660:duration=2",
                    "-c:a",
                    encoder,
                ])
                .arg(&path)
                .output()
                .await
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        } else if id == 43 {
            std::fs::write(&path, "原始正文，末尾不追加任何标记。").unwrap();
        } else {
            let mut out = flate2::write::GzEncoder::new(
                std::fs::File::create(&path).unwrap(),
                flate2::Compression::default(),
            );
            out.write_all(br#"{"v":"5.7","layers":[]}"#).unwrap();
            out.finish().unwrap();
        }
        row.local_path = Some(path.to_string_lossy().into_owned());
        row.size = Some(path.metadata().unwrap().len());
        rows.push(row);
    }
    let originals: Vec<_> = rows
        .iter()
        .map(|r| std::fs::read(r.local_path.as_ref().unwrap()).unwrap())
        .collect();
    let initial = prepare_media(&task, &rows).await.unwrap();
    let retry = prepare_media(&task, &rows).await.unwrap();
    for (i, item) in retry.iter().enumerate() {
        assert_eq!(std::fs::read(&item.processed_path).unwrap(), originals[i]);
        assert_eq!(item.checksum, initial[i].checksum);
        assert_eq!(
            item.checksum,
            Some(hex::encode(Sha256::digest(&originals[i])))
        );
        assert_eq!(item.processed_size, Some(originals[i].len() as u64));
    }
    let (publisher, requests, server) = mock_publisher((501..505).map(reply).collect()).await;
    assert!(publish_prepared(
        &task,
        &publisher,
        &mut rows,
        &retry,
        &Checkpoints::default()
    )
    .await
    .unwrap());
    assert_eq!(rows[0].file_name, "作品_1.mp3");
    assert_eq!(rows[1].file_name, "作品_2.flac");
    let log = requests.lock().unwrap();
    assert_eq!(log.len(), 4);
    for (i, (method, body)) in log.iter().enumerate() {
        assert_eq!(method, "sendDocument");
        assert!(body.contains(&rows[i].file_name));
        assert!(body.contains(attachment_mime(&rows[i].file_name)));
        assert!(!body.contains("TGdown-checksum-rewrite"));
        assert_eq!(
            std::fs::read(rows[i].local_path.as_ref().unwrap()).unwrap(),
            originals[i]
        );
    }
    server.abort();
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe"]
async fn real_same_length_video_damage_stops_the_whole_group_before_titles_and_covers() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.checksum_mode = "sha256".into();
    let path = fixture_video(
        &dir,
        "damaged.mp4",
        "testsrc2=s=320x180:r=12:d=2",
        &["-movflags", "+faststart"],
    )
    .await;
    let mut damaged = std::fs::read(&path).unwrap();
    let offset = damaged.len() * 2 / 3;
    let end = (offset + 16_384).min(damaged.len());
    damaged[offset..end].fill(0);
    std::fs::write(&path, &damaged).unwrap();
    assert!(Video::probe(&path).await.is_ok());
    let mut video = file_record(&dir, 18, "video");
    video.local_path = Some(path.to_string_lossy().into_owned());
    video.original_file_name = "damaged.mp4".into();
    video.size = Some(damaged.len() as u64);
    let (publisher, requests, server) = mock_publisher(vec![reply(501)]).await;
    let journal = Checkpoints::default();
    for (mode, transform) in [
        ("album", "original"),
        ("text_reply", "original"),
        ("cover_reply", "original"),
        ("album", "compatible"),
        ("album", "remux"),
        ("album", "transcode"),
    ] {
        task.rules.publish_mode = mode.into();
        task.rules.video_mode = transform.into();
        video.source_tg_video = transform == "compatible";
        let mut batch = vec![file_record(&dir, 17, "image"), video.clone()];
        batch[0].caption = "先发标题".into();
        let error = match prepare_media(&task, &batch).await {
            Ok(media) => publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .unwrap_err(),
            Err(error) => error,
        };
        assert_eq!(error.source, Some(18));
        let message = error.to_string();
        assert!(
            message.contains("消息 18") && message.contains("damaged.mp4"),
            "{message}"
        );
        assert!(requests.lock().unwrap().is_empty());
        assert!(journal.saved.lock().unwrap().is_empty());
        assert!(batch
            .iter()
            .all(|r| r.published_message_ids.is_empty() && !r.cover_published));
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
    }
    server.abort();
}
