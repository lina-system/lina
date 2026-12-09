//! What turns are served with: the parts of the core every turn, subagent run and refiner reaches.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use crate::forge::Git;
use crate::hooks::Hooks;
use crate::mcp::Servers;
use crate::model::{Embedding, Magpie};
use crate::shells::Shells;
use crate::store::Store;
use crate::talk::steer::Steers;
use crate::work::secrets::Vault;

/// Which tools an app turn offers. A goal turn offers the goal tools either way.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AppTools {
    /// Every app tool of `Tools::host`.
    All,
    /// `goal_open`, `todo_open`, `search` and `open`, and `secrets` when [`Services::secrets`] is some, since
    /// `--secrets <vault>` is the switch that names a vault for the check to write to.
    Cards,
}

/// What turns are served with. The fields are in name order: a part that serves turns adds its field here and its value
/// where serve builds it, so a turn takes no argument for it.
pub struct Services {
    /// Which tools an app turn offers.
    pub app_tools: AppTools,
    /// Embeds what the search and the embed refiner read.
    pub embed: Embedding,
    /// Where a proven run's files are committed, and whose inbox is checked out for the agents' file tools; None when
    /// the core has no forge.
    pub forge: Option<Arc<Git>>,
    /// The LINA home, whose credential stores the tools never read.
    pub home: PathBuf,
    /// The shell hooks of the home. No engine turn fires them.
    #[allow(dead_code, reason = "issue #115 removes hooks")]
    pub hooks: Hooks,
    pub model: Magpie,
    /// Wakes the refine loop (crate::refine) when a turn ends; nothing waits for what it does.
    pub refine: Notify,
    /// The install's vault: a task reaches it through the plan tool
    /// and the claim, and the `secrets` tool lists and writes. None answers `secrets_off`.
    pub secrets: Option<Arc<Vault>>,
    /// The MCP servers of the home. No engine turn offers their tools.
    #[allow(dead_code, reason = "issue #115 removes MCP")]
    pub servers: Servers,
    /// What the person gave each conversation for its commands. This process's memory, so a restart forgets it.
    pub shells: Shells,
    /// The messages the person sent while a turn of their conversation ran. This process's memory.
    pub steers: Steers,
    pub store: Store,
    /// The longest a tool call may hold a turn.
    pub tool_limit: Duration,
}
