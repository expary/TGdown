use crate::common::error::{Error, Result};
use crate::model::prelude::*;
use crate::model::tg::args::atg_keyword_library::*;
use chrono::Local;
use sea_orm::{ConnectionTrait, DbBackend, QueryResult, Statement};

pub struct TgKeywordLibraryModel;

impl TgKeywordLibraryModel {
    async fn ensure_table() -> Result<()> {
        Self::ensure_table_on(DB_WRITE().await).await
    }

    pub(crate) async fn ensure_table_on(db: &DatabaseConnection) -> Result<()> {
        db.execute_unprepared(&crate::model::tg::schema::datetime_schema_sql(
            db.get_database_backend(),
            "CREATE TABLE IF NOT EXISTS tg_download_keyword_library (\
                id BIGINT NOT NULL PRIMARY KEY,\
                name VARCHAR(80) NOT NULL,\
                keywords TEXT NOT NULL,\
                created_at TIMESTAMP NULL,\
                updated_at TIMESTAMP NULL\
            )",
        ))
        .await?;
        crate::model::tg::schema::ensure_mysql_datetime_columns(db, "tg_download_keyword_library")
            .await?;
        Ok(())
    }

    pub(crate) fn row_to_dto(row: &QueryResult) -> Result<TgKeywordLibrary> {
        let keywords_json: String = row.try_get("", "keywords")?;
        let id = row.try_get("", "id")?;
        Ok(TgKeywordLibrary {
            id,
            name: row.try_get("", "name")?,
            keywords: decode_keywords(id, &keywords_json)?,
            created_at: row
                .try_get::<Option<DateTime>>("", "created_at")?
                .map(|value| value.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default(),
            updated_at: row
                .try_get::<Option<DateTime>>("", "updated_at")?
                .map(|value| value.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default(),
        })
    }

    pub async fn list() -> Result<Vec<TgKeywordLibrary>> {
        Self::ensure_table().await?;
        let db = DB_WRITE().await;
        let rows = db
            .query_all_raw(Statement::from_string(
                db.get_database_backend(),
                "SELECT id, name, keywords, created_at, updated_at FROM tg_download_keyword_library ORDER BY updated_at DESC",
            ))
            .await?;
        rows.iter().map(Self::row_to_dto).collect()
    }

    /// Keep transport/storage failures separate from an invalid reference so
    /// a broken library can disable only the templates that use it.
    pub(super) async fn read_on(
        db: &impl ConnectionTrait,
        id: i64,
        lock: bool,
    ) -> Result<std::result::Result<Vec<String>, String>> {
        let backend = db.get_database_backend();
        if lock && backend == DbBackend::Sqlite {
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE tg_download_keyword_library SET id=id WHERE id=?",
                [id.into()],
            ))
            .await?;
        }
        let param = if backend == DbBackend::Postgres {
            "$1"
        } else {
            "?"
        };
        let suffix = if lock && backend != DbBackend::Sqlite {
            " FOR UPDATE"
        } else {
            ""
        };
        let row = db
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                format!(
                    "SELECT keywords FROM tg_download_keyword_library WHERE id={param}{suffix}"
                ),
                [id.into()],
            ))
            .await?;
        let Some(row) = row else {
            return Ok(Err(format!(
                "关键词词库 {id} 不存在，请编辑模板并重新选择词库"
            )));
        };
        let json: String = row.try_get("", "keywords")?;
        Ok(decode_keywords(id, &json).map_err(|e| e.to_string()))
    }

    pub async fn save(arg: TgKeywordLibrarySave) -> Result<TgKeywordLibrary> {
        Self::ensure_table().await?;
        arg.validate()
            .map_err(|error| Error::bad_request(format!("词库校验失败: {error}")))?;
        let name = arg.name.trim().to_string();
        if name.is_empty() {
            return Err(Error::bad_request("词库名称不能为空"));
        }
        let keywords = arg
            .keywords
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if keywords.is_empty() {
            return Err(Error::bad_request("词库至少需要一个有效关键词"));
        }
        if keywords.iter().any(|value| value.chars().count() > 100) {
            return Err(Error::bad_request("单个词库关键词最多 100 个字符"));
        }
        let keywords_json = serde_json::to_string(&keywords)
            .map_err(|error| Error::Message(format!("序列化关键词词库失败: {error}")))?;
        let now = Local::now().naive_local().to_string();
        let db = DB_WRITE().await;
        let id = arg.id.unwrap_or_else(|| 0);
        let id = if id > 0 {
            let statement = Statement::from_sql_and_values(
                db.get_database_backend(),
                match db.get_database_backend() {
                    DbBackend::Postgres => "UPDATE tg_download_keyword_library SET name = $1, keywords = $2, updated_at = $3 WHERE id = $4",
                    _ => "UPDATE tg_download_keyword_library SET name = ?, keywords = ?, updated_at = ? WHERE id = ?",
                },
                [name.clone().into(), keywords_json.clone().into(), now.clone().into(), id.into()],
            );
            let result = db.execute_raw(statement).await?;
            if result.rows_affected() == 0 {
                return Err(Error::not_found("关键词词库不存在"));
            }
            id
        } else {
            let new_id = GID().await;
            let statement = match db.get_database_backend() {
                DbBackend::Postgres => Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "INSERT INTO tg_download_keyword_library (id,name,keywords,created_at,updated_at) VALUES ($1,$2,$3,$4,$4)",
                    [new_id.into(), name.clone().into(), keywords_json.clone().into(), now.clone().into()],
                ),
                backend => Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO tg_download_keyword_library (id,name,keywords,created_at,updated_at) VALUES (?,?,?,?,?)",
                    [new_id.into(), name.clone().into(), keywords_json.clone().into(), now.clone().into(), now.clone().into()],
                ),
            };
            db.execute_raw(statement).await?;
            new_id
        };
        Ok(TgKeywordLibrary {
            id,
            name,
            keywords,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn delete(id: i64) -> Result<()> {
        Self::ensure_table().await?;
        let db = DB_WRITE().await;
        super::mtg_download_template::TgDownloadTemplateModel::ensure_table_on(db).await?;
        Self::delete_on(db, id).await
    }
    pub(super) async fn delete_on(db: &DatabaseConnection, id: i64) -> Result<()> {
        use crate::model::tg::entity::tg_download_template::{Column as C, Entity};
        let tx = db.begin().await?;
        // Use the same library row lock as template saves. Inspect one page at a
        // time; already frozen task snapshots don't depend on the library row.
        Self::read_on(&tx, id, true)
            .await?
            .map_err(Error::bad_request)?;
        let mut cursor = None;
        loop {
            let mut find = Entity::find()
                .select_only()
                .columns([C::Id, C::Name, C::RulesJson])
                .order_by_asc(C::Id)
                .limit(32);
            if let Some(last) = cursor {
                find = find.filter(C::Id.gt(last));
            }
            let rows = find.into_tuple::<(i64, String, String)>().all(&tx).await?;
            if rows.is_empty() {
                break;
            }
            for (key, name, json) in rows {
                cursor = Some(key);
                let rules =
                    super::mtg_download_template::decode_rules(key, &json).map_err(|_| {
                        Error::conflict(format!(
                            "模板「{name}」规则损坏，无法确认词库引用，请先修复该模板"
                        ))
                    })?;
                if rules.keyword_library_id == Some(id) {
                    return Err(Error::conflict(format!(
                        "词库仍被模板「{name}」引用，请先在模板中更换或解除关联"
                    )));
                }
            }
        }
        let db = &tx;
        let statement = Statement::from_sql_and_values(
            db.get_database_backend(),
            match db.get_database_backend() {
                DbBackend::Postgres => "DELETE FROM tg_download_keyword_library WHERE id = $1",
                _ => "DELETE FROM tg_download_keyword_library WHERE id = ?",
            },
            [id.into()],
        );
        let result = db.execute_raw(statement).await?;
        if result.rows_affected() == 0 {
            return Err(Error::not_found("关键词词库不存在"));
        }
        tx.commit().await?;
        Ok(())
    }
}

fn decode_keywords(id: i64, json: &str) -> Result<Vec<String>> {
    serde_json::from_str(json).map_err(|_| {
        Error::Message(format!(
            "词库 {id} 的关键词无法读取，请修复原始配置后再使用"
        ))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn invalid_keyword_json_never_disables_filtering() {
        for raw in ["", "[", "null", "{}", "[1]"] {
            assert!(super::decode_keywords(1, raw).is_err());
        }
        assert_eq!(
            super::decode_keywords(2, r#"["过滤词"]"#).unwrap(),
            ["过滤词"]
        );
        assert!(super::decode_keywords(3, "[]").unwrap().is_empty());
    }
}
