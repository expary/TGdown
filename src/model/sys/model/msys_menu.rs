pub use super::args::asys_menu::*;
pub use super::entity::sys_menu::{self, ActiveModel, Model as SysMenuModel};
use super::entity::sys_role_menu;
use crate::model::prelude::*;

impl SysMenuModel {
    /// Keep the Telegram settings entry as one page while preserving the
    /// existing feature components behind its tabs. This is idempotent so
    /// older databases are upgraded automatically on application startup.
    pub async fn normalize_tg_download_menu() -> Result<()> {
        let db = DB_WRITE().await;
        let parent = match sys_menu::Entity::find()
            .filter(sys_menu::Column::Name.eq("TgDownload"))
            .one(db)
            .await?
        {
            Some(parent) => parent,
            None => {
                new_tg_menu(
                    GID().await,
                    0,
                    "TgDownload",
                    "TG 下载",
                    "/tg-download",
                    "#",
                    10,
                )
                .insert(db)
                .await?
            }
        };
        let settings = sys_menu::Entity::find()
            .filter(sys_menu::Column::Pid.eq(parent.id))
            .filter(sys_menu::Column::Name.is_in(["TgAppConfig", "TgAccountSettings"]))
            .one(db)
            .await?;
        let settings_id = match settings {
            Some(settings) => settings.id,
            None => {
                new_tg_menu(
                    GID().await,
                    parent.id,
                    "TgAccountSettings",
                    "账号设置",
                    "account-settings",
                    "views/Tg/AccountSettings/AccountSettings",
                    0,
                )
                .insert(db)
                .await?
                .id
            }
        };
        for menu_id in [parent.id, settings_id] {
            if sys_role_menu::Entity::find_by_id((1_i64, menu_id))
                .one(db)
                .await?
                .is_none()
            {
                sys_role_menu::Entity::insert(sys_role_menu::ActiveModel {
                    role_id: Set(1),
                    menu_id: Set(menu_id),
                })
                .exec(db)
                .await?;
            }
        }

        if let Some(app_menu) = sys_menu::Entity::find()
            .filter(sys_menu::Column::Pid.eq(parent.id))
            .filter(sys_menu::Column::Name.eq("TgAppConfig"))
            .one(db)
            .await?
        {
            let mut active: ActiveModel = app_menu.into();
            active.title = Set("账号设置".to_string());
            active.name = Set(Some("TgAccountSettings".to_string()));
            active.path = Set(Some("account-settings".to_string()));
            active.component = Set(Some("views/Tg/AccountSettings/AccountSettings".to_string()));
            active.order = Set(0);
            active.hidden = Set("0".to_string());
            active.updated_at = Set(Some(Local::now().naive_local()));
            active.update(db).await?;
        }

        sys_menu::Entity::update_many()
            .col_expr(sys_menu::Column::Hidden, Expr::value("1"))
            .col_expr(
                sys_menu::Column::UpdatedAt,
                Expr::value(Local::now().naive_local()),
            )
            .filter(sys_menu::Column::Pid.eq(parent.id))
            .filter(sys_menu::Column::Name.is_in(["TgUser", "TgBot", "TgProxy"]))
            .exec(db)
            .await?;

        let media_id = 7600000000000000006_i64;
        if sys_menu::Entity::find_by_id(media_id)
            .one(db)
            .await?
            .is_none()
        {
            let now = Local::now().naive_local();
            sys_menu::Entity::insert(ActiveModel {
                id: Set(media_id),
                name: Set(Some("TgDownloadMedia".to_string())),
                title: Set("媒体下载".to_string()),
                pid: Set(parent.id),
                order: Set(1),
                path: Set(Some("download".to_string())),
                component: Set(Some("views/Tg/Download/Download".to_string())),
                menu_type: Set("C".to_string()),
                hidden: Set("0".to_string()),
                status: Set("0".to_string()),
                no_cache: Set("0".to_string()),
                active_menu: Set("0".to_string()),
                always_show: Set("0".to_string()),
                breadcrumb: Set("1".to_string()),
                affix: Set("0".to_string()),
                no_tags_view: Set("0".to_string()),
                can_to: Set("0".to_string()),
                icon: Set(Some("#".to_string())),
                created_at: Set(Some(now)),
                updated_at: Set(Some(now)),
                ..Default::default()
            })
            .exec(db)
            .await?;
        }
        let role_id = 1_i64;
        if sys_role_menu::Entity::find_by_id((role_id, media_id))
            .one(db)
            .await?
            .is_none()
        {
            sys_role_menu::Entity::insert(sys_role_menu::ActiveModel {
                role_id: Set(role_id),
                menu_id: Set(media_id),
            })
            .exec(db)
            .await?;
        }

        let templates_id = 7600000000000000007_i64;
        if sys_menu::Entity::find_by_id(templates_id)
            .one(db)
            .await?
            .is_none()
        {
            let now = Local::now().naive_local();
            sys_menu::Entity::insert(ActiveModel {
                id: Set(templates_id),
                name: Set(Some("TgDownloadTemplates".to_string())),
                title: Set("任务模板".to_string()),
                pid: Set(parent.id),
                order: Set(2),
                path: Set(Some("download-templates".to_string())),
                component: Set(Some(
                    "views/Tg/DownloadTemplates/DownloadTemplates".to_string(),
                )),
                menu_type: Set("C".to_string()),
                hidden: Set("0".to_string()),
                status: Set("0".to_string()),
                no_cache: Set("0".to_string()),
                active_menu: Set("0".to_string()),
                always_show: Set("0".to_string()),
                breadcrumb: Set("1".to_string()),
                affix: Set("0".to_string()),
                no_tags_view: Set("0".to_string()),
                can_to: Set("0".to_string()),
                icon: Set(Some("#".to_string())),
                created_at: Set(Some(now)),
                updated_at: Set(Some(now)),
                ..Default::default()
            })
            .exec(db)
            .await?;
        }
        if sys_role_menu::Entity::find_by_id((role_id, templates_id))
            .one(db)
            .await?
            .is_none()
        {
            sys_role_menu::Entity::insert(sys_role_menu::ActiveModel {
                role_id: Set(role_id),
                menu_id: Set(templates_id),
            })
            .exec(db)
            .await?;
        }

        if let Some(template_menu) = sys_menu::Entity::find_by_id(templates_id).one(db).await? {
            let mut active: ActiveModel = template_menu.into();
            active.title = Set("任务模板".to_string());
            active.name = Set(Some("TgDownloadTemplates".to_string()));
            active.path = Set(Some("download-templates".to_string()));
            active.component = Set(Some(
                "views/Tg/DownloadTemplates/DownloadTemplates".to_string(),
            ));
            active.order = Set(2);
            active.hidden = Set("0".to_string());
            active.status = Set("0".to_string());
            active.updated_at = Set(Some(Local::now().naive_local()));
            active.update(db).await?;
        }

        Ok(())
    }

    pub async fn get_menus(role_id: i64) -> Result<Vec<MenuResp>> {
        let db = DB().await;
        let mut rmodel = sys_menu::Entity::find()
            .filter(sys_menu::Column::DeletedAt.is_null())
            .filter(sys_menu::Column::MenuType.ne("F"))
            .filter(sys_menu::Column::Status.eq("0"))
            .filter(sys_menu::Column::Path.is_in([
                "/dashboard", "analysis", "workplace", "/tg-download",
                "account-settings", "download", "download-templates",
            ]));
        if !APPCOFIG.system.super_role.contains(&role_id) {
            rmodel = rmodel.join_rev(
                JoinType::LeftJoin,
                sys_role_menu::Entity::belongs_to(sys_menu::Entity)
                    .from(sys_role_menu::Column::MenuId)
                    .to(sys_menu::Column::Id)
                    .into(),
            );
            rmodel = rmodel.filter(sys_role_menu::Column::RoleId.eq(role_id));
        }
        let res = rmodel
            .order_by(sys_menu::Column::Order, Order::Asc)
            .into_model::<MenuResp>()
            .all(db)
            .await?;
        Ok(res)
    }
}

fn new_tg_menu(
    id: i64,
    pid: i64,
    name: &str,
    title: &str,
    path: &str,
    component: &str,
    order: i32,
) -> ActiveModel {
    let now = Local::now().naive_local();
    ActiveModel {
        id: Set(id),
        pid: Set(pid),
        name: Set(Some(name.to_owned())),
        title: Set(title.to_owned()),
        path: Set(Some(path.to_owned())),
        component: Set(Some(component.to_owned())),
        menu_type: Set(if pid == 0 { "M" } else { "C" }.to_owned()),
        order: Set(order),
        hidden: Set("0".to_owned()),
        status: Set("0".to_owned()),
        no_cache: Set("0".to_owned()),
        active_menu: Set("0".to_owned()),
        always_show: Set("0".to_owned()),
        breadcrumb: Set("1".to_owned()),
        affix: Set("0".to_owned()),
        no_tags_view: Set("0".to_owned()),
        can_to: Set("0".to_owned()),
        icon: Set(Some("vi-ep:download".to_owned())),
        created_at: Set(Some(now)),
        updated_at: Set(Some(now)),
        ..Default::default()
    }
}
