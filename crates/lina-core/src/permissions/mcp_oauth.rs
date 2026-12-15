pub mod proxy;
pub mod redact;
pub mod relay;
mod replay;
pub mod ssrf;
pub mod store;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

pub use proxy::{McpOAuthProxy, ProxyRouteGrant};
pub use redact::SecretMasker;
pub use relay::{
    CompleteFlowRequest, FlowStatus, OAuthRelay, RedirectMode, StartFlowRequest, StartFlowResponse,
    StatusFlowResponse,
};
pub use ssrf::{DnsResolver, SystemDnsResolver, check_oauth_endpoint, fetch_oauth_json};
pub use store::{GrantId, GrantKey, GrantRecord, GrantStore, TokenPair, WriteHook};

pub struct McpOAuthRuntime {
    pub store: Arc<GrantStore>,
    pub proxy: Arc<McpOAuthProxy>,
    pub relay: Arc<OAuthRelay>,
}

impl McpOAuthRuntime {
    pub fn new(home: PathBuf) -> Self {
        let store = Arc::new(GrantStore::new(home));
        let proxy = Arc::new(McpOAuthProxy::new(Arc::clone(&store)));
        let relay = Arc::new(OAuthRelay::new(Arc::clone(&store), Arc::clone(&proxy)));
        Self {
            store,
            proxy,
            relay,
        }
    }
}
