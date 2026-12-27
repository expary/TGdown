#[test]
fn inline_tags_end_at_punctuation_and_do_not_change_other_whitespace() {
    let sample = "首行\n#旅行，明日出发。\n备注：#计划  末尾";
    assert_eq!(process_hashtags(sample, "preserve"), sample);
    assert_eq!(process_hashtags(sample, "normalize"), sample);
    assert_eq!(process_hashtags(sample, "only"), "#旅行 #计划");
    assert_eq!(
        process_hashtags(sample, "remove"),
        "首行\n，明日出发。\n备注：  末尾"
    );
    let mixed = "\t#travel_2!（##你好）#ok.\nC#  a#frag #--- #";
    assert_eq!(
        process_hashtags(mixed, "normalize"),
        "\t#travel_2!（#你好）#ok.\nC#  a#frag #--- #"
    );
    assert_eq!(
        process_hashtags(mixed, "remove"),
        "\t!（）.\nC#  a#frag #--- #"
    );
}

#[tokio::test]
async fn standalone_title_is_not_cut_at_the_media_limit_or_repeated_on_replies() {
    let dir = TempDir::new();
    for length in [1024, 1025, 1400, 4096] {
        let mut task = filter_task();
        task.rules.publish_mode = "text_reply".into();
        task.rules.caption_mode = "template".into();
        task.rules.caption_template = "题".repeat(length - 4) + "END!";
        let mut batch = [
            file_record(&dir, 201, "image"),
            file_record(&dir, 202, "image"),
        ];
        let media = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, server) =
            mock_publisher(vec![reply(101), reply(102), reply(103)]).await;
        assert!(publish_prepared(
            &task,
            &publisher,
            &mut batch,
            &media,
            &Checkpoints::default()
        )
        .await
        .unwrap());
        let log = requests.lock().unwrap();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0].0, "sendMessage");
        let first: Value = serde_json::from_str(&log[0].1).unwrap();
        assert_eq!(first["text"], task.rules.caption_template);
        for (_, body) in &log[1..] {
            assert!(!body.contains("END!"));
            assert!(body.contains("reply_to_message_id"));
        }
        server.abort();
    }
}

#[tokio::test]
async fn title_resume_uses_frozen_first_caption_and_keeps_distinct_reply_text() {
    let dir = TempDir::new();
    for mode in ["text_reply", "cover_reply"] {
        let mut task = filter_task();
        task.rules.publish_mode = mode.into();
        task.rules.cover_source = "original".into();
        task.rules.cover_count = 1;
        task.rules.cover_layout = "original".into();
        task.rules.video_send_mode = "document".into();
        let mut batch = vec![
            file_record(&dir, 121, "image"),
            file_record(&dir, 122, "video"),
            file_record(&dir, 123, "video"),
        ];
        for (r, caption) in batch
            .iter_mut()
            .zip(["FIRST-TITLE", "UNIQUE-DETAIL", "FIRST-TITLE"])
        {
            r.caption = caption.into();
            r.caption_entities = serde_json::from_value(json!([{
                "type": if caption == "FIRST-TITLE" { "bold" } else { "code" },
                "offset": 0, "length": caption.len()
            }]))
            .unwrap();
        }
        let media = prepare_media(&task, &batch).await.unwrap();
        let replies = if mode == "text_reply" {
            vec![reply(1), reply(2), album(3..5)]
        } else {
            vec![reply(1), album(2..4)]
        };
        let (publisher, requests, server) = mock_publisher(replies).await;
        let log = Checkpoints {
            pause_after: Some(if mode == "text_reply" { 2 } else { 1 }),
            ..Default::default()
        };
        assert!(
            !publish_prepared(&task, &publisher, &mut batch, &media, &log)
                .await
                .unwrap()
        );
        let mut restored = log.saved.lock().unwrap().last().unwrap().clone();
        std::fs::remove_file(restored[0].local_path.as_ref().unwrap()).unwrap();
        let remaining = prepare_media(&task, &restored).await.unwrap();
        assert_eq!(remaining.len(), 2);
        assert!(publish_prepared(
            &task,
            &publisher,
            &mut restored,
            &remaining,
            &Checkpoints::default()
        )
        .await
        .unwrap());
        let requests = requests.lock().unwrap();
        assert!(requests[0].1.contains("FIRST-TITLE"));
        assert!(requests[0].1.contains(r#""type":"bold""#));
        let (method, payload) = requests.last().unwrap();
        assert_eq!(method, "sendMediaGroup");
        assert!(payload.contains(r#""type":"code""#));
        assert!(!payload.contains(r#""type":"bold""#));
        assert!(payload.contains("name=\"reply_to_message_id\"\r\n\r\n1\r\n"));
        assert!(requests
            .iter()
            .skip(1)
            .all(|(_, body)| !body.contains("FIRST-TITLE")));
        assert_eq!(
            requests
                .iter()
                .filter(|(_, body)| body.contains("UNIQUE-DETAIL"))
                .count(),
            1
        );
        server.abort();
    }
}

#[tokio::test]
async fn too_long_after_substitution_or_replacement_never_sends_a_partial_title() {
    use crate::model::tg::args::atg_download_template::TgCaptionReplacement;
    let dir = TempDir::new();
    let (publisher, requests, server) = mock_publisher(vec![]).await;
    for (mode, limit) in [
        ("text_reply", 4096),
        ("album", 1024),
        ("individual", 1024),
        ("cover_reply", 1024),
    ] {
        let mut task = filter_task();
        task.rules.publish_mode = mode.into();
        task.rules.cover_source = "original".into();
        task.rules.cover_layout = "original".into();
        task.rules.caption_mode = "template".into();
        task.rules.caption_template = "{original_caption}!".into();
        task.rules.caption_replacements = vec![TgCaptionReplacement {
            from: "a".into(),
            to: "题题".into(),
        }];
        let mut batch = [file_record(&dir, 23, "image")];
        batch[0].caption = "a".repeat(limit / 2);
        let media = prepare_media(&task, &batch).await.unwrap();
        let failure = publish_prepared(
            &task,
            &publisher,
            &mut batch,
            &media,
            &Checkpoints::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.source, Some(23));
        assert!(failure.to_string().contains(&(limit + 1).to_string()));
        assert!(requests.lock().unwrap().is_empty());
        assert!(!batch[0].cover_published);
    }
    server.abort();
}

#[test]
fn preview_shares_only_an_unambiguous_source_album_caption_and_honors_filters() {
    let mut rules = filter_task().rules;
    rules.publish_mode = "album".into();
    rules.preview_enabled = true;
    let mut batch = (1..=5)
        .map(|id| download_record(id, Some(44), "video", vec![]))
        .collect::<Vec<_>>();
    let render = |rules: &TgTemplateRules, batch: &[TgDownloadRecord], own: &str| {
        captions::preview_caption(rules, &batch[0], &Caption::plain(own), batch)
            .into_owned()
            .text
    };
    assert_eq!(render(&rules, &batch, ""), "");
    batch[4].caption = "#旅行".into();
    batch[4].published_message_ids.push(500);
    batch[4].local_path = None;
    assert_eq!(render(&rules, &batch, ""), "#旅行");
    assert_eq!(render(&rules, &batch, "自己的文案"), "自己的文案");
    rules.hashtag_mode = "remove".into();
    assert_eq!(render(&rules, &batch, ""), "");
    rules.block_links = true;
    batch[4].caption = "标题 https://example.org".into();
    assert_eq!(render(&rules, &batch, ""), "标题 [链接已屏蔽]");
    batch[0].caption = "#被移除的标签".into();
    assert_eq!(render(&rules, &batch, ""), "");
    batch[0].caption.clear();
    batch[1].caption = "另一段说明".into();
    assert_eq!(render(&rules, &batch, ""), "");
    batch[1].grouped_id = Some(77);
    assert_eq!(render(&rules, &batch, ""), "标题 [链接已屏蔽]");
    batch[0].grouped_id = None;
    assert_eq!(render(&rules, &batch, ""), "");
    batch[0].grouped_id = Some(44);
    rules.group_mode = "message".into();
    assert_eq!(render(&rules, &batch, ""), "");
    rules.group_mode = "album".into();
    rules.publish_mode = "individual".into();
    assert_eq!(render(&rules, &batch, ""), "");
    rules.publish_mode = "album".into();
    rules.caption_mode = "template".into();
    assert_eq!(render(&rules, &batch, ""), "");
    rules.caption_mode = "original".into();
    rules.preview_caption_mode = "none".into();
    assert_eq!(render(&rules, &batch, "自己的文案"), "");
    assert_eq!(render(&rules, &batch, ""), "");
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn five_videos_with_only_the_last_caption_publish_one_album_title_and_five_named_previews() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.group_mode = "album".into();
    task.rules.preview_enabled = true;
    task.rules.preview_frame_count = 0;
    task.rules.preview_duration_secs = 1;
    task.rules.preview_target_chat_id = Some("-12345".into());
    task.rules.preview_target_chat_type = Some("group".into());
    let source = fixture_video(&dir, "clip.mp4", "color=blue:s=128x96:r=10:d=2", &[]).await;
    let mut batch = (1..=5)
        .map(|id| {
            let mut record = download_record(id, Some(44), "video", vec![]);
            let path = dir.0.join(format!("source-{id}.mp4"));
            std::fs::copy(&source, &path).unwrap();
            record.local_path = Some(path.to_string_lossy().into_owned());
            record.original_file_name = format!("sample-{id}.mp4");
            record
        })
        .collect::<Vec<_>>();
    batch[4].caption = "#旅行".into();
    let entities = json!([{"type":"underline", "offset":1, "length":2}]);
    batch[4].caption_entities = serde_json::from_value(entities.clone()).unwrap();
    let media = prepare_media(&task, &batch).await.unwrap();
    let replies = std::iter::once(album(501..506))
        .chain((601..606).map(|id| reply(id).replace("-123", "-12345")))
        .collect();
    let (publisher, requests, server) = mock_publisher(replies).await;
    let paused = Checkpoints {
        pause_after: Some(3),
        ..Default::default()
    };
    assert!(
        !publish_prepared(&task, &publisher, &mut batch, &media, &paused)
            .await
            .unwrap()
    );
    let mut restored = paused.saved.lock().unwrap().last().unwrap().clone();
    let remaining = prepare_media(&task, &restored).await.unwrap();
    assert_eq!(remaining.len(), 3);
    assert!(publish_prepared(
        &task,
        &publisher,
        &mut restored,
        &remaining,
        &Checkpoints::default()
    )
    .await
    .unwrap());
    for (i, record) in restored.iter().enumerate() {
        assert_eq!(record.message_id, i as i32 + 1);
        assert_eq!(record.caption, if i == 4 { "#旅行" } else { "" });
        assert_eq!(record.published_message_ids, [501 + i as i32]);
        assert_eq!(record.preview_root_message_id, Some(601 + i as i32));
        assert!(record.preview_published);
    }
    let log = requests.lock().unwrap();
    assert_eq!(log.len(), 6);
    assert_eq!(log[0].0, "sendMediaGroup");
    let media_json = log[0]
        .1
        .lines()
        .find(|line| line.starts_with("[{") && line.contains("attach://file0"))
        .unwrap();
    let album: Vec<Value> = serde_json::from_str(media_json).unwrap();
    assert_eq!(album.len(), 5);
    assert_eq!(album[0]["caption"], "#旅行");
    assert_eq!(album[0]["caption_entities"], entities);
    assert!(album
        .iter()
        .skip(1)
        .all(|item| item.get("caption").is_none()));
    for (method, body) in &log[1..] {
        assert_eq!(method, "sendVideo");
        assert_eq!(body.matches("#旅行").count(), 1);
        assert!(body.contains(&entities.to_string()));
    }
    server.abort();
}
