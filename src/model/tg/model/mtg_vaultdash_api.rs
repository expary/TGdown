use crate::common::error::{Error, Result};
use crate::db::{DB_WRITE, GID};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::args::atg_vaultdash_api::*;
use sea_orm::{ConnectionTrait, DatabaseConnection, QueryResult, Statement, TransactionTrait};

pub struct TgVaultDashApiModel;

impl TgVaultDashApiModel {
    pub(crate) async fn ensure_table_on(db: &DatabaseConnection) -> Result<()> {
        db.execute_unprepared("CREATE TABLE IF NOT EXISTS tg_vaultdash_api (id BIGINT NOT NULL PRIMARY KEY, name VARCHAR(80) NOT NULL UNIQUE, config_json MEDIUMTEXT NOT NULL)").await?;
        Ok(())
    }

    fn decode(row: QueryResult) -> Result<TgVaultDashApiProfile> {
        let raw: String = row.try_get("", "config_json")?;
        Ok(TgVaultDashApiProfile {
            id: row.try_get("", "id")?,
            name: row.try_get("", "name")?,
            config: serde_json::from_str(&raw)
                .map_err(|_| Error::Message("入库 API 配置损坏，请重新保存".into()))?,
        })
    }

    pub(crate) async fn load_on(
        db: &impl ConnectionTrait,
        id: i64,
    ) -> Result<Option<TgVaultDashApiProfile>> {
        db.query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT id,name,config_json FROM tg_vaultdash_api WHERE id=?",
            [id.into()],
        ))
        .await?
        .map(Self::decode)
        .transpose()
    }

    pub async fn load(id: i64) -> Result<TgVaultDashApiProfile> {
        let db = DB_WRITE().await;
        Self::ensure_table_on(db).await?;
        Self::load_on(db, id).await?.ok_or_else(|| {
            Error::bad_request("所选入库 API 配置不存在，请在本地设置中配置后重新选择")
        })
    }

    pub async fn list() -> Result<Vec<TgVaultDashApiProfile>> {
        let db = DB_WRITE().await;
        Self::ensure_table_on(db).await?;
        db.query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT id,name,config_json FROM tg_vaultdash_api ORDER BY id DESC",
        ))
        .await?
        .into_iter()
        .map(Self::decode)
        .collect()
    }

    pub async fn save(arg: TgVaultDashApiSave) -> Result<TgVaultDashApiProfile> {
        let db = DB_WRITE().await;
        Self::ensure_table_on(db).await?;
        let new_id = match arg.id {
            Some(id) => id,
            None => GID().await,
        };
        Self::save_on(db, arg, new_id).await
    }

    async fn save_on(
        db: &DatabaseConnection,
        mut arg: TgVaultDashApiSave,
        new_id: i64,
    ) -> Result<TgVaultDashApiProfile> {
        arg.name = arg.name.trim().to_owned();
        arg.config.url = arg.config.url.trim().to_owned();
        arg.config.upload_key = arg.config.upload_key.trim().to_owned();
        if arg.name.is_empty() || arg.name.chars().count() > 80 {
            return Err(Error::bad_request("API 配置名称必须为 1 至 80 个字符"));
        }
        let tx = db.begin().await?;
        if let Some(id) = arg.id {
            let previous = Self::load_on(&tx, id)
                .await?
                .ok_or_else(|| Error::not_found("API 配置不存在"))?;
            if arg.config.upload_key.is_empty()
                || arg.config.upload_key == TgVaultDashApi::MASKED_KEY
            {
                arg.config.upload_key = previous.config.upload_key;
            }
        } else if arg.config.upload_key == TgVaultDashApi::MASKED_KEY {
            return Err(Error::bad_request("新增 API 配置时请填写接口密钥"));
        }
        arg.config.validate().map_err(Error::bad_request)?;
        let duplicate = tx
            .query_one_raw(Statement::from_sql_and_values(
                tx.get_database_backend(),
                "SELECT id FROM tg_vaultdash_api WHERE name=? AND id<>?",
                [arg.name.clone().into(), new_id.into()],
            ))
            .await?;
        if duplicate.is_some() {
            return Err(Error::bad_request("API 配置名称已存在"));
        }
        let config = serde_json::to_string(&arg.config)?;
        let (sql, args) = if arg.id.is_some() {
            (
                "UPDATE tg_vaultdash_api SET name=?,config_json=? WHERE id=?",
                vec![arg.name.clone().into(), config.into(), new_id.into()],
            )
        } else {
            (
                "INSERT INTO tg_vaultdash_api(name,config_json,id) VALUES(?,?,?)",
                vec![arg.name.clone().into(), config.into(), new_id.into()],
            )
        };
        tx.execute_raw(Statement::from_sql_and_values(
            tx.get_database_backend(),
            sql,
            args,
        ))
        .await?;
        tx.commit().await?;
        Ok(TgVaultDashApiProfile {
            id: new_id,
            name: arg.name,
            config: arg.config,
        })
    }

    pub async fn delete(id: i64) -> Result<String> {
        let db = DB_WRITE().await;
        Self::ensure_table_on(db).await?;
        Self::delete_on(db, id).await
    }

    async fn delete_on(db: &DatabaseConnection, id: i64) -> Result<String> {
        let tx = db.begin().await?;
        let templates = tx
            .query_all_raw(Statement::from_string(
                tx.get_database_backend(),
                "SELECT rules_json FROM tg_download_template",
            ))
            .await?;
        for row in templates {
            let raw: String = row.try_get("", "rules_json")?;
            if serde_json::from_str::<TgTemplateRules>(&raw)
                .is_ok_and(|rules| rules.vaultdash_enabled && rules.vaultdash_api_id == Some(id))
            {
                return Err(Error::bad_request(
                    "该 API 正被任务模板使用，请先更换模板中的 API 或关闭入库开关",
                ));
            }
        }
        let result = tx
            .execute_raw(Statement::from_sql_and_values(
                tx.get_database_backend(),
                "DELETE FROM tg_vaultdash_api WHERE id=?",
                [id.into()],
            ))
            .await?;
        if result.rows_affected() == 0 {
            return Err(Error::not_found("API 配置不存在"));
        }
        tx.commit().await?;
        Ok("已删除".into())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use sea_orm::Database;

    fn request(name: &str, key: &str, warehouse_id: u64) -> TgVaultDashApiSave {
        TgVaultDashApiSave {
            id: None,
            name: name.into(),
            config: TgVaultDashApi {
                warehouse_id,
                upload_key: key.into(),
                ..Default::default()
            },
        }
    }

    #[tokio::test]
    async fn vaultdash_multiple_profiles_keep_keys_isolated_and_preserve_masked_edits() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        TgVaultDashApiModel::ensure_table_on(&db).await.unwrap();
        let a = TgVaultDashApiModel::save_on(&db, request("A", "test-key-a", 23), 101)
            .await
            .unwrap();
        let b = TgVaultDashApiModel::save_on(&db, request("B", "test-key-b", 45), 102)
            .await
            .unwrap();
        assert!(!serde_json::to_string(&a.clone().masked())
            .unwrap()
            .contains("test-key-a"));
        let mut edit = request("A edited", TgVaultDashApi::MASKED_KEY, 23);
        edit.id = Some(a.id);
        TgVaultDashApiModel::save_on(&db, edit, a.id).await.unwrap();
        assert_eq!(
            TgVaultDashApiModel::load_on(&db, a.id)
                .await
                .unwrap()
                .unwrap()
                .config
                .upload_key,
            "test-key-a"
        );
        assert_eq!(
            TgVaultDashApiModel::load_on(&db, b.id)
                .await
                .unwrap()
                .unwrap()
                .config
                .upload_key,
            "test-key-b"
        );
        let duplicate =
            TgVaultDashApiModel::save_on(&db, request("B", "test-key-c", 23), 103).await;
        assert!(duplicate.is_err());
        let masked_new =
            TgVaultDashApiModel::save_on(&db, request("C", TgVaultDashApi::MASKED_KEY, 23), 104)
                .await;
        assert!(masked_new.is_err());
    }

    #[tokio::test]
    async fn vaultdash_profile_deletion_preserves_template_bindings() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        TgVaultDashApiModel::ensure_table_on(&db).await.unwrap();
        TgVaultDashApiModel::save_on(&db, request("A", "test-key-a", 23), 101)
            .await
            .unwrap();
        TgVaultDashApiModel::save_on(&db, request("B", "test-key-b", 45), 102)
            .await
            .unwrap();
        db.execute_unprepared("CREATE TABLE tg_download_template (rules_json TEXT NOT NULL)")
            .await
            .unwrap();
        let mut rules = TgTemplateRules::default();
        rules.publish_mode = "album".into();
        rules.vaultdash_enabled = true;
        rules.vaultdash_api_id = Some(101);
        db.execute_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO tg_download_template (rules_json) VALUES (?)",
            [serde_json::to_string(&rules).unwrap().into()],
        ))
        .await
        .unwrap();
        assert!(TgVaultDashApiModel::delete_on(&db, 101).await.is_err());
        assert!(TgVaultDashApiModel::load_on(&db, 101)
            .await
            .unwrap()
            .is_some());
        assert!(TgVaultDashApiModel::delete_on(&db, 102).await.is_ok());
        assert!(TgVaultDashApiModel::load_on(&db, 102)
            .await
            .unwrap()
            .is_none());
    }
}
