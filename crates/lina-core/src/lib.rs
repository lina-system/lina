/// The version this build reports: `--version`, the status read and the app (docs/versioning.md).
pub const VERSION: &str = env!("LINA_VERSION");

mod agent_folders;
pub mod artifacts;
mod events;
pub mod forge;
pub mod goals;
mod host;
pub mod large_files;
pub mod memory;
pub mod model;
pub mod permissions;
mod process;
mod prompt;
pub mod push;
mod quoted;
pub mod removal;
pub mod serve;
mod services;
pub mod settings;
pub mod skills;
pub mod store;
pub mod talk;
mod tools;
pub mod wire;
pub mod world;
