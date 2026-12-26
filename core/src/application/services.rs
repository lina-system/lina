use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

pub(crate) mod mcp;

use crate::application::context::Provider as WorldStateProvider;
use crate::forge::Git;
use crate::model::{Embedding, Magpie};
use crate::permissions::mcp_oauth::McpOAuthRuntime;
use crate::permissions::secrets::Vault;
use crate::store::Store;
use crate::talk::background::Background;
use crate::talk::presend::Boundary as PreSendBoundary;
use crate::talk::running::Running;
use crate::talk::shells::Shells;
use crate::talk::steer::Steers;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AppTools {
    All,
    Cards,
}

pub struct Services {
    pub app_tools: AppTools,
    pub background: Background,
    pub briefing: crate::memory::briefing::Options,
    pub embed: Embedding,
    pub forge: Option<Arc<Git>>,
    pub home: PathBuf,
    /// Wakes `application::inner_life` when a turn ends.
    pub inner_life: Notify,
    pub learned_findings: bool,
    pub mcp_oauth: Option<Arc<McpOAuthRuntime>>,
    pub model: Magpie,
    pub presend: Arc<dyn PreSendBoundary>,
    pub refine: Notify,
    pub running: Running,
    pub secrets: Option<Arc<Vault>>,
    pub shells: Shells,
    pub steers: Steers,
    pub store: Store,
    pub summary_claims: crate::memory::refine::summary::Claims,
    pub tool_limit: Duration,
    pub world_state: Arc<dyn WorldStateProvider>,
}
