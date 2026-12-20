#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

/// The version this build reports: `--version`, the status read and the app (docs/development/versioning.md).
pub const VERSION: &str = env!("LINA_VERSION");

pub mod artifacts;
pub mod channels;
mod events;
pub mod forge;
pub mod goals;
pub mod grade;
mod host;
#[cfg(feature = "test-tools")]
pub use {host::Host, tools::Tools};
pub mod intake;
pub mod judge;
pub mod kits;
pub use lina_storage::large_files;
pub mod memory;
pub mod model;
pub mod nodes;
pub mod outgoing;
pub mod permissions;
mod playbook;
mod process;
mod prompt;
pub mod push;
mod quoted;
pub mod removal;
pub mod scheduler;
pub mod serve;
mod services;
pub mod settings;
pub mod skills;
pub mod store;
pub mod talk;
pub use talk::calculate;
pub use talk::figures;
mod text;
mod tools;
pub use tools::RESULT_MAX;
pub mod views;
pub mod voice;
pub mod wire;
pub mod world;
