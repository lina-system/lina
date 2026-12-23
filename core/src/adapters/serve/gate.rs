//! The owner-device gate and browser CORS layer: who may write through the app (`Device`) and one browser `Origin`
//! allowed on talk and events routes. Who may write is a flag of `lina-core serve`, never a setting.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, FromRequestParts, OptionalFromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::process::Command;

use super::{App, Refusal};
use crate::forge::Author;
use crate::talk::input::Client;

const WHOIS_TIMEOUT: Duration = Duration::from_secs(5);

/// Who may write, from the flags of `lina-core serve`. Device names are lower-cased, as whois's are made.
pub struct Owner {
    devices: Vec<String>,
    login: String,
    tailscale: String,
    own_user_proxy: bool,
}

/// `--owner-login` without `--owner-devices`, or the other way round: a gate that would admit nobody or anybody. It
/// names the options and never their values.
#[derive(Debug, thiserror::Error)]
#[error("--owner-login and --owner-devices go together: set both, or neither")]
pub struct HalfOwner;

impl Owner {
    /// No owner flags (a fresh install, a test): no device is the owner's, so every owner-only write is refused.
    pub fn local() -> Self {
        Self {
            devices: Vec::new(),
            login: String::new(),
            tailscale: "tailscale".into(),
            own_user_proxy: false,
        }
    }

    /// The owner's Tailscale login and the devices it writes from, both or neither.
    pub fn new(login: String, devices: Vec<String>, tailscale: String) -> Result<Self, HalfOwner> {
        if login.is_empty() != devices.is_empty() {
            return Err(HalfOwner);
        }
        Ok(Self {
            devices,
            login,
            tailscale,
            own_user_proxy: false,
        })
    }

    /// Also believes a proxy that runs as the core's own user. Any program of that user, an agent's command among
    /// them, can then name an owner device's address.
    pub fn with_own_user_proxy(mut self, believed: bool) -> Self {
        self.own_user_proxy = believed;
        self
    }

    pub(super) fn anybody(&self) -> bool {
        !self.login.is_empty()
    }

    pub(super) fn admits(&self, login: &str, device: &str) -> bool {
        self.anybody() && login == self.login && self.devices.iter().any(|name| name == device)
    }
}

pub(crate) struct Device {
    login: String,
    name: String,
}

impl Device {
    pub(super) fn by(&self) -> Value {
        json!({"kind": "app", "principal": self.login, "device": self.name})
    }

    pub(super) fn owner_identity(&self) -> String {
        format!("{}/{}", self.login, self.name)
    }

    pub(super) fn author(&self) -> Author {
        if self.login.is_empty() {
            Author::core()
        } else {
            Author {
                name: self.login.clone(),
                email: self.login.clone(),
            }
        }
    }
}

/// Behind loopback `tailscale serve`, the client is the last `X-Forwarded-For` address; non-loopback peers ignore it.
/// An agent's command also reaches the core over loopback, as the core's own user, so the address counts only from a
/// program of another user, as `tailscaled` is, unless `own_user_proxy` is set.
async fn address(parts: &Parts, own_user_proxy: bool) -> Option<IpAddr> {
    let sender = parts.extensions.get::<ConnectInfo<SocketAddr>>()?.0;
    let peer = sender.ip();
    if !peer.to_canonical().is_loopback() || !(own_user_proxy || of_another_user(sender).await) {
        return Some(peer);
    }
    let forwarded = parts
        .headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .and_then(|last| last.trim().parse().ok());
    Some(forwarded.unwrap_or(peer))
}

/// Whether the program at the local address `sender` runs as another user than this core. Only Linux can tell.
async fn of_another_user(sender: SocketAddr) -> bool {
    let mut tables = String::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        tables.push_str(&tokio::fs::read_to_string(path).await.unwrap_or_default());
    }
    // SAFETY: geteuid only returns a number.
    let own = unsafe { libc::geteuid() };
    let users = socket_users(&tables, sender);
    !users.is_empty() && users.iter().all(|user| user.is_some_and(|uid| uid != own))
}

/// The user of each socket at `local` in the kernel's TCP tables. A socket no program holds any more is `None`: the
/// kernel reports user 0 for it, so a sender that hangs up early must not pass for root.
fn socket_users(tables: &str, local: SocketAddr) -> Vec<Option<u32>> {
    let local = SocketAddr::new(local.ip().to_canonical(), local.port());
    tables
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let held = *fields.get(9)? != "0";
            (socket_address(fields[1])? == local).then(|| fields[7].parse().ok().filter(|_| held))
        })
        .collect()
}

/// `0100007F:1F90`: an address in words of the machine's byte order, then the port.
fn socket_address(text: &str) -> Option<SocketAddr> {
    let (address, port) = text.split_once(':')?;
    let bytes: Vec<u8> = (0..address.len())
        .step_by(8)
        .map(|at| u32::from_str_radix(address.get(at..at + 8)?, 16).ok())
        .collect::<Option<Vec<u32>>>()?
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
    let ip = match bytes.len() {
        4 => IpAddr::from(<[u8; 4]>::try_from(bytes).ok()?),
        16 => IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?),
        _ => return None,
    };
    Some(SocketAddr::new(
        ip.to_canonical(),
        u16::from_str_radix(port, 16).ok()?,
    ))
}

async fn whois(tailscale: &str, address: IpAddr) -> Option<(String, String)> {
    let mut cmd = Command::new(tailscale);
    cmd.args(["whois", "--json", &address.to_string()])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(WHOIS_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value: Value = serde_json::from_slice(&output.stdout).ok()?;
    let text = |ptr| {
        value
            .pointer(ptr)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let device = text("/Node/ComputedName")
        .or_else(|| text("/Node/Name").and_then(|n| n.split('.').next().filter(|l| !l.is_empty())))
        .or_else(|| text("/Node/Hostinfo/Hostname"))?;
    let login = text("/UserProfile/LoginName").unwrap_or_default();
    Some((login.to_owned(), device.to_lowercase()))
}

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
        let Some(addr) = address(parts, owner.own_user_proxy).await else {
            return Ok(None);
        };
        Ok(whois(&owner.tailscale, addr)
            .await
            .filter(|(login, device)| owner.admits(login, device))
            .map(|(login, name)| Device { login, name }))
    }
}

impl FromRequestParts<Arc<App>> for Device {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Refusal> {
        match <Self as OptionalFromRequestParts<Arc<App>>>::from_request_parts(parts, app).await {
            Ok(Some(device)) => Ok(device),
            Ok(None) | Err(_) => Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "not_owner_device",
                "this is written only from the owner's devices",
            )),
        }
    }
}

impl FromRequestParts<Arc<App>> for Client {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, _: &Arc<App>) -> Result<Self, Refusal> {
        parts
            .headers
            .get("x-lina-client")
            .and_then(|v| v.to_str().ok())
            .and_then(Client::parse)
            .ok_or_else(|| {
                let names: Vec<&str> = Client::ALL.iter().map(|c| c.as_str()).collect();
                Refusal::bad_request(
                    "unknown_client",
                    format!(
                        "the X-Lina-Client header names the client that sent this, one of {}",
                        names.join(", ")
                    ),
                )
            })
    }
}

#[derive(Clone)]
pub struct Origin(HeaderValue);

impl Origin {
    /// `http`/`https` origin in ASCII serialization with no path, query, fragment, userinfo, trailing slash, or `*`.
    pub fn parse(text: &str) -> Option<Self> {
        let url = url::Url::parse(text).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        // The Origin header is the ASCII serialization, punycode included.
        let origin = url.origin().ascii_serialization();
        (origin == text)
            .then(|| HeaderValue::from_str(&origin).ok())
            .flatten()
            .map(Self)
    }
}

fn cors_covers(path: &str) -> bool {
    if matches!(path, "/events" | "/events/ticket") {
        return true;
    }
    let Some(rest) = path.strip_prefix("/agents/") else {
        return false;
    };
    let mut parts = rest.split('/');
    matches!((parts.next(), parts.next(), parts.next(), parts.next()), (Some(agent), Some("talk"), None | Some("stop"), None) if !agent.is_empty())
}

pub(super) async fn cors_layer(
    State(origin): State<Origin>,
    request: Request,
    next: Next,
) -> Response {
    let matched = cors_covers(request.uri().path())
        && request
            .headers()
            .get(header::ORIGIN)
            .is_some_and(|s| s.as_bytes() == origin.0.as_bytes());
    if !matched {
        return next.run(request).await;
    }
    let set_origin = |res: &mut Response| {
        let h = res.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.0.clone());
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
    };
    if request.method() == Method::OPTIONS {
        // The token gate must not see a preflight. A real request still goes through that gate.
        let mut res = StatusCode::NO_CONTENT.into_response();
        set_origin(&mut res);
        let h = res.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("content-type, x-lina-token, x-lina-client"),
        );
        return res;
    }
    let mut res = next.run(request).await;
    set_origin(&mut res);
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[tokio::test]
    async fn peer_address_respects_x_forwarded_for_only_for_loopback() {
        let client: IpAddr = "100.64.0.1".parse().unwrap();
        let mapped_loopback = IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
        let non_loopback = IpAddr::V6(Ipv6Addr::from(0x2001_0db8_0000_0000_0000_0000_0000_0001));
        // Unmapping admits only 127.0.0.0/8; any other IPv4-mapped peer keeps its own address.
        let mapped_other = IpAddr::V6(Ipv4Addr::new(100, 64, 0, 9).to_ipv6_mapped());
        for (peer, xff, expected) in [
            (mapped_loopback, "203.0.113.5, 100.64.0.1", client),
            (non_loopback, "100.64.0.1", non_loopback),
            (mapped_other, "100.64.0.1", mapped_other),
        ] {
            let parts = Request::builder()
                .extension(ConnectInfo(SocketAddr::new(peer, 4000)))
                .header("x-forwarded-for", xff)
                .body(())
                .unwrap()
                .into_parts()
                .0;
            assert_eq!(address(&parts, true).await, Some(expected));
        }
    }

    #[test]
    fn a_local_sender_is_known_by_the_user_who_still_holds_its_socket() {
        let word = |bytes: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(bytes));
        let v4 = word([127, 0, 0, 1]);
        let mapped = [[0; 4], [0; 4], [0, 0, 0xff, 0xff], [127, 0, 0, 1]]
            .map(word)
            .concat();
        let row = |address: &str, port: u16, user: u32, inode: u32| {
            format!("0: {address}:{port:04X} {v4}:1F90 01 0:0 00:0 0 {user} 0 {inode} 1\n")
        };
        let table = [
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n".into(),
            row(&v4, 4001, 0, 71),
            row(&v4, 4002, 1000, 72),
            row(&mapped, 4003, 1000, 73),
            // Its program hung up: the kernel shows user 0 and no inode.
            row(&v4, 4004, 0, 0),
        ]
        .concat();
        for (port, users) in [
            (4001, vec![Some(0)]),
            (4002, vec![Some(1000)]),
            (4003, vec![Some(1000)]),
            (4004, vec![None]),
            (4005, vec![]),
        ] {
            let sender = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port);
            assert_eq!(socket_users(&table, sender), users, "{port}");
        }
    }

    #[test]
    fn only_the_owner_s_login_on_a_listed_device_writes() {
        let devices = vec!["phone".into(), "laptop".into()];
        let owner = Owner::new("owner@example.com".into(), devices, "tailscale".into()).unwrap();
        assert!(owner.anybody());
        for (login, device, admitted) in [
            ("owner@example.com", "phone", true),
            ("owner@example.com", "laptop", true),
            ("owner@example.com", "stranger", false),
            ("other@example.com", "phone", false),
            ("", "phone", false),
        ] {
            assert_eq!(owner.admits(login, device), admitted, "{login} on {device}");
        }
    }

    #[test]
    fn the_owner_s_login_and_devices_come_together_or_not_at_all() {
        let half = [
            ("owner@example.com", vec![]),
            ("", vec!["phone".to_owned()]),
        ];
        for (login, devices) in half {
            let Err(refused) = Owner::new(login.into(), devices, "tailscale".into()) else {
                panic!("{login:?} alone made a gate");
            };
            assert_eq!(
                refused.to_string(),
                "--owner-login and --owner-devices go together: set both, or neither"
            );
        }
        let none = Owner::new(String::new(), vec![], "tailscale".into()).unwrap();
        assert!(!none.anybody() && !Owner::local().anybody());
    }
}
