use super::mtg_keyword_library::TgKeywordLibraryModel;
use crate::common::error::{Error, Result};
use crate::model::prelude::*;
use crate::model::tg::args::atg_download_template::*;
use crate::model::tg::entity::tg_download_template::{self, ActiveModel};
use chrono::Local;
use sea_orm::{ConnectionTrait, EntityTrait, QueryOrder, Set};
use sha2::{Digest, Sha256};

pub struct TgDownloadTemplateModel;

const ALLOWED_MEDIA_TYPES: [&str; 4] = ["image", "video", "sticker", "file"];

impl TgDownloadTemplateModel {
    /// The existing TG tables are managed outside the legacy migration runner.
    /// Keep this small additive table idempotent and compatible with configured DB backends.
    async fn ensure_table() -> Result<()> {
        Self::ensure_table_on(DB_WRITE().await).await
    }

    pub(crate) async fn ensure_table_on(db: &DatabaseConnection) -> Result<()> {
        db.execute_unprepared(&template_schema_sql(db.get_database_backend()))
            .await?;
        Self::ensure_rules_column(db).await?;
        crate::model::tg::schema::ensure_mysql_datetime_columns(db, "tg_download_template").await?;
        Ok(())
    }

    async fn ensure_rules_column(db: &DatabaseConnection) -> Result<()> {
        let backend = db.get_database_backend();
        let sql = match backend {
            DbBackend::Sqlite => {
                "SELECT 1 FROM pragma_table_info('tg_download_template') WHERE name = 'rules_json'"
            }
            DbBackend::MySql => "SELECT IS_NULLABLE AS is_nullable, DATA_TYPE AS data_type FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'tg_download_template' AND column_name = 'rules_json'",
            DbBackend::Postgres => "SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'tg_download_template' AND column_name = 'rules_json'",
            _ => return Err(Error::Message("该数据库不支持下载模板结构检查".into())),
        };
        let column = db
            .query_one_raw(sea_orm::Statement::from_string(backend, sql.to_owned()))
            .await?;
        if column.is_none() {
            db.execute_unprepared(add_rules_column_sql(backend)).await?;
        }
        if backend == DbBackend::MySql {
            // MySQL 5.7 rejects defaults on TEXT columns. Backfill existing
            // rows before adding NOT NULL, including an interrupted upgrade.
            let (nullable, kind) = match column {
                Some(row) => (
                    row.try_get::<String>("", "is_nullable")? != "NO",
                    row.try_get::<String>("", "data_type")?,
                ),
                None => (true, "mediumtext".to_owned()),
            };
            if nullable {
                db.execute_unprepared(
                    "UPDATE tg_download_template SET rules_json = '{}' WHERE rules_json IS NULL",
                )
                .await?;
            }
            if nullable || matches!(kind.as_str(), "tinytext" | "text" | "varchar") {
                let data_type = if kind == "longtext" {
                    "LONGTEXT"
                } else {
                    "MEDIUMTEXT"
                };
                db.execute_unprepared(&format!(
                    "ALTER TABLE tg_download_template MODIFY COLUMN rules_json {data_type} NOT NULL"
                ))
                .await?;
            }
        }
        Ok(())
    }

    fn to_dto(model: tg_download_template::Model) -> Result<TgDownloadTemplate> {
        let rules = decode_rules(model.id, &model.rules_json)?;
        Ok(TgDownloadTemplate {
            revision: String::new(),
            unavailable_reason: None,
            id: model.id,
            name: model.name,
            remark: model.remark,
            initial_limit: model.initial_limit.clamp(1, 5000) as u16,
            order: model.download_order,
            media_types: split_values(&model.media_types),
            caption_keywords: split_values(&model.caption_keywords),
            rules,
            created_at: model
                .created_at
                .map(|value| value.to_string())
                .unwrap_or_default(),
            updated_at: model
                .updated_at
                .map(|value| value.to_string())
                .unwrap_or_default(),
        })
    }

    // Hash a stable projection rather than updated_at, which may have only
    // second precision. Never re-read mutable rules after checking a revision.
    fn stamp(template: &mut TgDownloadTemplate, keywords: &[String]) -> Result<()> {
        let bytes = serde_json::to_vec(&(
            template.id,
            &template.name,
            &template.remark,
            template.initial_limit,
            &template.order,
            &template.media_types,
            &template.caption_keywords,
            &template.rules,
            keywords,
        ))?;
        template.revision = hex::encode(Sha256::digest(bytes));
        Ok(())
    }

    pub async fn list() -> Result<TgDownloadTemplateList> {
        Self::ensure_table().await?;
        let db = DB_WRITE().await;
        TgKeywordLibraryModel::ensure_table_on(db).await?;
        Self::list_on(db).await
    }
    async fn list_on(db: &DatabaseConnection) -> Result<TgDownloadTemplateList> {
        let models = tg_download_template::Entity::find()
            .order_by_desc(tg_download_template::Column::UpdatedAt)
            .all(db)
            .await?;
        let mut list = Vec::with_capacity(models.len());
        let mut invalid = Vec::new();
        let mut libraries = std::collections::HashMap::new();
        for model in models {
            let (id, name) = (model.id, model.name.clone());
            let mut template = match Self::to_dto(model) {
                Ok(t) => t,
                Err(err) => {
                    invalid.push(InvalidTemplate {
                        id,
                        name,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            if let Some(id) = template.rules.keyword_library_id {
                let cached = match libraries.entry(id) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(TgKeywordLibraryModel::read_on(db, id, false).await?)
                    }
                };
                match cached {
                    Ok(words) => Self::stamp(&mut template, words)?,
                    Err(reason) => template.unavailable_reason = Some(reason.clone()),
                }
            } else {
                Self::stamp(&mut template, &[])?;
            }
            list.push(template);
        }
        Ok(TgDownloadTemplateList { list, invalid })
    }

    pub async fn confirmed(id: i64, revision: Option<&str>) -> Result<TgDownloadTemplate> {
        Self::confirmed_on(Self::ensure_bindings().await?, id, revision).await
    }
    async fn confirmed_on(
        db: &DatabaseConnection,
        id: i64,
        revision: Option<&str>,
    ) -> Result<TgDownloadTemplate> {
        let template = Self::current_on(db, id)
            .await?
            .ok_or_else(|| Error::not_found("任务模板不存在，请重新选择"))?;
        if revision != Some(template.revision.as_str()) {
            return Err(Error::conflict(
                "模板版本缺失或已变更，任务未创建。请重新查看模板用途、目标、清理设置和词库后确认",
            ));
        }
        Ok(template)
    }

    /// For reconciling existing bindings at startup. A deleted template leaves
    /// the last applied task snapshot intact. Creation still requires confirmed().
    pub(crate) async fn ensure_bindings() -> Result<&'static DatabaseConnection> {
        Self::ensure_table().await?;
        let db = DB_WRITE().await;
        TgKeywordLibraryModel::ensure_table_on(db).await?;
        Ok(db)
    }

    pub(crate) async fn current_on(
        db: &DatabaseConnection,
        id: i64,
    ) -> Result<Option<TgDownloadTemplate>> {
        let Some(model) = tg_download_template::Entity::find_by_id(id).one(db).await? else {
            return Ok(None);
        };
        let mut template = Self::to_dto(model)?;
        let keywords = match template.rules.keyword_library_id {
            Some(id) => TgKeywordLibraryModel::read_on(db, id, false)
                .await?
                .map_err(Error::bad_request)?,
            None => Vec::new(),
        };
        Self::stamp(&mut template, &keywords)?;
        template
            .rules
            .validate_rules()
            .map_err(Error::bad_request)?;
        Ok(Some(Self::effective(template, keywords)))
    }

    fn effective(mut template: TgDownloadTemplate, keywords: Vec<String>) -> TgDownloadTemplate {
        for keyword in keywords {
            if !template.rules.exclude_keywords.contains(&keyword) {
                template.rules.exclude_keywords.push(keyword);
            }
        }
        template
    }

    pub async fn get_model(id: i64) -> Result<Option<tg_download_template::Model>> {
        Self::ensure_table().await?;
        let db = DB_WRITE().await;
        Ok(tg_download_template::Entity::find_by_id(id).one(db).await?)
    }

    /// Return both the editable DTO and the task rules from the same transaction.
    pub async fn save(
        arg: TgDownloadTemplateSave,
    ) -> Result<(TgDownloadTemplate, TgDownloadTemplate)> {
        Self::ensure_table().await?;
        let db = DB_WRITE().await;
        if arg.rules.keyword_library_id.is_some() {
            TgKeywordLibraryModel::ensure_table_on(db).await?;
        }
        Self::save_with_rules_on(db, arg).await
    }

    #[cfg(test)]
    async fn save_on(
        db: &DatabaseConnection,
        arg: TgDownloadTemplateSave,
    ) -> Result<TgDownloadTemplate> {
        Self::save_with_rules_on(db, arg)
            .await
            .map(|(editable, _)| editable)
    }

    async fn save_with_rules_on(
        db: &DatabaseConnection,
        arg: TgDownloadTemplateSave,
    ) -> Result<(TgDownloadTemplate, TgDownloadTemplate)> {
        arg.validate()
            .map_err(|error| Error::bad_request(format!("模板校验失败: {error}")))?;
        if !matches!(arg.order.as_str(), "asc" | "desc") {
            return Err(Error::bad_request("下载顺序必须为 asc 或 desc"));
        }
        arg.rules
            .validate_rules()
            .map_err(|message| Error::bad_request(format!("模板校验失败: {message}")))?;
        if arg.rules.vaultdash_enabled {
            use super::mtg_vaultdash_api::TgVaultDashApiModel;
            TgVaultDashApiModel::ensure_table_on(db).await?;
            if TgVaultDashApiModel::load_on(db, arg.rules.vaultdash_api_id.unwrap_or(0))
                .await?
                .is_none()
            {
                return Err(Error::bad_request(
                    "所选入库 API 不存在，请在本地设置中配置后重新选择",
                ));
            }
        }
        if arg
            .media_types
            .iter()
            .any(|value| !ALLOWED_MEDIA_TYPES.contains(&value.as_str()))
        {
            return Err(Error::bad_request("模板包含不支持的媒体类型"));
        }
        if arg
            .caption_keywords
            .iter()
            .any(|value| value.chars().count() > 100)
        {
            return Err(Error::bad_request("单个说明文字关键词最多 100 个字符"));
        }
        if arg.caption_keywords.len() > 100 {
            return Err(Error::bad_request("模板关键词数量不能超过 100 个"));
        }
        let name = arg.name.trim().to_string();
        if name.is_empty() {
            return Err(Error::bad_request("模板名称不能为空"));
        }
        let media_types = join_values(arg.media_types);
        let caption_keywords = join_values(arg.caption_keywords);
        let rules_json = serde_json::to_string(&arg.rules)
            .map_err(|error| Error::Message(format!("序列化模板规则失败: {error}")))?;
        if rules_json.len() > 1024 * 1024 {
            return Err(Error::bad_request("模板规则序列化后不能超过 1 MiB"));
        }
        let now = Local::now().naive_local();
        let tx = db.begin().await?;
        let db = &tx;
        let keywords = match arg.rules.keyword_library_id {
            Some(id) => TgKeywordLibraryModel::read_on(db, id, true)
                .await?
                .map_err(Error::bad_request)?,
            None => Vec::new(),
        };
        let model = if let Some(id) = arg.id {
            let existing = tg_download_template::Entity::find_by_id(id)
                .one(db)
                .await?
                .ok_or_else(|| Error::not_found("任务模板不存在"))?;
            let mut active: ActiveModel = existing.into();
            active.name = Set(name);
            active.remark = Set(arg.remark);
            active.initial_limit = Set(arg.initial_limit as i32);
            active.download_order = Set(arg.order);
            active.media_types = Set(media_types);
            active.caption_keywords = Set(caption_keywords);
            active.rules_json = Set(rules_json);
            active.updated_at = Set(Some(now));
            active.update(db).await?
        } else {
            tg_download_template::Entity::insert(ActiveModel {
                id: Set(GID().await),
                name: Set(name),
                remark: Set(arg.remark),
                initial_limit: Set(arg.initial_limit as i32),
                download_order: Set(arg.order),
                media_types: Set(media_types),
                caption_keywords: Set(caption_keywords),
                rules_json: Set(rules_json),
                created_at: Set(Some(now)),
                updated_at: Set(Some(now)),
            })
            .exec_with_returning(db)
            .await?
        };
        let mut template = Self::to_dto(model)?;
        Self::stamp(&mut template, &keywords)?;
        tx.commit().await?;
        let effective = Self::effective(template.clone(), keywords);
        Ok((template, effective))
    }

    pub async fn delete(id: i64) -> Result<()> {
        Self::ensure_table().await?;
        let db = DB_WRITE().await;
        let result = tg_download_template::Entity::delete_by_id(id)
            .exec(db)
            .await?;
        if result.rows_affected == 0 {
            return Err(Error::not_found("任务模板不存在"));
        }
        Ok(())
    }
}

pub(super) fn decode_rules(id: i64, json: &str) -> Result<TgTemplateRules> {
    let invalid = || {
        Error::Message(format!(
            "模板 {id} 的规则无法读取，已保留原始配置，请修复后再使用"
        ))
    };
    let value: serde_json::Value = serde_json::from_str(json).map_err(|_| invalid())?;
    let legacy = !value
        .as_object()
        .ok_or_else(invalid)?
        .contains_key("upload_mode");
    let mut rules: TgTemplateRules = serde_json::from_value(value).map_err(|_| invalid())?;
    // Older publishing templates used Bot API before upload_mode was added.
    if legacy && !matches!(rules.publish_mode.as_str(), "none" | "forward") {
        rules.upload_mode = "bot".into();
    }
    Ok(rules)
}

fn split_values(value: &str) -> Vec<String> {
    value
        .split('\n')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn join_values(values: Vec<String>) -> String {
    values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn template_schema_sql(backend: DbBackend) -> String {
    let rules_column = if backend == DbBackend::MySql {
        "MEDIUMTEXT NOT NULL"
    } else {
        "TEXT NOT NULL DEFAULT '{}'"
    };
    let sql = format!(
        "CREATE TABLE IF NOT EXISTS tg_download_template (\
            id BIGINT NOT NULL PRIMARY KEY, \
            name VARCHAR(80) NOT NULL, \
            remark VARCHAR(255), \
            initial_limit INTEGER NOT NULL, \
            download_order VARCHAR(4) NOT NULL, \
            media_types TEXT NOT NULL, \
            caption_keywords TEXT NOT NULL, \
            rules_json {rules_column}, \
            created_at TIMESTAMP NULL, \
            updated_at TIMESTAMP NULL\
        )"
    );
    crate::model::tg::schema::datetime_schema_sql(backend, &sql)
}

fn add_rules_column_sql(backend: DbBackend) -> &'static str {
    if backend == DbBackend::MySql {
        "ALTER TABLE tg_download_template ADD COLUMN rules_json MEDIUMTEXT NULL"
    } else {
        "ALTER TABLE tg_download_template ADD COLUMN rules_json TEXT NOT NULL DEFAULT '{}'"
    }
}

#[cfg(test)]
#[path = "download_template_cases.rs"]
mod download_template_cases;

#[cfg(test)]
mod schema_tests {
    use super::{add_rules_column_sql, template_schema_sql};
    use sea_orm::DbBackend;

    #[test]
    fn corrupt_rules_fail_and_legacy_upload_mode_is_preserved() {
        use super::decode_rules;
        for raw in ["[", "[]", "null", r#"{"exclude_keywords":"oops"}"#] {
            assert!(decode_rules(77, raw).is_err());
        }
        assert_eq!(decode_rules(1, "{}").unwrap().publish_mode, "none");
        assert_eq!(
            decode_rules(
                2,
                r#"{"publish_mode":"album","exclude_keywords":["upload_mode"]}"#
            )
            .unwrap()
            .upload_mode,
            "bot"
        );
        assert_eq!(
            decode_rules(3, r#"{"publish_mode":"forward"}"#)
                .unwrap()
                .upload_mode,
            "account"
        );
    }

    #[test]
    fn mysql_text_columns_have_no_default() {
        let sql = template_schema_sql(DbBackend::MySql);
        assert!(sql.contains("rules_json MEDIUMTEXT NOT NULL,"));
        assert!(!sql.contains("DEFAULT"));
        assert_eq!(
            add_rules_column_sql(DbBackend::MySql),
            "ALTER TABLE tg_download_template ADD COLUMN rules_json MEDIUMTEXT NULL"
        );
    }

    #[test]
    fn sqlite_and_postgres_keep_rules_defaults() {
        for backend in [DbBackend::Sqlite, DbBackend::Postgres] {
            assert!(template_schema_sql(backend).contains("rules_json TEXT NOT NULL DEFAULT '{}'"));
            assert!(add_rules_column_sql(backend).contains("NOT NULL DEFAULT '{}'"));
        }
    }

    #[tokio::test]
    #[ignore = "requires a new disposable MySQL database in TGDOWN_TEST_DATABASE_URL"]
    async fn mysql_schema_initialization_and_legacy_rules_upgrade() {
        use super::TgDownloadTemplateModel;
        use sea_orm::{ConnectOptions, ConnectionTrait, Database, EntityTrait, Statement};

        let uri = std::env::var("TGDOWN_TEST_DATABASE_URL").expect("test database URL is required");
        let mut options = ConnectOptions::new(uri);
        options
            .max_connections(1)
            .min_connections(1)
            .sqlx_logging(false);
        let db = Database::connect(options).await.unwrap();
        let name: String = db
            .query_one_raw(Statement::from_string(
                DbBackend::MySql,
                "SELECT DATABASE() AS name",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "name")
            .unwrap();
        assert!(
            name.starts_with("tgdown_schema_test_"),
            "a disposable test database is required"
        );
        let count: i64 = db
            .query_one_raw(Statement::from_string(DbBackend::MySql,
                "SELECT CAST(COUNT(*) AS SIGNED) AS total FROM information_schema.tables WHERE table_schema = DATABASE()"))
            .await.unwrap().unwrap().try_get("", "total").unwrap();
        assert_eq!(count, 0, "the test database must be empty");
        db.execute_unprepared("SET SESSION sql_mode = 'STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION'")
            .await.unwrap();
        crate::model::tg::schema::ensure_schema_on(&db)
            .await
            .unwrap();
        crate::model::tg::schema::ensure_schema_on(&db)
            .await
            .unwrap();
        use crate::model::tg::entity::{tg_account, tg_app_config, tg_bot_chat, tg_proxy_config};
        assert!(tg_account::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .is_empty());
        assert!(tg_app_config::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .is_empty());
        assert!(tg_bot_chat::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .is_empty());
        assert!(tg_proxy_config::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .is_empty());

        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        db.execute_unprepared("INSERT INTO tg_download_template (id,name,initial_limit,download_order,media_types,caption_keywords,rules_json) VALUES (1,'test',10,'desc','','','{}')")
            .await.unwrap();
        // Exercise non-null dates through the same entity decoder used by save().
        db.execute_unprepared(
            "ALTER TABLE tg_download_template MODIFY COLUMN created_at TIMESTAMP(6) NULL",
        )
        .await
        .unwrap();
        db.execute_unprepared("UPDATE tg_download_template SET created_at = '2026-01-02 03:04:05.123456' WHERE id = 1")
            .await.unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        let template = super::tg_download_template::Entity::find_by_id(1_i64)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            template
                .created_at
                .unwrap()
                .format("%Y-%m-%d %H:%M:%S%.6f")
                .to_string(),
            "2026-01-02 03:04:05.123456"
        );
        db.execute_unprepared("ALTER TABLE tg_download_template DROP COLUMN rules_json")
            .await
            .unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::MySql,
                "SELECT rules_json FROM tg_download_template WHERE id = 1",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<String>("", "rules_json").unwrap(), "{}");
        // Simulate a migration interrupted after adding a nullable column.
        db.execute_unprepared(
            "ALTER TABLE tg_download_template MODIFY COLUMN rules_json TEXT NULL",
        )
        .await
        .unwrap();
        db.execute_unprepared("UPDATE tg_download_template SET rules_json = NULL WHERE id = 1")
            .await
            .unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        db.execute_unprepared(
            "UPDATE tg_download_template SET rules_json = '{\"version\":1}' WHERE id = 1",
        )
        .await
        .unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::MySql,
                "SELECT rules_json FROM tg_download_template WHERE id = 1",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.try_get::<String>("", "rules_json").unwrap(),
            r#"{"version":1}"#
        );
        let row = db.query_one_raw(Statement::from_string(DbBackend::MySql,
            "SELECT IS_NULLABLE AS nullable FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = 'tg_download_template' AND column_name = 'rules_json'"))
            .await.unwrap().unwrap();
        assert_eq!(row.try_get::<String>("", "nullable").unwrap(), "NO");
        // Upgrade an existing NOT NULL TEXT column too, without losing the row.
        db.execute_unprepared(
            "ALTER TABLE tg_download_template MODIFY COLUMN rules_json TEXT NOT NULL",
        )
        .await
        .unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        let large = serde_json::json!({"caption_template":"图🌠".repeat(12000)}).to_string();
        assert!(large.len() > 65535);
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::MySql,
            "UPDATE tg_download_template SET rules_json = ? WHERE id = 1",
            [large.clone().into()],
        ))
        .await
        .unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        let saved = super::tg_download_template::Entity::find_by_id(1_i64)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.rules_json, large);
        use crate::model::tg::model::mtg_keyword_library::TgKeywordLibraryModel;
        TgKeywordLibraryModel::ensure_table_on(&db).await.unwrap();
        // Simulate the older TIMESTAMP schema and ensure list decoding works.
        db.execute_unprepared("ALTER TABLE tg_download_keyword_library MODIFY COLUMN created_at TIMESTAMP NULL, MODIFY COLUMN updated_at TIMESTAMP NULL")
            .await.unwrap();
        db.execute_unprepared("INSERT INTO tg_download_keyword_library (id,name,keywords,created_at,updated_at) VALUES (1,'test','[\"keyword\"]','2026-01-02 03:04:05','2026-01-02 03:05:06'),(2,'null dates','[]',NULL,NULL)")
            .await.unwrap();
        TgKeywordLibraryModel::ensure_table_on(&db).await.unwrap();
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::MySql,
                "SELECT * FROM tg_download_keyword_library ORDER BY id",
            ))
            .await
            .unwrap();
        let library = TgKeywordLibraryModel::row_to_dto(&rows[0]).unwrap();
        assert_eq!(library.created_at, "2026-01-02 03:04:05");
        assert_eq!(library.updated_at, "2026-01-02 03:05:06");
        assert_eq!(library.keywords, vec!["keyword"]);
        let library = TgKeywordLibraryModel::row_to_dto(&rows[1]).unwrap();
        assert!(library.created_at.is_empty() && library.updated_at.is_empty());
        crate::model::tg::download_persistence::verify_mysql_snapshots(&db).await;
        db.close().await.unwrap();
    }
}
