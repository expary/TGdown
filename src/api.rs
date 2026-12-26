pub mod sys_controll;
pub mod tg;
pub mod web_path;

use axum::{Extension, Router};
use std::sync::Arc;

pub struct WebApi;

impl WebApi {
    pub fn routers() -> Router {
        let paths = sys_controll::router_sys()
            .merge(tg::router_tg())
            .final_to_path();
        let mut router = Router::new();
        // Build the permission list from the same routes that were actually mounted.
        // Old databases may still contain registrations for removed scaffold modules.
        let mut registered = Vec::new();
        for path in paths.get_last_level_paths() {
            if let Some(method) = path.method_router.clone() {
                router = router.route(&path.final_path, method);
                registered.push(path.final_path.clone());
            }
        }
        registered.sort_unstable();
        router.layer(Extension(Arc::new(registered)))
    }

    pub fn white_routers() -> Router {
        sys_controll::white_sys().merge(tg::white_tg())
    }
}
