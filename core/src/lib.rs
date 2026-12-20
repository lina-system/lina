#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

/// The version this build reports: `--version`, the status read and the app (docs/development/versioning.md).
pub const VERSION: &str = env!("LINA_VERSION");

pub mod adapters;
pub mod application;
pub mod artifacts;
pub mod channels;
pub mod forge;
pub mod goals;
pub mod memory;
pub mod permissions;
pub mod platform;
pub mod store;
pub mod talk;
pub mod world;

pub use adapters::{push, serve, wire};
pub(crate) use adapters::tools;
pub use application::evaluation::{grade, voice};
pub use application::intake;
pub(crate) use application::services;
pub(crate) use application::sessions::{host, prompt};
pub use application::upkeep::removal;
pub use lina_storage::large_files;
pub use platform::assets::{kits, skills};
pub(crate) use platform::assets::playbook;
pub(crate) use platform::events;
pub use platform::models::{judge, model};
pub use platform::{nodes, outgoing, scheduler, settings, views};
pub(crate) use platform::{process, quoted, text};

#[cfg(feature = "test-tools")]
pub use {host::Host, tools::Tools};
pub use talk::calculate;
pub use talk::figures;
pub use tools::RESULT_MAX;
