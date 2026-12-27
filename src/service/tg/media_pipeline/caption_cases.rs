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
        }
        let media = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, server) =
            mock_publisher(vec![reply(1), reply(2), reply(3), reply(4)]).await;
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
