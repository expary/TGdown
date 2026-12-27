use super::{
    TgDownloadTemplateModel as Templates, TgDownloadTemplateSave,
    TgKeywordLibraryModel as Libraries,
};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection};

async fn fixture() -> DatabaseConnection {
    let db = Database::connect("sqlite::memory:").await.unwrap();
    Templates::ensure_table_on(&db).await.unwrap();
    Libraries::ensure_table_on(&db).await.unwrap();
    db.execute_unprepared(r#"INSERT INTO tg_download_template (id,name,initial_limit,download_order,media_types,caption_keywords,rules_json) VALUES (1,'first',10,'asc','','','{}'),(2,'second',10,'asc','','','{}')"#).await.unwrap();
    db.execute_unprepared(r#"INSERT INTO tg_download_keyword_library (id,name,keywords) VALUES (100,'filter','["blocked"]')"#).await.unwrap();
    db
}

fn edit() -> TgDownloadTemplateSave {
    TgDownloadTemplateSave {
        id: Some(1),
        name: "first".into(),
        remark: None,
        initial_limit: 10,
        order: "asc".into(),
        media_types: vec![],
        caption_keywords: vec![],
        rules: Default::default(),
    }
}

#[tokio::test]
async fn confirmation_pins_preview_destination_and_cleanup_even_with_equal_timestamps() {
    let db = fixture().await;
    let mut change = edit();
    let mut current = Templates::save_on(&db, change.clone()).await.unwrap();
    assert!(Templates::confirmed_on(&db, 1, None).await.is_err());
    for target in ["100", "200", "200"] {
        let previous = current.revision;
        change.rules.cleanup_local_files =
            change.rules.preview_target_chat_id.as_deref() == Some(target);
        change.rules.preview_enabled = true;
        change.rules.preview_target_chat_type = Some("channel".into());
        change.rules.preview_target_chat_id = Some(target.into());
        current = Templates::save_on(&db, change.clone()).await.unwrap();
        assert_ne!(previous, current.revision);
        db.execute_unprepared("UPDATE tg_download_template SET updated_at=NULL")
            .await
            .unwrap();
        assert!(Templates::confirmed_on(&db, 1, Some(&previous))
            .await
            .unwrap_err()
            .to_string()
            .contains("模板版本"));
        let confirmed = Templates::confirmed_on(&db, 1, Some(&current.revision))
            .await
            .unwrap();
        assert_eq!(
            confirmed.rules.preview_target_chat_id.as_deref(),
            Some(target)
        );
        assert_eq!(
            confirmed.rules.cleanup_local_files,
            change.rules.cleanup_local_files
        );
    }
}

#[tokio::test]
async fn referenced_libraries_are_protected_and_tasks_keep_frozen_words() {
    let db = fixture().await;
    let mut request = edit();
    request.rules.keyword_library_id = Some(100);
    let template = Templates::save_on(&db, request.clone()).await.unwrap();
    let frozen = Templates::confirmed_on(&db, 1, Some(&template.revision))
        .await
        .unwrap();
    assert!(Libraries::delete_on(&db, 100)
        .await
        .unwrap_err()
        .to_string()
        .contains("first"));
    db.execute_unprepared(r#"UPDATE tg_download_keyword_library SET keywords='["changed"]'"#)
        .await
        .unwrap();
    assert!(Templates::confirmed_on(&db, 1, Some(&template.revision))
        .await
        .is_err());
    Templates::save_on(&db, edit()).await.unwrap();
    Libraries::delete_on(&db, 100).await.unwrap();
    assert!(Templates::save_on(&db, request).await.is_err());
    assert_eq!(frozen.rules.exclude_keywords, ["blocked"]);
}

#[tokio::test]
async fn concurrent_delete_and_save_cannot_leave_a_dangling_library() {
    let db = fixture().await;
    let mut request = edit();
    request.rules.keyword_library_id = Some(100);
    let (saved, deleted) = tokio::join!(
        Templates::save_on(&db, request),
        Libraries::delete_on(&db, 100)
    );
    assert_ne!(saved.is_ok(), deleted.is_ok());
    let list = Templates::list_on(&db).await.unwrap();
    assert!(list.list.iter().all(|row| row.unavailable_reason.is_none()));
}

#[tokio::test]
async fn invalid_templates_are_isolated_and_missing_links_can_be_repaired() {
    let db = fixture().await;
    db.execute_unprepared("UPDATE tg_download_template SET rules_json='[' WHERE id=2")
        .await
        .unwrap();
    let result = Templates::list_on(&db).await.unwrap();
    assert_eq!(result.list.len(), 1);
    assert_eq!(result.invalid[0].id, 2);
    assert!(Templates::confirmed_on(&db, 2, Some("stale"))
        .await
        .is_err());
    Templates::confirmed_on(&db, 1, Some(&result.list[0].revision))
        .await
        .unwrap();
    db.execute_unprepared(
        r#"UPDATE tg_download_template SET rules_json='{"keyword_library_id":"101"}' WHERE id=1"#,
    )
    .await
    .unwrap();
    let result = Templates::list_on(&db).await.unwrap();
    assert!(result.list[0]
        .unavailable_reason
        .as_ref()
        .unwrap()
        .contains("101"));
    assert!(Templates::confirmed_on(&db, 1, Some("")).await.is_err());
    let repaired = Templates::save_on(&db, edit()).await.unwrap();
    Templates::confirmed_on(&db, 1, Some(&repaired.revision))
        .await
        .unwrap();
    assert_eq!(Templates::list_on(&db).await.unwrap().invalid[0].id, 2);
}
