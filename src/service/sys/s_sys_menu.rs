use crate::model::sys::model::msys_menu::{
    MenuResp, RouteMeta, SysMenuModel, SysMenuRouterTree as SysMenuRouteTree, UserMenu,
};
use crate::service::prelude::*;
use std::collections::HashMap;

pub async fn all_router(user: UserInfo) -> impl IntoResponse {
    ApiResponse::from_result(SysMenuModel::get_menus(user.rid).await.map(menu_tree))
}

fn menu_tree(menus: Vec<MenuResp>) -> Vec<SysMenuRouteTree> {
    let mut by_parent = HashMap::<i64, Vec<SysMenuRouteTree>>::new();
    for menu in menus {
        let meta = RouteMeta {
            icon: menu.icon,
            title: menu.title.clone(),
            no_cache: menu.no_cache,
            href: menu.href,
            hidden: menu.hidden,
            active_menu: menu.active_menu,
            breadcrumb: menu.breadcrumb,
            always_show: menu.always_show,
            affix: menu.affix,
            can_to: menu.can_to,
            no_tags_view: menu.no_tags_view,
            i18nkey: menu.i18nkey,
        };
        let user_menu = UserMenu {
            meta,
            id: menu.id,
            pid: menu.pid,
            path: menu.path,
            title: menu.title.clone(),
            order: menu.order,
            redirect: menu.redirect,
            menu_type: menu.menu_type,
            status: menu.status,
            component: menu.component,
            name: menu.name,
        };
        let menu_tree = SysMenuRouteTree {
            user_menu,
            ..Default::default()
        };
        by_parent.entry(menu.pid).or_default().push(menu_tree);
    }
    // Moving the ordered children out of the map avoids cloning the full menu on every node.
    fn children(
        by_parent: &mut HashMap<i64, Vec<SysMenuRouteTree>>,
        id: i64,
    ) -> Vec<SysMenuRouteTree> {
        let mut rows = by_parent.remove(&id).unwrap_or_default();
        for row in &mut rows {
            row.children = Some(children(by_parent, row.user_menu.id));
        }
        rows
    }
    children(&mut by_parent, 0)
}
