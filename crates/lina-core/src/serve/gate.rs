//! The owner-device gate: who may write through the app. A handler that takes a [`Device`] is behind it. The caller's
//! tailnet identity, from `<tailscale> whois --json <address>`, passes when its device is one of the owner's agent
//! machines (whatever its login: a tagged node such as the hub has no user login), or when it has the owner's login and
//! its device is one of the owner's devices. Any whois failure refuses. With neither agents nor a login with devices
//! nobody writes through the app. Who may write is a flag of `lina-core serve`, never a setting, so a write can never
//! change it.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, FromRequestParts, OptionalFromRequestParts};
use axum::http::StatusCode;
use axum::http::request::Parts;
use serde_json::{Value, json};
use tokio::process::Command;

use super::{App, Refusal};
use crate::forge::Author;

const WHOIS_TIMEOUT: Duration = Duration::from_secs(5);

/// Who may write, from the flags of `lina-core serve`. Device names are lower-cased, as whois's are made.
pub struct Owner {
    /// The devices of the owner's fleet that run agents: any login.
    pub agents: Vec<String>,
    /// The owner's own devices: only with the owner's login.
    pub devices: Vec<String>,
    /// The owner's tailnet login; empty when none was given.
    pub login: String,
    /// The tailscale command whois is asked through.
    pub tailscale: String,
}

impl Owner {
    /// Whether anybody may write at all, so a caller is not looked up for nothing.
    fn anybody(&self) -> bool {
        !self.agents.is_empty() || (!self.login.is_empty() && !self.devices.is_empty())
    }

    fn admits(&self, login: &str, device: &str) -> bool {
        let named = |names: &[String]| names.iter().any(|name| name == device);
        named(&self.agents)
            || (!self.login.is_empty() && login == self.login && named(&self.devices))
    }
}

/// The owner's device or agent machine a request came from.
pub(super) struct Device {
    login: String,
    name: String,
}

impl Device {
    /// The contract's `By` of a write made from this device.
    pub(super) fn by(&self) -> Value {
        json!({"kind": "app", "principal": self.login, "device": self.name})
    }

    /// Who a commit written from this device is by: the person of its login, or the core for an agent machine with
    /// no login.
    pub(super) fn author(&self) -> Author {
        if self.login.is_empty() {
            return Author::core();
        }
        Author {
            name: self.login.clone(),
            email: self.login.clone(),
        }
    }
}

fn not_owner_device() -> Refusal {
    Refusal::new(
        StatusCode::FORBIDDEN,
        "not_owner_device",
        "this is written only from the owner's devices and agent machines",
    )
}

/// The address checked. Behind the hub's own `tailscale serve` the direct peer is loopback and the device is the last
/// `X-Forwarded-For` entry (tailscale serve sets it and drops what the client sent). Any other peer's header is
/// ignored, and an entry that is not an address leaves the direct peer.
fn address(parts: &Parts) -> Option<IpAddr> {
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>()?.0.ip();
    if !peer.to_canonical().is_loopback() {
        return Some(peer);
    }
    let forwarded = parts
        .headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit(',').next())
        .and_then(|last| last.trim().parse().ok());
    Some(forwarded.unwrap_or(peer))
}

/// `(login, device)` of a tailnet address; None when tailscale cannot say.
async fn whois(tailscale: &str, address: IpAddr) -> Option<(String, String)> {
    let mut command = Command::new(tailscale);
    command
        .args(["whois", "--json", &address.to_string()])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(WHOIS_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value: Value = serde_json::from_slice(&output.stdout).ok()?;
    let text = |pointer| {
        value
            .pointer(pointer)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let device = text("/Node/ComputedName")
        .or_else(|| {
            text("/Node/Name")
                .and_then(|name| name.split('.').next().filter(|label| !label.is_empty()))
        })
        .or_else(|| text("/Node/Hostinfo/Hostname"))?;
    let login = text("/UserProfile/LoginName").unwrap_or_default();
    Some((login.to_owned(), device.to_lowercase()))
}

/// `Option<Device>` asks the gate without refusing: None when the caller may not write.
impl OptionalFromRequestParts<Arc<App>> for Device {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &Arc<App>,
    ) -> Result<Option<Self>, Infallible> {
        let owner = &app.owner;
        if !owner.anybody() {
            return Ok(None);
        }
        let Some(address) = address(parts) else {
            return Ok(None);
        };
        Ok(whois(&owner.tailscale, address)
            .await
            .filter(|(login, device)| owner.admits(login, device))
            .map(|(login, name)| Device { login, name }))
    }
}

impl FromRequestParts<Arc<App>> for Device {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Refusal> {
        let device = <Self as OptionalFromRequestParts<Arc<App>>>::from_request_parts(parts, app);
        match device.await {
            Ok(Some(device)) => Ok(device),
            Ok(None) | Err(_) => Err(not_owner_device()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    use axum::extract::ConnectInfo;
    use axum::http::Request;

    use super::address;

    fn request_parts(peer: IpAddr, forwarded: Option<&str>) -> axum::http::request::Parts {
        let mut builder = Request::builder().extension(ConnectInfo(SocketAddr::new(peer, 4000)));
        if let Some(value) = forwarded {
            builder = builder.header("x-forwarded-for", value);
        }
        builder.body(()).unwrap().into_parts().0
    }

    #[test]
    fn ipv4_mapped_loopback_peer_resolves_x_forwarded_for() {
        let mapped_loopback = IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
        let client: IpAddr = "100.64.0.1".parse().unwrap();
        let parts = request_parts(mapped_loopback, Some("203.0.113.5, 100.64.0.1"));
        assert_eq!(address(&parts), Some(client));
    }

    #[test]
    fn non_loopback_peer_ignores_x_forwarded_for() {
        let peer = IpAddr::V6(Ipv6Addr::from(0x2001_0db8_0000_0000_0000_0000_0000_0001));
        let parts = request_parts(peer, Some("100.64.0.1"));
        assert_eq!(address(&parts), Some(peer));
        // Unmapping admits only 127.0.0.0/8; any other IPv4-mapped peer keeps its own address.
        let mapped = IpAddr::V6(Ipv4Addr::new(100, 64, 0, 9).to_ipv6_mapped());
        let parts = request_parts(mapped, Some("100.64.0.1"));
        assert_eq!(address(&parts), Some(mapped));
    }
}
