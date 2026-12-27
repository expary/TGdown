//! Telegram personal identities have one source of truth, tg_account_profile.
//! Name lookups for task pages never select authentication or session data.
use super::*;
use std::collections::{BTreeSet, HashMap};

fn generated(name: &str) -> bool {
    name.trim().strip_prefix("新TG账号").is_some_and(|suffix| {
        let suffix = suffix.trim();
        !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
    })
}

pub(super) fn local_name<'a>(kind: &str, name: &'a str) -> &'a str {
    if kind == "tg" && generated(name) {
        ""
    } else {
        name.trim()
    }
}

pub(super) fn resolve(
    id: i64,
    kind: &str,
    alias: &str,
    display: Option<&str>,
    logged_in: bool,
) -> String {
    if kind == "tg" {
        if let Some(title) = display.map(str::trim).filter(|s| !s.is_empty()) {
            return title.to_owned();
        }
    }
    let alias = local_name(kind, alias);
    if !alias.is_empty() {
        return alias.to_owned();
    }
    let prefix = if kind == "bot" {
        "机器人"
    } else if logged_in {
        "TG 账号"
    } else {
        "待登录"
    };
    let digits = id.to_string();
    format!("{prefix} · {}", &digits[digits.len().saturating_sub(6)..])
}

#[derive(FromQueryResult)]
struct NameRow {
    id: i64,
    name: String,
    display_name: Option<String>,
    last_login_at: Option<DateTime>,
}

impl TgAccountModel {
    /// Remove only the old automatically generated aliases. The empty local
    /// alias is intentional, including for unlinked and logged-out accounts.
    pub(crate) async fn remove_legacy_names(db: &DatabaseConnection) -> Result<()> {
        use tg_account::Column as C;
        let mut after = None;
        loop {
            let mut query = tg_account::Entity::find()
                .select_only()
                .column(C::Id)
                .column(C::Name)
                .filter(C::AccountType.eq("tg"))
                .filter(C::Name.starts_with("新TG账号"));
            if let Some(last) = after {
                query = query.filter(C::Id.gt(last));
            }
            let batch = query
                .order_by_asc(C::Id)
                .limit(100)
                .into_tuple::<(i64, String)>()
                .all(db)
                .await?;
            if batch.is_empty() {
                break;
            }
            for (id, name) in batch {
                after = Some(id);
                if generated(&name) {
                    tg_account::Entity::update_many()
                        .col_expr(C::Name, Expr::value(""))
                        .filter(C::Id.eq(id))
                        .filter(C::AccountType.eq("tg"))
                        .filter(C::Name.eq(name))
                        .exec(db)
                        .await?;
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn task_names(
        ids: impl IntoIterator<Item = i64>,
    ) -> Result<HashMap<i64, String>> {
        let ids: Vec<_> = ids
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let Some(db) = crate::db::connected_writer() else {
            return Ok(HashMap::new());
        };
        Self::task_names_on(db, &ids).await
    }

    async fn task_names_on(db: &DatabaseConnection, ids: &[i64]) -> Result<HashMap<i64, String>> {
        use tg_account::Column as C;
        let mut names = HashMap::with_capacity(ids.len());
        for group in ids.chunks(400) {
            let rows = tg_account::Entity::find()
                .left_join(profile::Entity)
                .select_only()
                .column(C::Id)
                .column(C::Name)
                .column(C::LastLoginAt)
                .column(profile::Column::DisplayName)
                .filter(C::AccountType.eq("tg"))
                .filter(C::Id.is_in(group.iter().copied()))
                .into_model::<NameRow>()
                .all(db)
                .await?;
            for row in rows {
                names.insert(
                    row.id,
                    resolve(
                        row.id,
                        "tg",
                        &row.name,
                        row.display_name.as_deref(),
                        row.last_login_at.is_some(),
                    ),
                );
            }
        }
        Ok(names)
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::model::tg::schema::ensure_schema_on;
    use sea_orm::Database;

    fn search(name: &str) -> TgAccountSearch {
        TgAccountSearch {
            account_type: Some("tg".into()),
            name: Some(name.into()),
            status: None,
        }
    }

    #[tokio::test]
    async fn signup_placeholders_are_retired_without_overwriting_profiles_aliases_bots_or_remarks()
    {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        ensure_schema_on(&db).await.unwrap();
        db.execute_unprepared("INSERT INTO tg_account (id,account_type,name,api_id,api_hash,bot_token,phone,session_path,login_type,app_id,app_hash,status,remark) VALUES
            (1,'tg','新TG账号 1700000000001',0,'','','','one','',0,'','0','保留备注'),
            (2,'tg','新TG账号 1700000000002',0,'','','','two','',0,'','1','已停用'),
            (3,'tg','新TG账号 123',0,'','','','','',0,'','0',NULL),
            (4,'tg','新TG账号 工作',0,'','','','four','',0,'','0',NULL),
            (5,'bot','新TG账号 123',0,'','','','','',0,'','0',NULL),
            (6,'tg','别名',0,'','','','six','',0,'','0',NULL)").await.unwrap();
        db.execute_unprepared("INSERT INTO tg_account_profile(account_id,user_id,display_name) VALUES(1,101,'春风'),(2,102,'春风'),(6,106,'秋月')").await.unwrap();
        for _ in 0..2 {
            ensure_schema_on(&db).await.unwrap();
            let rows = tg_account::Entity::find()
                .order_by_asc(tg_account::Column::Id)
                .all(&db)
                .await
                .unwrap();
            assert_eq!(
                rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
                ["", "", "", "新TG账号 工作", "新TG账号 123", "别名"]
            );
            assert_eq!(rows[0].remark.as_deref(), Some("保留备注"));
            assert_eq!(rows[0].session_path, "one");
            let names = TgAccountModel::task_names_on(&db, &[1, 2, 3, 4, 5, 6, 999])
                .await
                .unwrap();
            assert_eq!(names.len(), 5);
            assert_eq!(names[&1], "春风");
            assert_eq!(names[&2], "春风");
            assert_eq!(names[&3], "待登录 · 3");
            assert_eq!(names[&4], "新TG账号 工作");
            assert_eq!(names[&6], "秋月");
            let page = TgAccountModel::list_on(&db, PageParams::default(), search(""))
                .await
                .unwrap();
            assert_eq!(page.total, 5);
            for row in &page.list {
                assert_eq!(names[&row.id], row.name);
                if row.id == 6 {
                    assert_eq!(row.local_name.as_deref(), Some("别名"));
                }
                if row.id <= 3 {
                    assert!(row.local_name.is_none());
                }
            }
            assert_eq!(
                TgAccountModel::list_on(&db, PageParams::default(), search("1700000000001"))
                    .await
                    .unwrap()
                    .total,
                0
            );
        }
        let name = "鸭".repeat(90);
        let identity = TelegramIdentity {
            user_id: 101,
            username: String::new(),
            display_name: name.clone(),
            phone: None,
        };
        TgAccountModel::save_identity_on(&db, 1, &identity, None)
            .await
            .unwrap();
        let names = TgAccountModel::task_names_on(&db, &[1, 2]).await.unwrap();
        assert_eq!(names[&1], name);
        assert_eq!(names[&2], "春风");
        let page = TgAccountModel::list_on(&db, PageParams::default(), search("鸭"))
            .await
            .unwrap();
        assert_eq!(page.list[0].name, name);
        assert_eq!(page.list[0].display_name.as_ref(), Some(&name));
    }

    #[test]
    fn old_clients_and_new_signup_requests_never_need_a_timestamp() {
        let add: TgAccountAdd = serde_json::from_str(r#"{"account_type":"tg"}"#).unwrap();
        add.validate().unwrap();
        assert!(add.name.is_empty());
        assert_eq!(local_name("tg", "新TG账号 1700000000001"), "");
        assert_eq!(local_name("tg", "工作账号 123"), "工作账号 123");
        assert_eq!(local_name("bot", "新TG账号 123"), "新TG账号 123");
        assert_eq!(
            resolve(123456789, "tg", "新TG账号 123", None, true),
            "TG 账号 · 456789"
        );
        assert_eq!(
            resolve(123456789, "tg", "旧别名", Some(" @lin "), true),
            "@lin"
        );
    }
}
