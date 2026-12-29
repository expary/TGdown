//! Download service entry points used by the router and application startup.

mod archive;
mod checkpoint;
mod commands;
mod daily;
mod delivery;
mod fetch;
mod forward;
mod http;
mod queries;
mod records;
mod recovery;
mod registry;
mod resources;
mod runner;
mod scanning;
mod source;
mod state;
mod template_sync;
pub(super) use template_sync::{save_library, save_template};
mod video_cover;

pub use http::{
    create_task, delete_task, download, pause_task, resume_task, scan, task_detail, task_list,
    task_resources,
};
pub use recovery::restore_tasks;

pub(super) async fn vaultdash_api_in_use(id: i64) -> bool {
    registry::read_all(|tasks| {
        tasks.values().any(|state| {
            state.task.rules.vaultdash_enabled
                && state.task.rules.vaultdash_api_id == Some(id)
                && (state.task.monitor || state.task.status != "completed")
        })
    })
    .await
}

#[cfg(test)]
pub(super) mod tests;
