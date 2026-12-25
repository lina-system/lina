pub(crate) mod checks;
pub(crate) mod ending;
mod held;
pub mod proxy;
pub mod redact;
pub(crate) mod registration;
pub mod relay;
mod replay;
mod revocation;
pub mod ssrf;
pub mod store;
#[cfg(test)]
mod tests;
mod trial;

use std::path::PathBuf;
use std::sync::Arc;

pub use checks::Version;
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
    pub(crate) removal: Option<crate::store::OwnerStore>,
}

impl McpOAuthRuntime {
    pub fn new(home: PathBuf) -> Self {
        Self::from_store(GrantStore::new(home), None, None)
    }

    pub(crate) async fn serving(
        home: PathBuf,
        registry: crate::store::Store,
        owner: crate::store::OwnerStore,
        public_origin: Option<String>,
    ) -> std::io::Result<Self> {
        let mut store = GrantStore::new(home);
        store.registry = Some(crate::services::mcp::Registry(registry));
        store.recover().await?;
        Ok(Self::from_store(store, Some(owner), public_origin))
    }

    fn from_store(
        store: GrantStore,
        removal: Option<crate::store::OwnerStore>,
        public_origin: Option<String>,
    ) -> Self {
        let store = Arc::new(store);
        let proxy = Arc::new(McpOAuthProxy::new(Arc::clone(&store)));
        let relay = Arc::new(OAuthRelay::new(
            Arc::clone(&store),
            Arc::clone(&proxy),
            public_origin,
        ));
        Self {
            store,
            proxy,
            relay,
            removal,
        }
    }
}
