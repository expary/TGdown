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
            mock_publisher(vec![album(51..53), reply(53), album(54..54 + n)]).await;
        let journal = Checkpoints {
            pause_after: Some(2),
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
        assert_eq!(restored[1].published_message_ids, [53]);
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
            ["sendMediaGroup", "sendVideo", "sendMediaGroup"]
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
        assert_eq!(log[2].1.matches(image.as_ref()).count(), n as usize);
        for entry in &log[1..] {
            assert!(entry
                .1
                .contains("name=\"reply_to_message_id\"\r\n\r\n51\r\n"));
            assert!(!entry.1.contains("同组文案"));
        }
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
