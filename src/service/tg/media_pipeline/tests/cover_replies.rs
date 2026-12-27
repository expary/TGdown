#[test]
fn image_reply_rules_keep_legacy_defaults_and_enforce_both_limits() {
    let mut rules: TgTemplateRules =
        serde_json::from_str(r#"{"publish_mode":"cover_reply"}"#).unwrap();
    assert_eq!(rules.cover_source, "auto");
    assert!(serde_json::to_value(&rules)
        .unwrap()
        .get("cover_reply_image_limit")
        .is_none());
    rules.cover_source = "video_reply".into();
    for count in [1, 12] {
        rules.cover_count = count;
        rules.cover_reply_image_limit = Some(count);
        rules.validate_rules().unwrap();
        let copy: TgTemplateRules =
            serde_json::from_slice(&serde_json::to_vec(&rules).unwrap()).unwrap();
        assert_eq!(copy, rules);
    }
    for invalid in [0, 13] {
        rules.cover_count = invalid;
        rules.cover_reply_image_limit = None;
        assert!(rules.validate_rules().is_err());
        rules.cover_count = 1;
        rules.cover_reply_image_limit = Some(invalid);
        assert!(rules.validate_rules().is_err());
    }
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_video_covers_and_original_replies_resume_independently() {
    let dir = TempDir::new();
    let clip = fixture_video(&dir, "clip.mp4", "color=c=red:s=160x96:r=12:d=2", &[]).await;
    for (limit, n) in [(Some(2), 2), (None, 3)] {
        let mut task = filter_task();
        task.rules.publish_mode = "cover_reply".into();
        task.rules.cover_source = "video_reply".into();
        task.rules.cover_layout = "original".into();
        task.rules.cover_count = 2;
        task.rules.cover_reply_image_limit = limit;
        task.rules.upload_mode = "bot".into();
        task.rules.validate_rules().unwrap();
        let mut batch = vec![
            file_record(&dir, 1, "image"),
            video_row(&dir, 2, &clip, true),
            file_record(&dir, 3, "image"),
            file_record(&dir, 4, "image"),
        ];
        // The only title can belong to a photo outside the selected prefix.
        batch[3].caption = "同组文案".into();
        let media = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, handle) =
            mock_publisher(vec![album(51..53), album(54..54 + n)]).await;
        let journal = Checkpoints {
            pause_after: Some(1),
            ..Default::default()
        };
        assert!(
            !publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .unwrap()
        );
        let saved = serde_json::to_vec(journal.saved.lock().unwrap().last().unwrap()).unwrap();
        let mut restored: Vec<TgDownloadRecord> = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored[1].cover_message_ids, [51, 52]);
        // A previous release could send the video separately before a pause.
        // Preserve that receipt and send only the unconfirmed originals.
        assert!(restored.iter().all(|r| r.published_message_ids.is_empty()));
        restored[1].published_message_ids = vec![53];
        receipts::validate(&task, &restored).unwrap();
        assert!(restored.iter().all(|r| r.cover_published
            && !r.cover_image_confirmed
            && r.publish_root_message_id == Some(51)));
        assert_eq!(
            restored
                .iter()
                .filter(|r| needs_primary(r, &task.rules))
                .count(),
            n as usize
        );
        // Finished video is not needed again to send the remaining images.
        restored[1].local_path = None;
        let pending = prepare_media(&task, &restored).await.unwrap();
        assert_eq!(pending.len(), n as usize);
        let journal = Checkpoints::default();
        assert!(
            publish_prepared(&task, &publisher, &mut restored, &pending, &journal)
                .await
                .unwrap()
        );
        receipts::validate(&task, &restored).unwrap();
        assert!(restored.iter().all(|r| !needs_primary(r, &task.rules)));
        for (offset, r) in restored
            .iter()
            .filter(|r| r.media_type == "image")
            .enumerate()
        {
            assert_eq!(r.cover_image_reply, offset < n as usize);
            assert!(!r.cover_image_confirmed);
            if r.cover_image_reply {
                assert_eq!(r.published_message_ids, [54 + offset as i32]);
            } else {
                assert!(r.published_message_ids.is_empty());
            }
        }
        let log = requests.lock().unwrap();
        assert_eq!(
            log.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["sendMediaGroup", "sendMediaGroup"]
        );
        assert!(log[0].1.contains("同组文案"));
        assert!(!log[0].1.contains("reply_to_message_id"));
        for i in 1..=2 {
            let bytes = std::fs::read(covers::frame(&media[1].processed_path, 2, i, "")).unwrap();
            assert!(log[0].1.contains(String::from_utf8_lossy(&bytes).as_ref()));
        }
        let original = std::fs::read(&media[0].processed_path).unwrap();
        let image = String::from_utf8_lossy(&original);
        assert!(!log[0].1.contains(image.as_ref()));
        assert_eq!(log[1].1.matches(image.as_ref()).count(), n as usize);
        assert!(log[1]
            .1
            .contains("name=\"reply_to_message_id\"\r\n\r\n51\r\n"));
        assert!(!log[1].1.contains("同组文案"));
        assert!(!log[1].1.contains(r#""type":"video""#));
        handle.abort();
    }
}

#[tokio::test]
async fn original_photo_replies_without_video_require_a_title_and_keep_distinct_text() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "cover_reply".into();
    task.rules.cover_source = "video_reply".into();
    task.rules.upload_mode = "bot".into();
    let mut batch = [file_record(&dir, 1, "image"), file_record(&dir, 2, "image")];
    let (publisher, requests, handle) = mock_publisher(vec![reply(31), reply(32), reply(33)]).await;
    let journal = Checkpoints::default();
    let media = prepare_media(&task, &batch).await.unwrap();
    let error = publish_prepared(&task, &publisher, &mut batch, &media, &journal)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("没有可用的封面或标题"));
    assert!(requests.lock().unwrap().is_empty());
    assert!(batch
        .iter()
        .all(|r| Path::new(r.local_path.as_ref().unwrap()).is_file()));
    batch[0].caption = "相册标题".into();
    batch[1].caption = "第二张的说明".into();
    let media = prepare_media(&task, &batch).await.unwrap();
    assert!(
        publish_prepared(&task, &publisher, &mut batch, &media, &journal)
            .await
            .unwrap()
    );
    let log = requests.lock().unwrap();
    assert_eq!(log[0].0, "sendMessage");
    assert!(log[0].1.contains("相册标题"));
    assert_eq!(batch[0].cover_message_ids, [31]);
    for (i, row) in batch.iter().enumerate() {
        assert!(row.cover_image_reply && !row.cover_image_confirmed);
        assert_eq!(row.published_message_ids, [32 + i as i32]);
        assert_eq!(log[i + 1].0, "sendPhoto");
        assert!(log[i + 1]
            .1
            .contains("name=\"reply_to_message_id\"\r\n\r\n31\r\n"));
        assert!(!log[i + 1].1.contains("相册标题"));
    }
    assert!(log[2].1.contains("第二张的说明"));
    handle.abort();
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_video_album_replies_keep_selected_originals_with_all_three_videos() {
    let dir = TempDir::new();
    let first = fixture_video(&dir, "first.mp4", "color=c=red:s=160x96:r=12:d=2", &[]).await;
    let second = fixture_video(&dir, "second.mp4", "color=c=blue:s=160x96:r=12:d=2", &[]).await;
    let third = fixture_video(&dir, "third.mp4", "color=c=green:s=160x96:r=12:d=2", &[]).await;
    for (source, limit, kept) in [
        ("video", None, vec![2, 4, 5]),
        ("video_reply", None, vec![1, 2, 3, 4, 5]),
        ("video_reply", Some(1), vec![1, 2, 4, 5]),
        ("original", None, vec![2, 4, 5]),
        ("auto", None, vec![2, 4, 5]),
    ] {
        let mut task = filter_task();
        task.rules.publish_mode = "cover_reply".into();
        task.rules.group_mode = "album".into();
        task.rules.cover_source = source.into();
        task.rules.cover_layout = "original".into();
        task.rules.cover_count = 6;
        task.rules.cover_reply_image_limit = limit;
        task.rules.upload_mode = "bot".into();
        task.rules.validate_rules().unwrap();
        let mut batch = vec![
            file_record(&dir, 1, "image"),
            video_row(&dir, 2, &first, true),
            file_record(&dir, 3, "image"),
            video_row(&dir, 4, &second, true),
            video_row(&dir, 5, &third, true),
        ];
        batch[0].caption = "相册标题".into();
        batch[1].caption = "第一段说明".into();
        batch[2].caption = "第二张图的说明".into();
        batch[3].caption = "第二段说明".into();
        let media = prepare_media(&task, &batch).await.unwrap();
        let generated = matches!(source, "video" | "video_reply");
        let count = if generated { 6 } else { 2 };
        let (publisher, requests, handle) = mock_publisher(vec![
            album_response(-123, 51..51 + count, "covers"),
            album_response(-123, 61..61 + kept.len() as i32, "replies"),
        ])
        .await;
        let journal = Checkpoints::default();
        assert!(
            publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .unwrap()
        );
        let log = requests.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(log.iter().all(|(method, _)| method == "sendMediaGroup"));
        assert!(log[0].1.contains("相册标题"));
        assert_eq!(
            log[0].1.matches(r#""type":"photo""#).count(),
            count as usize
        );
        assert_eq!(log[1].1.matches(r#""type":"video""#).count(), 3);
        assert_eq!(
            log[1].1.matches(r#""type":"photo""#).count(),
            kept.len() - 3
        );
        assert_eq!(log[1].1.matches("第一段说明").count(), 1);
        assert_eq!(log[1].1.matches("第二段说明").count(), 1);
        assert_eq!(log[1].1.contains("第二张图的说明"), kept.contains(&3));
        assert!(log[1]
            .1
            .contains("name=\"reply_to_message_id\"\r\n\r\n51\r\n"));
        assert!(!log[1].1.contains("相册标题"));
        if generated {
            assert_eq!(batch[1].cover_message_ids, [51, 52]);
            assert_eq!(batch[3].cover_message_ids, [53, 54]);
            assert_eq!(batch[4].cover_message_ids, [55, 56]);
        }
        for row in &batch {
            assert_eq!(row.publish_root_message_id, Some(51));
            if let Some(pos) = kept.iter().position(|id| *id == row.message_id) {
                assert_eq!(row.published_message_ids, [61 + pos as i32]);
                assert_eq!(row.published_album_id.as_deref(), Some("replies"));
            } else if generated {
                assert!(row.published_message_ids.is_empty() && !row.cover_image_reply);
                assert!(row.published_album_id.is_none());
            } else {
                assert!(row.cover_image_confirmed);
                assert_eq!(row.published_album_id.as_deref(), Some("covers"));
            }
        }
        receipts::validate(&task, &batch).unwrap();
        assert!(batch.iter().all(|r| !needs_primary(r, &task.rules)));
        handle.abort();
    }
}

#[test]
fn mixed_replies_preserve_source_order_limits_and_media_compatibility() {
    let mut rules = filter_task().rules;
    rules.publish_mode = "cover_reply".into();
    rules.cover_source = "video_reply".into();
    rules.cover_reply_image_limit = Some(1);
    let mut batch = ["video", "image", "video", "image", "video"]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| download_record(5 - i as i32, Some(7), kind, vec![]))
        .collect::<Vec<_>>();
    batch[3].caption = "图片说明".into();
    cover_replies::select_image_replies(&mut batch, &rules);
    assert!(batch[3].cover_image_reply && !batch[1].cover_image_reply);
    let mut pending = batch
        .iter()
        .map(upload_item)
        .enumerate()
        .filter(|(i, m)| m.media_type == "video" || batch[*i].cover_image_reply)
        .collect::<Vec<_>>();
    let ids = |items: &[(usize, PreparedMedia)]| {
        items.iter().map(|(_, m)| m.message_id).collect::<Vec<_>>()
    };
    let mixed = cover_replies::reply_ranges(&mut pending, &batch, &rules);
    assert_eq!(mixed.len(), 1);
    assert_eq!(ids(&pending[mixed[0].clone()]), [1, 2, 3, 5]);
    rules.image_send_mode = "document".into();
    let split = cover_replies::reply_ranges(&mut pending, &batch, &rules);
    assert_eq!(split, [0..3, 3..4]);
    assert_eq!(ids(&pending), [1, 3, 5, 2]);
    rules.group_mode = "message".into();
    assert!(cover_replies::reply_ranges(&mut pending, &batch, &rules)
        .iter()
        .all(|r| r.len() == 1));
}

#[test]
fn video_replies_respect_source_album_boundaries_and_the_uploaded_type() {
    let mut rules = filter_task().rules;
    rules.publish_mode = "cover_reply".into();
    let batch = [Some(1), Some(1), Some(2), Some(2), None, None]
        .into_iter()
        .enumerate()
        .map(|(i, group)| download_record(i as i32 + 1, group, "video", vec![]))
        .collect::<Vec<_>>();
    let mut pending = batch
        .iter()
        .map(upload_item)
        .enumerate()
        .collect::<Vec<_>>();
    // Two ungrouped messages are never an album, even though None == None.
    assert_eq!(
        cover_replies::reply_ranges(&mut pending, &batch, &rules),
        [0..2, 2..4, 4..5, 5..6]
    );
    // A video classified as a document during preflight splits from playable media.
    pending[1].1.media_type = "file".into();
    assert_eq!(
        cover_replies::reply_ranges(&mut pending, &batch, &rules),
        [0..1, 1..2, 2..4, 4..5, 5..6]
    );
    rules.group_mode = "message".into();
    assert!(cover_replies::reply_ranges(&mut pending, &batch, &rules)
        .iter()
        .all(|r| r.len() == 1));
}

#[tokio::test]
async fn video_replies_skip_old_receipts_and_reject_a_partial_album_response() {
    use crate::service::tg::stg_download::tests::restored_album;
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "cover_reply".into();
    task.rules.cover_source = "video".into();
    task.rules.video_send_mode = "document".into();
    let mut batch = (1..=3)
        .map(|id| file_record(&dir, id, "video"))
        .collect::<Vec<_>>();
    for record in &mut batch {
        record.cover_published = true;
        record.publish_root_message_id = Some(41);
        record.cover_frames_sent = 1;
    }
    // An earlier version sent just the first video and its cover.
    batch[0].cover_message_ids.push(41);
    batch[0].published_message_ids.push(42);
    batch[0].local_path = None;
    let mut batch = restored_album(&task, &batch);
    let media = prepare_media(&task, &batch).await.unwrap();
    assert_eq!(
        media.iter().map(|m| m.message_id).collect::<Vec<_>>(),
        [2, 3]
    );
    let (publisher, requests, server) = mock_publisher(vec![album(43..44), album(43..45)]).await;
    let journal = Checkpoints::default();
    let failure = publish_prepared(&task, &publisher, &mut batch, &media, &journal)
        .await
        .unwrap_err();
    assert!(failure.clear_intent.is_empty());
    assert!(journal.saved.lock().unwrap().is_empty());
    assert_eq!(batch[0].published_message_ids, [42]);
    assert!(batch[1..]
        .iter()
        .all(|r| r.published_message_ids.is_empty()));
    // Simulate explicit recovery after the operator checked the destination.
    assert!(
        publish_prepared(&task, &publisher, &mut batch, &media, &journal)
            .await
            .unwrap()
    );
    assert_eq!(batch[1].published_message_ids, [43]);
    assert_eq!(batch[2].published_message_ids, [44]);
    let log = requests.lock().unwrap();
    assert_eq!(log.len(), 2);
    for (method, body) in log.iter() {
        assert_eq!(method, "sendMediaGroup");
        assert!(body.contains("name=\"reply_to_message_id\"\r\n\r\n41\r\n"));
        assert_eq!(body.matches(r#""type":"document""#).count(), 2);
    }
    server.abort();
}
