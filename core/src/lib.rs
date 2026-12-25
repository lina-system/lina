#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

/// The version this build reports: `--version`, the status read and the app (docs/development/versioning.md).
pub const VERSION: &str = env!("LINA_VERSION");

pub mod adapters;
pub mod application;
pub mod artifacts;
pub mod capture;
pub mod channels;
pub mod forge;
pub mod goals;
pub mod memory;
pub mod permissions;
pub mod platform;
pub mod store;
pub mod talk;
pub mod world;

pub(crate) use adapters::tools;
pub use adapters::{push, serve, wire};
pub use application::evaluation::{grade, review, voice};
pub use application::intake;
pub(crate) use application::services;
pub(crate) use application::sessions::{host, prompt};
pub use application::upkeep::{self, backup, removal, withdrawals};
pub use lina_storage::{http_client, large_files};
pub(crate) use platform::assets::playbook;
pub use platform::assets::{kits, scenarios, skills};
pub(crate) use platform::events;
pub use platform::models::{judge, model, quota};
pub use platform::{
    crypto, day, nodes, outgoing, panics, scheduler, settings, storage_results, views,
};
pub(crate) use platform::{process, quoted, text};

pub use talk::calculate;
pub use talk::figures;
pub use tools::RESULT_MAX;
#[cfg(feature = "test-tools")]
pub use {
    host::{CallDispatch, Host},
    tools::Tools,
};
