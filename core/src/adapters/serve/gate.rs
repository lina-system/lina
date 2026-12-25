//! The owner-device gate and browser CORS layer: who may write through the app (`Device`) and one browser `Origin`
//! allowed on talk and events routes. Who may write is a flag of `lina-core serve`, never a setting.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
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
use crate::permissions::ask::todo::AnswerGate;
use crate::permissions::passkey::Site;
use crate::talk::input::Client;

const NOT_OWNER_DEVICE: &str = "not_owner_device";
const WHOIS_TIMEOUT: Duration = Duration::from_secs(5);

/// Who may write, from the flags of `lina-core serve`. Device names are lower-cased, as whois's are made.
pub struct Owner {
    devices: Vec<String>,
    login: String,
    tailscale: String,
    /// How many lookups failed for each address. What such a request read may be wrong, so `/events` tells that address
    /// to read again once a lookup works.
    failed: Mutex<HashMap<IpAddr, u64>>,
    /// The user id whose local programs may name the device a request comes from; unset, root's.
    local_proxy: Option<u32>,
    /// The port this core listens on.
    port: u16,
    /// Where the owner's passkeys count (lina#84). Unset, no passkey is registered or asked for.
    passkey_site: Option<Site>,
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
            failed: Mutex::default(),
            local_proxy: None,
            port: 0,
            passkey_site: None,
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
            failed: Mutex::default(),
            local_proxy: None,
            port: 0,
            passkey_site: None,
        })
    }

    /// Believes a local proxy of the user `id` instead of root's. Naming the core's own user lets any program of that
    /// user, an agent's command among them, name an owner device's address.
    pub fn with_local_proxy(mut self, id: u32) -> Self {
        self.local_proxy = Some(id);
        self
    }

    pub(super) fn listening_on(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// The user id of the local proxy this core believes, if it believes one.
    pub fn proxy_user(&self) -> Option<u32> {
        // SAFETY: geteuid only returns a number.
        proxy_user(self.local_proxy, unsafe { libc::geteuid() }, SEES_SENDERS)
    }

    /// Whether the program at the local address `sender` is that proxy.
    async fn believes(&self, sender: SocketAddr) -> bool {
        let Some(proxy) = self.proxy_user() else {
            return false;
        };
        if !SEES_SENDERS {
            return true;
        }
        let mut tables = String::new();
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            tables.push_str(&tokio::fs::read_to_string(path).await.unwrap_or_default());
        }
        sent_by(&tables, sender, self.port, proxy)
    }

    #[must_use]
    pub fn with_passkeys(self, passkey_site: Option<Site>) -> Self {
        Self {
            passkey_site,
            ..self
        }
    }

    pub(super) fn passkey_site(&self) -> Option<&Site> {
        self.passkey_site.as_ref()
    }

    pub(super) fn anybody(&self) -> bool {
        !self.login.is_empty()
    }

    pub(super) fn admits(&self, login: &str, device: &str) -> bool {
        self.anybody() && login == self.login && self.devices.iter().any(|name| name == device)
    }
}

/// What a lookup says of the device that asks.
pub(super) enum Lookup {
    Owner(Device),
    NotOwner,
    /// No owner devices are set, so no device is the owner's.
    NoOwner,
    /// The lookup failed, or nothing needed one. It opens no gate.
    Unknown,
}

impl Lookup {
    pub(super) fn device(&self) -> Option<&Device> {
        match self {
            Self::Owner(device) => Some(device),
            Self::NotOwner | Self::NoOwner | Self::Unknown => None,
        }
    }

    /// Why a card behind a gate is closed to this device, as `todo.accepts` names it.
    pub(super) fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Owner(_) => None,
            Self::NotOwner | Self::NoOwner => Some(NOT_OWNER_DEVICE),
            Self::Unknown => Some("device_unknown"),
        }
    }
}

/// Why a card behind `gate` takes no answer from the device that asks, and lets it take none back. Item reads, the answer
/// route and the reopen route all ask here.
/// With no owner devices set no device is the owner's, so only ordinary cards are answered.
pub(super) fn refusal(gate: AnswerGate, asking: &Lookup) -> Option<Refusal> {
    let request = match gate {
        AnswerGate::Anyone => return None,
        AnswerGate::Approval => "answer or reopen an approval request",
        AnswerGate::Connection => "answer or reopen a connection request",
        AnswerGate::Spending => "answer or reopen a spending request",
        AnswerGate::Resume => "answer whether a stopped goal goes on",
        AnswerGate::Act => "reopen a question that lets an act run",
    };
    let but = match asking {
        Lookup::Owner(_) => return None,
        Lookup::NotOwner => ".",
        Lookup::NoOwner => {
            ", and none is set: start lina-core serve with --owner-login and --owner-devices."
        }
        Lookup::Unknown => ". The core could not find out which device this is.",
    };
    Some(Refusal::new(
        StatusCode::FORBIDDEN,
        NOT_OWNER_DEVICE,
        format!("Only an owner device can {request}{but}"),
    ))
}

pub(crate) struct Device {
    login: String,
    name: String,
}

impl Device {
    pub(super) fn by(&self) -> Value {
        json!({"kind": "app", "principal": self.login, "device": self.name})
    }

    pub(super) fn name(&self) -> &str {
        &self.name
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
/// An agent's command also reaches the core over loopback, so the address counts only from the believed proxy.
async fn address(parts: &Parts, owner: &Owner) -> Option<IpAddr> {
    let sender = parts.extensions.get::<ConnectInfo<SocketAddr>>()?.0;
    let believed = owner.believes(sender).await;
    Some(client(parts, sender.ip(), believed))
}

fn client(parts: &Parts, peer: IpAddr, believed: bool) -> IpAddr {
    if !(believed && peer.to_canonical().is_loopback()) {
        return peer;
    }
    parts
        .headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .and_then(|last| last.trim().parse().ok())
        .unwrap_or(peer)
}

/// Whether the core can look up who holds the other end of a local connection, in `/proc/net/tcp`.
const SEES_SENDERS: bool = cfg!(target_os = "linux");

/// The `named` user, or root. A core whose `own` user is root names none by default: its agents' commands may run as
/// root too. A core that cannot see its senders believes only its own user, once named: whoever names that user already
/// trusts any local program that knows the token.
fn proxy_user(named: Option<u32>, own: u32, sees_senders: bool) -> Option<u32> {
    if !sees_senders {
        return named.filter(|id| *id == own);
    }
    named.or((own != 0).then_some(0))
}

/// Whether the kernel's TCP tables show a program of `user`, and of nobody else, at the local end `sender` of a
/// connection to `port`. A socket no program holds any more has no inode and counts as nobody's, whatever user it shows.
fn sent_by(tables: &str, sender: SocketAddr, port: u16, user: u32) -> bool {
    let sender = SocketAddr::new(sender.ip().to_canonical(), sender.port());
    let mut held = tables.lines().filter_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let inode = *fields.get(9)?;
        let ours =
            socket_address(fields[1])? == sender && socket_address(fields[2])?.port() == port;
        ours.then(|| inode != "0" && fields[7].parse() == Ok(user))
    });
    held.next()
        .is_some_and(|first| first && held.all(|other| other))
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

/// None when the lookup failed or took too long.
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

/// Where a request came from, for a handler that asks whois only when its answer depends on the device.
#[derive(Clone, Copy)]
pub(super) struct Asker(Option<IpAddr>);

impl Asker {
    /// No address is looked up with no owner devices set.
    async fn of(parts: &Parts, owner: &Owner) -> Self {
        if !owner.anybody() {
            return Self(None);
        }
        Self(address(parts, owner).await)
    }

    /// The device at this address. Each call runs whois, and none runs with no owner devices set.
    pub(super) async fn device(&self, owner: &Owner) -> Lookup {
        if !owner.anybody() {
            return Lookup::NoOwner;
        }
        let Some(address) = self.0 else {
            return Lookup::Unknown;
        };
        match whois(&owner.tailscale, address).await {
            Some((login, name)) if owner.admits(&login, &name) => {
                Lookup::Owner(Device { login, name })
            }
            Some(_) => Lookup::NotOwner,
            None => {
                let mut failed = owner.failed.lock().expect("failed lookups");
                *failed.entry(address).or_default() += 1;
                Lookup::Unknown
            }
        }
    }

    /// What this device's reads depend on, as text that changes when they have to be made again: whether it is the
    /// owner's, and how many of its lookups failed before this one. None while the lookup fails.
    pub(super) async fn rights(&self, owner: &Owner) -> Option<String> {
        // Counted before the lookup, so a read that fails during it still changes the next text.
        let failed = self.0.and_then(|a| {
            owner
                .failed
                .lock()
                .expect("failed lookups")
                .get(&a)
                .copied()
        });
        let device = match self.device(owner).await {
            Lookup::Owner(_) => "-owner",
            Lookup::NotOwner | Lookup::NoOwner => "",
            Lookup::Unknown => return None,
        };
        Some(failed.map_or_else(|| device.to_owned(), |n| format!("{device}-{n}")))
    }
}

impl FromRequestParts<Arc<App>> for Asker {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Infallible> {
        Ok(Self::of(parts, &app.owner).await)
    }
}

impl OptionalFromRequestParts<Arc<App>> for Device {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &Arc<App>,
    ) -> Result<Option<Self>, Infallible> {
        Ok(
            match Asker::of(parts, &app.owner).await.device(&app.owner).await {
                Lookup::Owner(device) => Some(device),
                Lookup::NotOwner | Lookup::NoOwner | Lookup::Unknown => None,
            },
        )
    }
}

impl FromRequestParts<Arc<App>> for Device {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Refusal> {
        match <Self as OptionalFromRequestParts<Arc<App>>>::from_request_parts(parts, app).await {
            Ok(Some(device)) => Ok(device),
            Ok(None) | Err(_) => Err(Refusal::new(
                StatusCode::FORBIDDEN,
                NOT_OWNER_DEVICE,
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

/// The `https` origin the owner's browsers open this core at. It is a flag and never read from a request's `Host`,
/// which must not choose where a provider sends a sign-in code.
pub struct PublicUrl(String);

impl PublicUrl {
    pub fn parse(text: &str) -> Option<Self> {
        (text.starts_with("https://") && Origin::parse(text).is_some())
            .then(|| Self(text.to_owned()))
    }

    pub(super) fn into_origin(self) -> String {
        self.0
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

    #[test]
    fn peer_address_respects_x_forwarded_for_only_behind_the_proxy() {
        let device: IpAddr = "100.64.0.1".parse().unwrap();
        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        for (behind_proxy, expected) in [(true, device), (false, peer)] {
            let parts = Request::builder()
                .header("x-forwarded-for", "203.0.113.5, 100.64.0.1")
                .body(())
                .unwrap()
                .into_parts()
                .0;
            assert_eq!(client(&parts, peer, behind_proxy), expected);
        }
    }

    #[test]
    fn only_a_peer_on_loopback_can_name_another_address() {
        let device: IpAddr = "100.64.0.1".parse().unwrap();
        let outside = IpAddr::V6(Ipv6Addr::from(0x2001_0db8_0000_0000_0000_0000_0000_0001));
        // Unmapping admits only 127.0.0.0/8; any other IPv4-mapped peer keeps its own address.
        let mapped = IpAddr::V6(Ipv4Addr::new(100, 64, 0, 9).to_ipv6_mapped());
        for (peer, expected) in [
            (outside, outside),
            (mapped, mapped),
            (IpAddr::V6(Ipv6Addr::LOCALHOST), device),
            (IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()), device),
        ] {
            let parts = Request::builder()
                .header("x-forwarded-for", "100.64.0.1")
                .body(())
                .unwrap()
                .into_parts()
                .0;
            assert_eq!(client(&parts, peer, true), expected);
        }
    }

    #[test]
    fn root_s_proxy_is_believed_unless_the_core_runs_as_root_or_cannot_see_its_senders() {
        for (named, own, sees_senders, believed) in [
            (None, 1000, true, Some(0)),
            (Some(1000), 1000, true, Some(1000)),
            (Some(33), 1000, true, Some(33)),
            (None, 0, true, None),
            (Some(0), 0, true, Some(0)),
            (None, 1000, false, None),
            (Some(0), 1000, false, None),
            (Some(1000), 1000, false, Some(1000)),
        ] {
            assert_eq!(proxy_user(named, own, sees_senders), believed);
        }
    }

    #[test]
    fn only_a_held_socket_of_the_named_user_on_a_connection_to_this_core_is_the_proxy() {
        const CORE: u16 = 0x1F90;
        let word = |bytes: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(bytes));
        let v4 = word([127, 0, 0, 1]);
        let mapped = [[0; 4], [0; 4], [0, 0, 0xff, 0xff], [127, 0, 0, 1]]
            .map(word)
            .concat();
        let row = |address: &str, port: u16, to: u16, user: u32, inode: u32| {
            format!("0: {address}:{port:04X} {v4}:{to:04X} 01 0:0 00:0 0 {user} 0 {inode} 1\n")
        };
        let table = [
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n".into(),
            row(&v4, 4001, CORE, 0, 71),
            row(&mapped, 4002, CORE, 0, 72),
            row(&v4, 4003, CORE, 1000, 73),
            // A subordinate id of the core's user, which a command can take without being root.
            row(&v4, 4004, CORE, 100_000, 74),
            // Its program hung up: no inode, whichever user the kernel still shows.
            row(&v4, 4005, CORE, 0, 0),
            row(&v4, 4006, CORE, 0, 76),
            row(&v4, 4006, CORE, 1000, 77),
            row(&v4, 4007, 443, 0, 78),
        ]
        .concat();
        for (port, user, proxy) in [
            (4001, 0, true),
            (4002, 0, true),
            (4003, 0, false),
            (4003, 1000, true),
            (4004, 0, false),
            (4005, 0, false),
            (4006, 0, false),
            (4007, 0, false),
            (4008, 0, false),
        ] {
            for ip in [
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
            ] {
                let sender = SocketAddr::new(ip, port);
                assert_eq!(sent_by(&table, sender, CORE, user), proxy, "{sender}");
            }
        }
    }

    #[test]
    fn a_public_url_is_a_bare_https_origin() {
        for (text, taken) in [
            ("https://core.example.org", true),
            ("https://core.example.org:8443", true),
            ("http://core.example.org", false),
            ("https://core.example.org/", false),
            ("https://core.example.org/app", false),
            ("https://user@core.example.org", false),
        ] {
            assert_eq!(PublicUrl::parse(text).is_some(), taken, "{text}");
        }
    }

    #[test]
    fn only_the_owner_s_login_on_a_listed_device_writes() {
        let devices = vec!["phone".into(), "laptop".into()];
        let owner = Owner::new("owner@example.com".into(), devices, "tailscale".into()).unwrap();
        assert!(owner.anybody());
        assert_eq!(owner.local_proxy, None, "no user is named by default");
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

    #[tokio::test]
    async fn a_lookup_that_fails_during_the_socket_s_own_changes_its_next_rights() {
        let whois = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/whois");
        let phone = vec!["phone".into()];
        let owner = Owner::new("owner@example.com".into(), phone, whois.into()).unwrap();
        let address = IpAddr::from([100, 64, 0, 1]);
        let asker = Asker(Some(address));
        // The first poll of `rights` starts its lookup; the other request's failure lands before that one ends.
        let (during, ()) = tokio::join!(asker.rights(&owner), async {
            owner.failed.lock().unwrap().insert(address, 1);
        });
        let next = asker.rights(&owner).await;
        assert_eq!(during.as_deref(), Some("-owner"));
        assert_eq!(next.as_deref(), Some("-owner-1"));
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
