//! SSRF protection for OAuth metadata, token, and dynamic client registration fetches.
//! When an MCP server URL is public, every OAuth endpoint must resolve exclusively to public IPs.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::time::Duration;

use reqwest::redirect::Policy;
use serde_json::Value;
use url::{Host, Url};

use crate::permissions::policy::{private_host, private_ip};

const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error)]
pub enum SsrfError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("OAuth endpoint must use https for a public MCP server")]
    InsecureScheme,
    #[error("OAuth endpoint host '{0}' is private or local")]
    PrivateHost(String),
    #[error("DNS lookup failed for '{host}': {reason}")]
    DnsFailed { host: String, reason: String },
    #[error("OAuth endpoint '{host}' resolved to private or loopback IP {ip}")]
    PrivateResolvedIp { host: String, ip: IpAddr },
    #[error("OAuth endpoint '{0}' resolved to no addresses")]
    EmptyResolution(String),
}

pub trait DnsResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send + 'a>>;
}

/// Production DNS resolver backed by `tokio::net::lookup_host`.
pub struct SystemDnsResolver;

impl DnsResolver for SystemDnsResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send + 'a>> {
        Box::pin(async move {
            let lookup = tokio::net::lookup_host((host, port));
            let addrs = tokio::time::timeout(OAUTH_HTTP_TIMEOUT, lookup)
                .await
                .map_err(|_| "address lookup timed out".to_owned())?
                .map_err(|e| e.to_string())?;
            Ok(addrs.collect())
        })
    }
}

/// Returns true when the MCP server URL itself targets a public host (not loopback/private/local).
pub fn is_public_mcp_url(mcp_url: &str) -> bool {
    let Ok(url) = Url::parse(mcp_url) else {
        return true;
    };
    match url.host() {
        Some(host) => !private_host(&host),
        None => true,
    }
}

/// Validated OAuth endpoint with pinned resolved addresses (when public SSRF enforcement applies).
#[derive(Debug)]
pub struct ValidatedEndpoint {
    pub url: Url,
    pub host: String,
    pub pinned_addrs: Vec<SocketAddr>,
}

/// Validates an OAuth metadata, token, or registration endpoint against the SSRF policy
/// for `mcp_url`. Public MCP servers reject non-HTTPS endpoints, private hostnames, and
/// any DNS resolution containing a private or loopback IP.
pub async fn check_oauth_endpoint(
    mcp_url: &str,
    endpoint_url: &str,
    resolver: &dyn DnsResolver,
) -> Result<ValidatedEndpoint, SsrfError> {
    let url = Url::parse(endpoint_url).map_err(|e| SsrfError::InvalidUrl(e.to_string()))?;
    let host_parsed = url
        .host()
        .ok_or_else(|| SsrfError::InvalidUrl("missing host".to_owned()))?;
    let host_str = url
        .host_str()
        .ok_or_else(|| SsrfError::InvalidUrl("missing host".to_owned()))?
        .to_owned();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| SsrfError::InvalidUrl("missing port".to_owned()))?;

    let enforce_public = is_public_mcp_url(mcp_url);
    if !enforce_public {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(SsrfError::InvalidUrl(
                "endpoint must use http or https".to_owned(),
            ));
        }
        return Ok(ValidatedEndpoint {
            url,
            host: host_str,
            pinned_addrs: Vec::new(),
        });
    }

    if url.scheme() != "https" {
        return Err(SsrfError::InsecureScheme);
    }

    if private_host(&host_parsed) {
        return Err(SsrfError::PrivateHost(host_str));
    }

    let addrs =
        match host_parsed {
            Host::Ipv4(v4) => {
                let ip = IpAddr::V4(v4);
                if private_ip(ip) {
                    return Err(SsrfError::PrivateResolvedIp { host: host_str, ip });
                }
                vec![SocketAddr::new(ip, port)]
            }
            Host::Ipv6(v6) => {
                let ip = IpAddr::V6(v6);
                if private_ip(ip) {
                    return Err(SsrfError::PrivateResolvedIp { host: host_str, ip });
                }
                vec![SocketAddr::new(ip, port)]
            }
            Host::Domain(_) => {
                let resolved = resolver.resolve(&host_str, port).await.map_err(|reason| {
                    SsrfError::DnsFailed {
                        host: host_str.clone(),
                        reason,
                    }
                })?;
                if resolved.is_empty() {
                    return Err(SsrfError::EmptyResolution(host_str));
                }
                for addr in &resolved {
                    if private_ip(addr.ip()) {
                        return Err(SsrfError::PrivateResolvedIp {
                            host: host_str,
                            ip: addr.ip(),
                        });
                    }
                }
                resolved
            }
        };

    Ok(ValidatedEndpoint {
        url,
        host: host_str,
        pinned_addrs: addrs,
    })
}

/// Builds a `reqwest::Client` pinned to the validated addresses with redirects disabled.
pub fn pinned_client(validated: &ValidatedEndpoint) -> Result<reqwest::Client, String> {
    let mut builder = crate::http_client::builder()
        .no_proxy()
        .timeout(OAUTH_HTTP_TIMEOUT)
        .redirect(Policy::none());
    if !validated.pinned_addrs.is_empty() {
        builder = builder.resolve_to_addrs(&validated.host, &validated.pinned_addrs);
    }
    builder.build().map_err(|e| e.to_string())
}

/// Fetches OAuth metadata or registration JSON after verifying SSRF policy.
pub async fn fetch_oauth_json(
    mcp_url: &str,
    endpoint_url: &str,
    resolver: &dyn DnsResolver,
) -> Result<Value, String> {
    let validated = check_oauth_endpoint(mcp_url, endpoint_url, resolver)
        .await
        .map_err(|e| e.to_string())?;
    let client = pinned_client(&validated)?;
    let resp = client
        .get(validated.url)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("OAuth metadata fetch returned {}", resp.status()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StaticResolver(Vec<SocketAddr>);

    impl DnsResolver for StaticResolver {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send + 'a>> {
            let addrs = self.0.clone();
            Box::pin(async move { Ok(addrs) })
        }
    }

    #[tokio::test]
    async fn public_mcp_rejects_private_and_loopback_oauth_resolutions() {
        let public_mcp = "https://mcp.example.com/v1";

        let pub_resolver = StaticResolver(vec!["93.184.215.14:443".parse().unwrap()]);
        assert!(matches!(
            check_oauth_endpoint(public_mcp, "https://localhost/token", &pub_resolver).await,
            Err(SsrfError::PrivateHost(_))
        ));
        assert!(matches!(
            check_oauth_endpoint(public_mcp, "https://127.0.0.1/token", &pub_resolver).await,
            Err(SsrfError::PrivateHost(_))
        ));
        assert!(matches!(
            check_oauth_endpoint(public_mcp, "http://auth.example.com/token", &pub_resolver).await,
            Err(SsrfError::InsecureScheme)
        ));

        for bad_ip in [
            "127.0.0.1:443",
            "10.0.0.5:443",
            "169.254.169.254:443",
            "[::1]:443",
            "[fd00::1]:443",
        ] {
            let resolver = StaticResolver(vec![
                "93.184.215.14:443".parse().unwrap(),
                bad_ip.parse().unwrap(),
            ]);
            for path in [
                ".well-known/oauth-authorization-server",
                "register",
                "token",
            ] {
                let endpoint = format!("https://auth.example.com/{path}");
                let res = check_oauth_endpoint(public_mcp, &endpoint, &resolver).await;
                assert!(
                    matches!(res, Err(SsrfError::PrivateResolvedIp { .. })),
                    "{path} accepted {bad_ip}"
                );
            }
        }

        let ok =
            check_oauth_endpoint(public_mcp, "https://auth.example.com/token", &pub_resolver).await;
        assert!(ok.is_ok());
    }

    #[tokio::test]
    async fn local_mcp_allows_loopback_oauth_endpoints() {
        let local_mcp = "http://127.0.0.1:9000/mcp";
        let resolver = StaticResolver(vec!["127.0.0.1:9001".parse().unwrap()]);
        assert!(
            check_oauth_endpoint(local_mcp, "http://127.0.0.1:9001/token", &resolver)
                .await
                .is_ok()
        );
    }
}
