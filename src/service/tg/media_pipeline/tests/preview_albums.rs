fn preview_album_task(frames: u8) -> TgDownloadTask {
    let mut task = filter_task();
    let rules = &mut task.rules;
    rules.publish_mode = "cover_reply".into();
    rules.group_mode = "album".into();
    rules.cover_source = "video_reply".into();
    rules.cover_layout = "original".into();
    rules.cover_count = 2;
    rules.upload_mode = "bot".into();
    rules.preview_enabled = true;
    rules.preview_target_chat_id = Some("-12345".into());
    rules.preview_target_chat_type = Some("group".into());
    rules.preview_duration_secs = 1;
    rules.preview_frame_count = frames;
    rules.validate_rules().unwrap();
    task
}

fn album_response(chat: i64, ids: std::ops::Range<i32>, group: &str) -> String {
    let result: Vec<_> = ids
        .map(|id| {
            json!({
                "message_id": id, "chat": {"id":chat}, "media_group_id": group
            })
        })
        .collect();
    json!({"ok": true,"result": result}).to_string()
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; destinations are loopback fixtures"]
async fn real_retained_photos_and_two_videos_reply_in_albums_in_both_chats() {
    let dir = TempDir::new();
    let task = preview_album_task(3);
    let a = fixture_video(&dir, "a.mp4", "color=c=red:s=160x96:r=12:d=2", &[]).await;
    let b = fixture_video(&dir, "b.mp4", "color=c=blue:s=160x96:r=12:d=2", &[]).await;
    let mut batch = vec![
        file_record(&dir, 1, "image"),
        video_row(&dir, 2, &a, true),
        file_record(&dir, 3, "image"),
        file_record(&dir, 4, "image"),
        video_row(&dir, 5, &b, true),
    ];
    batch[0].caption = "🎞 口令 ABC".into();
    batch[0].caption_entities =
        serde_json::from_value(json!([{"type":"code","offset":6,"length":3}])).unwrap();
    batch[4].caption = "补充说明".into();
    let (publisher, requests, server) = mock_publisher(vec![
        album_response(-123, 448..450, "covers"),
        album_response(-123, 454..459, "9007199254740995"),
        album_response(-12345, 460..463, "frames"),
        album_response(-12345, 469..471, "9007199254740997"),
    ])
    .await;
    let media = prepare_media(&task, &batch).await.unwrap();
    let pause = Checkpoints {
        pause_after: Some(3),
        ..Default::default()
    };
    assert!(
        !publish_prepared(&task, &publisher, &mut batch, &media, &pause)
            .await
            .unwrap()
    );
    let mut restored = pause.saved.lock().unwrap().last().unwrap().clone();
    assert!(restored
        .iter()
        .all(|r| r.publish_root_message_id == Some(448)));
    for (index, row) in restored.iter().enumerate() {
        assert_eq!(row.published_message_ids, [454 + index as i32]);
        assert_eq!(row.published_album_id.as_deref(), Some("9007199254740995"));
    }
    assert_eq!(restored[1].preview_frame_message_ids, [460, 461]);
    assert_eq!(restored[4].preview_frame_message_ids, [462]);
    assert!(restored
        .iter()
        .all(|r| !r.preview_published && r.preview_root_message_id.is_none()));
    receipts::validate(&task, &restored).unwrap();
    // Resume from a durable frame receipt after the originals became unavailable.
    for i in [0, 3, 2] {
        restored[i].local_path = None;
    }
    let media = prepare_media(&task, &restored).await.unwrap();
    let journal = Checkpoints::default();
    for _ in 0..2 {
        assert!(
            publish_prepared(&task, &publisher, &mut restored, &media, &journal)
                .await
                .unwrap()
        );
    }
    for (i, id) in [(1, 469), (4, 470)] {
        let row = &restored[i];
        assert_eq!(row.preview_root_message_id, Some(id));
        assert!(row.preview_published);
        let wire = serde_json::to_value(row).unwrap();
        assert_eq!(wire["preview_reply_to_message_id"], 460);
        assert_eq!(wire["published_album_id"], "9007199254740995");
        assert_eq!(wire["preview_album_id"], "9007199254740997");
    }
    receipts::validate(&task, &restored).unwrap();
    let log = requests.lock().unwrap();
    assert_eq!(log.len(), 4);
    for (index, (photos, videos, root)) in [
        (2, 0, None),
        (3, 2, Some(448)),
        (3, 0, None),
        (0, 2, Some(460)),
    ]
    .into_iter()
    .enumerate()
    {
        let (method, body) = &log[index];
        assert_eq!(method, "sendMediaGroup");
        assert_eq!(body.matches(r#""type":"photo""#).count(), photos);
        assert_eq!(body.matches(r#""type":"video""#).count(), videos);
        if let Some(id) = root {
            assert!(body.contains(&format!("name=\"reply_to_message_id\"\r\n\r\n{id}\r\n")));
            assert!(!body.contains("口令 ABC"));
        } else {
            assert!(!body.contains("reply_to_message_id"));
            assert_eq!(body.matches("口令 ABC").count(), 1);
            assert!(body.contains("caption_entities") && body.contains("\"type\":\"code\""));
        }
        assert_eq!(body.contains("补充说明"), videos != 0);
    }
    server.abort();
}

#[test]
fn preview_planning_respects_legacy_receipts_and_album_boundaries() {
    let mut task = preview_album_task(9);
    let mut batch = vec![
        download_record(1, Some(4), "video", vec![]),
        download_record(2, Some(4), "video", vec![]),
    ];
    assert!(previews::grouped(&batch, &task.rules));
    assert!(!previews::grouped(&batch[..1], &task.rules));
    task.rules.group_mode = "message".into();
    assert!(!previews::grouped(&batch, &task.rules));
    task.rules.group_mode = "auto".into();
    batch[1].grouped_id = Some(5);
    assert!(!previews::grouped(&batch, &task.rules));
    batch[1].grouped_id = Some(4);
    batch[0].preview_root_message_id = Some(601);
    assert!(!previews::grouped(&batch, &task.rules));
    batch[0].preview_root_message_id = None;
    batch[0].preview_frames_sent = 1;
    batch[0].preview_frame_message_ids = vec![601];
    assert!(receipts::validate(&task, &batch).is_err());
    for row in &mut batch {
        row.preview_reply_to_message_id = Some(601);
    }
    assert!(previews::grouped(&batch, &task.rules));
    receipts::validate(&task, &batch).unwrap();
    batch[1].preview_reply_to_message_id = Some(602);
    assert!(receipts::validate(&task, &batch).is_err());
    batch[1].preview_reply_to_message_id = Some(601);
    batch[0].preview_frame_message_ids[0] = 602;
    assert!(receipts::validate(&task, &batch).is_err());
    batch[0].preview_frame_message_ids[0] = 601;
    batch[1].grouped_id = Some(5);
    assert!(receipts::validate(&task, &batch).is_err());
}

#[test]
fn daily_slices_of_the_same_album_keep_distinct_preview_parents_on_restart() {
    let mut task = preview_album_task(1);
    task.rules.daily_forward_limit = Some(2);
    let mut batch: Vec<_> = (0..4)
        .map(|i| {
            let mut row = download_record(i + 1, Some(42), "video", vec![100 + i]);
            let day = i / 2;
            row.cover_published = true;
            row.publish_root_message_id = Some(20 + day);
            row.preview_reply_to_message_id = Some(30 + day);
            row.preview_root_message_id = Some(200 + i);
            row.preview_published = true;
            if i % 2 == 0 {
                row.cover_message_ids.push(20 + day);
                row.preview_frame_message_ids.push(30 + day);
                row.preview_frames_sent = 1;
            }
            row
        })
        .collect();
    receipts::validate(&task, &batch).unwrap();
    // A cross-day reference to another cover is not a valid parent.
    batch[3].preview_reply_to_message_id = Some(30);
    assert!(receipts::validate(&task, &batch).is_err());
}

#[test]
fn album_identity_requires_all_telegram_receipts_to_agree() {
    for groups in [
        vec![Some("1"), None],
        vec![None, None],
        vec![Some(""), Some("")],
        vec![Some("2"), Some("3")],
        vec![Some("1")],
    ] {
        let sent = Publication::album(
            vec![1, 2],
            groups.into_iter().map(|s| s.map(str::to_owned)),
            Some(42),
        );
        assert_eq!(sent.ids, [1, 2]);
        assert_eq!(sent.album_id, None);
    }
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; destinations are loopback fixtures"]
async fn real_three_preview_clips_resume_across_frame_pages_and_allow_no_screenshots() {
    let dir = TempDir::new();
    let video = fixture_video(&dir, "clip.mp4", "color=c=green:s=160x96:r=12:d=2", &[]).await;
    for frames in [12, 0, 1] {
        let mut task = preview_album_task(frames);
        // Separate destinations may legitimately have overlapping message IDs.
        let mut batch = (1..=3)
            .map(|id| {
                let mut r = video_row(&dir, id, &video, true);
                r.cover_published = true;
                r.publish_root_message_id = Some(501);
                r.published_message_ids = vec![501 + id];
                r
            })
            .collect::<Vec<_>>();
        batch[0].cover_message_ids = vec![501];
        batch[2].caption = "共享文案".into();
        let mut replies = match frames {
            12 => vec![
                album_response(-12345, 501..511, "frames"),
                album_response(-12345, 511..513, "last"),
            ],
            1 => {
                task.rules.preview_caption_mode = "none".into();
                vec![reply(501).replace("-123", "-12345")]
            }
            _ => vec![],
        };
        replies.push(album_response(-12345, 513..516, "clips"));
        let (bot, requests, server) = mock_publisher(replies).await;
        let media = prepare_media(&task, &batch).await.unwrap();
        if frames == 12 {
            let pause = Checkpoints {
                pause_after: Some(1),
                ..Default::default()
            };
            assert!(!publish_prepared(&task, &bot, &mut batch, &media, &pause)
                .await
                .unwrap());
            batch = pause.saved.lock().unwrap().last().unwrap().clone();
            receipts::validate(&task, &batch).unwrap();
            assert_eq!(
                batch
                    .iter()
                    .map(|r| r.preview_frames_sent)
                    .collect::<Vec<_>>(),
                [4, 4, 2]
            );
            assert!(batch
                .iter()
                .all(|r| r.preview_reply_to_message_id == Some(501)
                    && r.preview_root_message_id.is_none()
                    && !r.preview_published));
        }
        assert!(
            publish_prepared(&task, &bot, &mut batch, &media, &Checkpoints::default())
                .await
                .unwrap()
        );
        assert_eq!(
            batch.iter().map(|r| r.preview_frames_sent).sum::<usize>(),
            usize::from(frames)
        );
        receipts::validate(&task, &batch).unwrap();
        for (i, r) in batch.iter().enumerate() {
            assert_eq!(r.preview_root_message_id, Some(513 + i as i32));
            assert_eq!(r.preview_album_id.as_deref(), Some("clips"));
            assert_eq!(r.preview_reply_to_message_id, (frames > 0).then_some(501));
            assert!(receipts::preview_confirmed(r));
        }
        let log = requests.lock().unwrap();
        assert_eq!(log.len(), usize::from(frames).div_ceil(10) + 1);
        let (method, body) = log.last().unwrap();
        assert_eq!(method, "sendMediaGroup");
        assert_eq!(body.matches(r#""type":"video""#).count(), 3);
        for (i, (_, body)) in log.iter().enumerate() {
            assert_eq!(
                body.contains("name=\"reply_to_message_id\"\r\n\r\n501\r\n"),
                i > 0
            );
            assert_eq!(
                body.matches("共享文案").count(),
                usize::from(i == 0 && frames != 1)
            );
            if frames == 12 && i == 1 {
                assert_eq!(body.matches(r#""type":"photo""#).count(), 2);
                assert!(body.contains("preview-3-frame-3.jpg"));
                assert!(!body.contains("preview-3-frame-2.jpg"));
            }
        }
        server.abort();
    }
}
