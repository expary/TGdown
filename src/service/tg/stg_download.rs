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

#[cfg(test)]
pub(super) mod tests;
