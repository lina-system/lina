//! What a run may send out through its node's gate (ARCHITECTURE.md, nodes and workers; lina#619).
//! A request that fetches passes. A request that sends goes only to the core, the model gateway
//! and the hosts the run's kit declared; any other send is asked of Permissions through the core.
//! `lina-node` does the I/O; the destination rules live here.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::kits;
use crate::permissions::{policy, redact};

/// Maximum URL target or single header value length allowed on an unlisted read before the gate
/// treats the request metadata as outbound data.
const READ_FIELD_LIMIT: usize = 256;
/// Maximum combined target and header byte count allowed on an unlisted read.
const READ_METADATA_LIMIT: usize = 1024;

/// What the claim's answer gives a run that is held to the gate (contracts/openapi/platform-node.yaml, `Outbound`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Outbound {
    /// The model gateway's address as the run reaches it, when distinct from the core's origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The large-file store's address when distinct from the core's origin (e.g. external S3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
    /// The hosts the run's kit declared, each a name as [`declared`] reads it.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Write operations declared by a pinned private kit; omitted for bundled kits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Vec<kits::Write>>,
}

/// One place a request goes: its scheme, its host in the canonical form the URL parser writes, and its port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub https: bool,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unheld {
    #[error("\"{0}\" is not a host name a kit may declare")]
    Declared(String),
    #[error("the {0} address is not an http or https address")]
    Address(&'static str),
}

/// A request's host the gate does not read as a destination: it carries a user, a path, or ends in a dot.
#[derive(Debug, PartialEq, Eq)]
pub struct Unnamed;

/// The core's answer to a send that is not listed (`POST /runs/{run}/sends`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Allow,
    Refuse,
}

/// The outcome recorded for each send in the node's outbound log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Listed,
    Allowed,
    Refused,
}

/// What the gate does with a request before it connects anywhere.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It fetches: it passes, and no line is kept.
    Read,
    /// It sends to a service of the core or matches a declared, card-free operation.
    Listed,
    Act(&'static str),
    Unsupported,
    /// It sends anywhere else: the core is asked, and no answer is refuse.
    Ask,
}

/// A declared host: HTTPS on port 443 of exactly that name. Uses the kit manifest's host parser
/// so the gate and manifests agree on valid host names.
pub fn declared(text: &str) -> Result<Origin, Unheld> {
    let parsed = kits::Host::parse(text).map_err(|_| Unheld::Declared(text.to_owned()))?;
    Ok(Origin {
        https: true,
        host: parsed.as_str().to_owned(),
        port: 443,
    })
}

impl Origin {
    /// The origin of an http or https address.
    pub fn of(address: &str) -> Option<Self> {
        let url = Url::parse(address).ok()?;
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        Some(Self {
            https,
            host: url.host_str()?.to_owned(),
            port: url.port_or_known_default()?,
        })
    }

    /// The destination a request names by its scheme and authority (`host` or `host:port`).
    /// A final dot is rejected so it cannot alias a declared name.
    pub fn asked(https: bool, authority: &str) -> Result<Self, Unnamed> {
        let scheme = if https { "https" } else { "http" };
        let url = Url::parse(&format!("{scheme}://{authority}/")).map_err(|_| Unnamed)?;
        let origin = Self::of(url.as_str()).ok_or(Unnamed)?;
        let plain = url.username().is_empty() && url.password().is_none() && url.path() == "/";
        if !plain || origin.host.ends_with('.') {
            return Err(Unnamed);
        }
        Ok(origin)
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = if self.https { "https" } else { "http" };
        write!(f, "{scheme}://{}:{}", self.host, self.port)
    }
}

/// Standard HTTP headers that carry client negotiation or caching state rather than worker data.
fn safe_read_header(name: &str, value: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "host"
        | "user-agent"
        | "accept"
        | "accept-encoding"
        | "accept-language"
        | "accept-charset"
        | "cache-control"
        | "pragma"
        | "if-none-match"
        | "if-modified-since"
        | "if-range"
        | "range"
        | "connection"
        | "proxy-connection"
        | "te"
        | "upgrade-insecure-requests"
        | "dnt"
        | "sec-fetch-dest"
        | "sec-fetch-mode"
        | "sec-fetch-site"
        | "sec-fetch-user"
        | "sec-ch-ua"
        | "sec-ch-ua-mobile"
        | "sec-ch-ua-platform" => true,
        "content-length" => value.trim() == "0",
        _ => false,
    }
}

/// Byte length of request metadata (target plus header names and values) for audit and limits.
pub fn metadata_bytes(target: &str, headers: &[(&str, &str)]) -> u64 {
    let mut total = target.len();
    for (name, value) in headers {
        total = total.saturating_add(name.len()).saturating_add(value.len());
    }
    u64::try_from(total).unwrap_or(u64::MAX)
}

/// Whether a body-free read to an unlisted host carries potential outbound data in its target
/// (query string, oversized path, or redactable secret pattern) or headers (non-standard header,
/// oversized value, or redactable secret pattern).
pub fn read_carries_data(target: &str, headers: &[(&str, &str)]) -> bool {
    if target.contains('?') || target.len() > READ_FIELD_LIMIT {
        return true;
    }
    if redact::file_content(target, false) != target {
        return true;
    }
    let mut total = target.len();
    for &(name, value) in headers {
        if !safe_read_header(name, value) || value.len() > READ_FIELD_LIMIT {
            return true;
        }
        if redact::file_content(value, false) != value {
            return true;
        }
        total = total.saturating_add(name.len()).saturating_add(value.len());
        if total > READ_METADATA_LIMIT {
            return true;
        }
    }
    false
}

/// Whether a request sends: it has a body, or its method is not one that only fetches.
pub fn sends(method: &str, body: bool) -> bool {
    body || !matches!(method, "GET" | "HEAD" | "OPTIONS")
}

/// Whether a host is public as it is written, before anyone looks it up.
pub fn public_name(host: &str) -> bool {
    Host::parse(host).is_ok_and(|h| {
        let h = match &h {
            Host::Domain(name) => Host::Domain(name.as_str()),
            Host::Ipv4(ip) => Host::Ipv4(*ip),
            Host::Ipv6(ip) => Host::Ipv6(*ip),
        };
        !policy::private_host(&h)
    })
}

/// Whether a host is public by its name and at every address it resolves to. The gate connects
/// only to the addresses it judged here.
pub fn public(host: &str, at: &[IpAddr]) -> bool {
    public_name(host) && !at.is_empty() && !at.iter().any(|ip| policy::private_ip(*ip))
}

/// The IPv4 address an IPv6 address leads to, with the same reading as [`public`].
pub fn carried_ipv4(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(_) => None,
        IpAddr::V6(ip) => policy::carried_ipv4(ip),
    }
}

/// The places one run may send to.
#[derive(Clone, Debug)]
pub struct Sends {
    core: Origin,
    model: Option<Origin>,
    files: Option<Origin>,
    declared: Vec<Origin>,
    writes: Option<Vec<kits::Write>>,
}

impl Sends {
    /// Reads what a run was given. One host that is no name refuses the whole run: a list read in
    /// part would hold the run to something its kit did not say.
    pub fn new(core: &str, given: &Outbound) -> Result<Self, Unheld> {
        let core = Origin::of(core).ok_or(Unheld::Address("core's"))?;
        let model = given
            .model
            .as_deref()
            .map(|addr| Origin::of(addr).ok_or(Unheld::Address("model gateway's")))
            .transpose()?;
        let files = given
            .files
            .as_deref()
            .map(|addr| Origin::of(addr).ok_or(Unheld::Address("large-file store's")))
            .transpose()?;
        let declared = given
            .hosts
            .iter()
            .map(|h| declared(h))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            core,
            model,
            files,
            declared,
            writes: given.writes.clone(),
        })
    }

    /// Whether the destination is the core, the model gateway, or the core's large-file store,
    /// which the node reaches where they are set to be, on this machine or its private network too.
    pub fn own(&self, to: &Origin) -> bool {
        *to == self.core || self.model.as_ref() == Some(to) || self.files.as_ref() == Some(to)
    }

    fn destination(&self, to: &Origin, sends: bool) -> Verdict {
        if !sends {
            Verdict::Read
        } else if self.own(to) || self.declared.contains(to) {
            Verdict::Listed
        } else {
            Verdict::Ask
        }
    }

    /// Classifies a full HTTP request. Body-free reads to unlisted hosts are promoted to
    /// [`Verdict::Ask`] when their URL target or headers could carry outbound data.
    pub fn verdict_request(
        &self,
        to: &Origin,
        method: &str,
        body: bool,
        target: &str,
        headers: &[(&str, &str)],
    ) -> Verdict {
        let send = sends(method, body);
        match self.destination(to, send || read_carries_data(target, headers)) {
            Verdict::Listed if !send => Verdict::Read,
            Verdict::Listed if !self.own(to) => match &self.writes {
                // Honor the pinned private kit's own write declarations without borrowing bundled kit rights.
                Some(writes) => declared_write(writes, method, target, headers),
                None => kit_write(to, method, target, headers),
            },
            verdict => verdict,
        }
    }
}

fn kit_write(to: &Origin, method: &str, target: &str, headers: &[(&str, &str)]) -> Verdict {
    kit_write_in(kits::bundled(), to, method, target, headers)
}

fn kit_write_in(
    bundled: &[kits::Manifest],
    to: &Origin,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> Verdict {
    // The claim names hosts. Never combine rights when more than one kit names a host.
    let mut kits = bundled
        .iter()
        .filter(|kit| kit.outbound.iter().any(|h| h.as_str() == to.host));
    let Some(kit) = kits.next() else {
        return Verdict::Unsupported;
    };
    if kits.next().is_some() {
        return Verdict::Unsupported;
    }
    declared_write(&kit.writes, method, target, headers)
}

fn declared_write(
    writes: &[kits::Write],
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> Verdict {
    use kits::Write;

    if method != "POST" {
        return Verdict::Unsupported;
    }
    let mut host = false;
    let mut length = false;
    for &(name, value) in headers {
        match name.to_ascii_lowercase().as_str() {
            "host" if !host => host = true,
            "content-length" if !length && value.bytes().all(|b| b.is_ascii_digit()) => {
                length = true
            }
            "accept" | "accept-encoding" | "authorization" | "content-type" | "cookie"
            | "connection" | "user-agent" | "expect" => {}
            _ => return Verdict::Unsupported,
        }
    }
    match target {
        "/upload" if writes.contains(&Write::Upload) => Verdict::Listed,
        "/mail" if writes.contains(&Write::MailSend) => Verdict::Act("mail_send"),
        "/messages" if writes.contains(&Write::MessageSend) => Verdict::Act("message_send"),
        "/orders" if writes.contains(&Write::OrderPlace) => Verdict::Act("order_place"),
        _ => Verdict::Unsupported,
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    fn sends_of(hosts: &[&str]) -> Sends {
        let given = Outbound {
            model: Some("http://127.0.0.1:3425/v1".into()),
            files: Some("http://127.0.0.1:9000".into()),
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            writes: None,
        };
        Sends::new("https://core.example.net", &given).unwrap()
    }

    #[test]
    fn a_declared_host_is_a_public_name_and_nothing_else() {
        for (text, name) in [
            ("api.example.com", "api.example.com"), ("API.Example.COM", "api.example.com"), ("a-b.example.io", "a-b.example.io"),
            ("xn--bcher-kva.example", "xn--bcher-kva.example"), ("example.a1", "example.a1"),
        ] {
            assert_eq!(declared(text), Ok(Origin { https: true, host: name.into(), port: 443 }), "{text}");
        }
        let long_label = format!("{}.example.com", "a".repeat(64));
        let long_name = format!("{}.com", ["a".repeat(63).as_str(); 4].join("."));
        for text in [
            "example", "localhost", "a.localhost", "printer.local", "db.internal", "10.0.0.1", "8.8.8.8", "1.0x7f", "[::1]", "::1",
            "*.example.com", "example.com:8443", "http://example.com", "https://example.com", "user@example.com",
            "example.com/path", "example.com.", "", " example.com", "exa mple.com", "_dmarc.example.com", "-a.example.com",
            "a..example.com", ".example.com", "rental.123", "xn--a.example", long_label.as_str(), long_name.as_str(),
        ] {
            assert_eq!(declared(text), Err(Unheld::Declared(text.to_owned())), "{text}");
        }
        assert_eq!(long_name.len(), 259);
        assert!(declared(&format!("{}.com", ["a".repeat(61).as_str(); 4].join("."))).is_ok());
    }

    #[test]
    fn one_host_that_is_no_name_refuses_the_whole_list() {
        let given = Outbound { model: Some("http://127.0.0.1:3425".into()), files: None, hosts: vec!["api.example.com".into(), "*.example.com".into()], writes: None };
        assert_eq!(Sends::new("https://core.example.net", &given).unwrap_err(), Unheld::Declared("*.example.com".into()));
        let given = Outbound { model: Some("file:///model".into()), files: None, hosts: Vec::new(), writes: None };
        assert_eq!(Sends::new("https://core.example.net", &given).unwrap_err(), Unheld::Address("model gateway's"));
        let given = Outbound { model: None, files: Some("file:///bucket".into()), hosts: Vec::new(), writes: None };
        assert_eq!(Sends::new("https://core.example.net", &given).unwrap_err(), Unheld::Address("large-file store's"));
        let given = Outbound { model: None, files: None, hosts: Vec::new(), writes: None };
        assert!(Sends::new("https://core.example.net", &given).is_ok());
    }

    #[test]
    fn a_request_names_its_destination_in_one_form_and_a_final_dot_or_a_user_names_none() {
        let to = |https, authority| Origin::asked(https, authority);
        assert_eq!(to(true, "API.Example.com"), Ok(Origin { https: true, host: "api.example.com".into(), port: 443 }));
        assert_eq!(to(true, "api.example.com:443"), to(true, "api.example.com"));
        assert_eq!(to(false, "example.com"), Ok(Origin { https: false, host: "example.com".into(), port: 80 }));
        assert_eq!(to(false, "0x7f.1:8080"), Ok(Origin { https: false, host: "127.0.0.1".into(), port: 8080 }));
        for authority in ["api.example.com.", "api.example.com.:443", "user@api.example.com", "user:pw@api.example.com", "api.example.com/x", "", "a b"] {
            assert_eq!(to(true, authority), Err(Unnamed), "{authority}");
        }
    }

    #[test]
    fn a_fetch_passes_and_a_send_is_listed_only_at_the_core_the_model_gateway_and_a_declared_host() {
        let sends = sends_of(&["api.example.com"]);
        let https = |authority| Origin::asked(true, authority).unwrap();
        let http = |authority| Origin::asked(false, authority).unwrap();
        for (to, verdict) in [
            (https("api.example.com"), Verdict::Listed), (https("core.example.net"), Verdict::Listed), (http("127.0.0.1:3425"), Verdict::Listed),
            (https("other.example.com"), Verdict::Ask), (https("sub.api.example.com"), Verdict::Ask),
            (https("api.example.com:8443"), Verdict::Ask), (http("api.example.com"), Verdict::Ask), (http("api.example.com:443"), Verdict::Ask),
            (http("127.0.0.1:3426"), Verdict::Ask), (https("127.0.0.1:3425"), Verdict::Ask), (http("core.example.net"), Verdict::Ask),
        ] {
            assert_eq!(sends.destination(&to, true), verdict, "{to:?}");
            assert_eq!(sends.destination(&to, false), Verdict::Read, "{to:?}");
        }
        assert!(sends.own(&http("127.0.0.1:3425")) && sends.own(&https("core.example.net")) && !sends.own(&https("api.example.com")));
    }

    #[test]
    fn a_request_sends_when_it_has_a_body_or_its_method_does_more_than_fetch() {
        for (method, body, expected) in [
            ("GET", false, false), ("HEAD", false, false), ("OPTIONS", false, false), ("GET", true, true),
            ("POST", false, true), ("POST", true, true), ("PUT", true, true), ("DELETE", false, true), ("PATCH", true, true), ("get", false, true),
        ] {
            assert_eq!(sends(method, body), expected, "{method} {body}");
        }
    }

    #[test]
    fn a_host_is_public_only_by_its_name_and_every_address() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        assert!(public("example.com", &[ip("93.184.215.14"), ip("2606:2800:21f:cb07:6820:80da:af6b:8b2c")]));
        assert!(public("93.184.215.14", &[ip("93.184.215.14")]));
        assert!(public("[2606:4700:4700::1111]", &[ip("2606:4700:4700::1111")]));
        // An IPv6 address that carries an IPv4 one (NAT64, 6to4) is as public as that one.
        for carried in ["64:ff9b::5db8:d70e", "2002:5db8:d70e::1", "64:ff9b:2::1"] {
            assert!(public("example.com", &[ip(carried)]), "{carried}");
        }
        for carried in ["64:ff9b::a00:1", "64:ff9b::a9fe:a9fe", "64:ff9b::7f00:1", "64:ff9b:1::5db8:d70e", "64:ff9b:1:ffff::1", "2002:a00:1::", "2002:c0a8:101::1", "::ffff:0:7f00:1", "2001::80ff:fffe"] {
            assert!(!public("example.com", &[ip(carried)]), "{carried}");
            assert!(!public_name(&format!("[{carried}]")), "{carried}");
        }
        // This network (0.0.0.0/8), and the deprecated IPv4-compatible and site-local addresses.
        for old in ["0.0.0.127", "0.1.2.3", "::ffff:0.0.0.127", "::7f00:1", "::5db8:d70e", "fec0::1", "feff::1"] {
            assert!(!public("example.com", &[ip(old)]), "{old}");
        }
        for (host, at) in [
            ("example.com", vec![ip("93.184.215.14"), ip("127.0.0.1")]), ("example.com", vec![ip("10.1.2.3")]), ("example.com", vec![ip("100.64.0.9")]),
            ("example.com", vec![ip("169.254.169.254")]), ("example.com", vec![ip("::1")]), ("example.com", vec![ip("fd00::1")]),
            ("example.com", vec![ip("::ffff:10.0.0.1")]), ("example.com", Vec::new()), ("localhost", vec![ip("93.184.215.14")]),
            ("build.internal", vec![ip("93.184.215.14")]), ("intranet", vec![ip("93.184.215.14")]), ("127.0.0.1", vec![ip("127.0.0.1")]),
        ] {
            assert!(!public(host, &at), "{host} {at:?}");
        }
    }

    #[test]
    fn unlisted_reads_with_query_or_non_standard_or_secret_metadata_must_ask() {
        let sends = sends_of(&["api.example.com"]);
        let unlisted = Origin::asked(true, "docs.example.org").unwrap();
        let listed = Origin::asked(true, "api.example.com").unwrap();
        let std_headers = [
            ("Host", "docs.example.org"),
            ("User-Agent", "curl/8.7.1"),
            ("Accept", "*/*"),
        ];

        // Plain package/doc read passes.
        assert_eq!(sends.verdict_request(&unlisted, "GET", false, "/crates/serde/1.0.0", &std_headers), Verdict::Read);
        // Query string on unlisted host asks.
        assert_eq!(sends.verdict_request(&unlisted, "GET", false, "/leak?secret=abc", &std_headers), Verdict::Ask);
        // Custom, Authorization, or Cookie headers on unlisted host ask.
        assert_eq!(sends.verdict_request(&unlisted, "GET", false, "/ok", &[("Host", "docs.example.org"), ("X-Exfil", "data")]), Verdict::Ask);
        assert_eq!(sends.verdict_request(&unlisted, "GET", false, "/ok", &[("Host", "docs.example.org"), ("Authorization", "Bearer tok")]), Verdict::Ask);
        assert_eq!(sends.verdict_request(&unlisted, "HEAD", false, "/ok", &[("Host", "docs.example.org"), ("Cookie", "sid=1")]), Verdict::Ask);
        // Redactable secret pattern in path or User-Agent asks.
        let secret_path = format!("/v1/{}", "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789");
        assert_eq!(sends.verdict_request(&unlisted, "GET", false, &secret_path, &std_headers), Verdict::Ask);
        let secret_ua = format!("agent/{}", "ghp_1234567890abcdefghijklmnopqrstuvwxyz");
        assert_eq!(sends.verdict_request(&unlisted, "GET", false, "/ok", &[("Host", "docs.example.org"), ("User-Agent", &secret_ua)]), Verdict::Ask);
        // Oversized path asks.
        let long_path = format!("/{}", "a".repeat(300));
        assert_eq!(sends.verdict_request(&unlisted, "GET", false, &long_path, &std_headers), Verdict::Ask);
        // Listed host still allows query strings and auth headers on reads.
        assert_eq!(sends.verdict_request(&listed, "GET", false, "/items?page=2", &[("Host", "api.example.com"), ("Authorization", "Bearer tok")]), Verdict::Read);
    }

    #[test]
    fn synthetic_manifests_bound_allowed_operations_and_outbound_destinations() {
        let parse_kit = |kind: &str, host: &str, writes: &str| {
            let yaml = format!(
                "kind: {kind}\n\
                 skills: {{entry: [start], listed: [], on_request: [], never: []}}\n\
                 tools: [read]\n\
                 machine: {{}}\n\
                 outbound: [{host}]\n\
                 writes: [{writes}]\n\
                 secrets: []\n\
                 spend_limit: none\n\
                 paid_tools: []\n\
                 ask_first: []\n\
                 checks: {{proof: [artifacts], judged: []}}\n\
                 result: {{artifacts: [out.txt]}}\n\
                 origin: {{source: lina, commit: lina, approval: merge, sandbox: true}}\n"
            );
            kits::parse(kind, &yaml).unwrap()
        };
        let to = Origin::asked(true, "Api.Synth.Example").unwrap();
        let headers = [("Host", "api.synth.example"), ("Content-Length", "12")];
        let none = [parse_kit("empty", "api.synth.example", "")];
        assert_eq!(kit_write_in(&none, &to, "POST", "/upload", &headers), Verdict::Unsupported);
        assert_eq!(kit_write_in(&none, &to, "POST", "/mail", &headers), Verdict::Unsupported);
        let upload = [parse_kit("up", "API.SYNTH.EXAMPLE", "upload")];
        assert_eq!(kit_write_in(&upload, &to, "POST", "/upload", &headers), Verdict::Listed);
        assert_eq!(kit_write_in(&upload, &to, "POST", "/mail", &headers), Verdict::Unsupported);
        assert_eq!(kit_write_in(&upload, &to, "DELETE", "/upload", &headers), Verdict::Unsupported);
        assert_eq!(
            kit_write_in(&upload, &to, "POST", "/upload", &[("Host", "api.synth.example"), ("X-Extra", "1")]),
            Verdict::Unsupported
        );
        let mail = [parse_kit("mail", "api.synth.example", "mail_send")];
        assert_eq!(kit_write_in(&mail, &to, "POST", "/mail", &headers), Verdict::Act("mail_send"));
        assert_eq!(kit_write_in(&mail, &to, "POST", "/upload", &headers), Verdict::Unsupported);
        let overlap = [
            parse_kit("one", "api.synth.example", "upload"),
            parse_kit("two", "api.synth.example", "mail_send"),
        ];
        assert_eq!(kit_write_in(&overlap, &to, "POST", "/upload", &headers), Verdict::Unsupported);
        assert_eq!(kit_write_in(&overlap, &to, "POST", "/mail", &headers), Verdict::Unsupported);
        let sends = sends_of(&["api.synth.example"]);
        assert_eq!(
            sends.verdict_request(&Origin::asked(true, "other.synth.example").unwrap(), "POST", true, "/upload", &headers),
            Verdict::Ask
        );
    }

    #[test]
    fn private_kit_writes_apply_only_to_its_declared_hosts_without_borrowing_bundled_rights() {
        let to = Origin::asked(true, "api.private.example").unwrap();
        let headers = [("Host", "api.private.example"), ("Content-Length", "12")];
        let private_upload = Sends::new(
            "https://core.example.net",
            &Outbound {
                hosts: vec!["api.private.example".into()],
                writes: Some(vec![kits::Write::Upload]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(private_upload.verdict_request(&to, "POST", true, "/upload", &headers), Verdict::Listed);
        assert_eq!(private_upload.verdict_request(&to, "POST", true, "/mail", &headers), Verdict::Unsupported);
        assert_eq!(
            private_upload.verdict_request(&Origin::asked(true, "other.private.example").unwrap(), "POST", true, "/upload", &headers),
            Verdict::Ask
        );
        // Even if a private kit lists the same host as a bundled kit that grants writes, empty writes denies all.
        let bundled_host = kits::bundled()
            .iter()
            .find(|kit| !kit.writes.is_empty() && !kit.outbound.is_empty())
            .and_then(|kit| kit.outbound.first())
            .map(|h| h.as_str().to_owned());
        if let Some(host) = bundled_host {
            let deny = Sends::new(
                "https://core.example.net",
                &Outbound {
                    hosts: vec![host.clone()],
                    writes: Some(Vec::new()),
                    ..Default::default()
                },
            )
            .unwrap();
            let target = Origin::asked(true, &host).unwrap();
            let hdr = [("Host", host.as_str()), ("Content-Length", "12")];
            assert_eq!(deny.verdict_request(&target, "POST", true, "/upload", &hdr), Verdict::Unsupported);
            assert_eq!(deny.verdict_request(&target, "POST", true, "/mail", &hdr), Verdict::Unsupported);
            assert_eq!(deny.verdict_request(&target, "POST", true, "/messages", &hdr), Verdict::Unsupported);
            assert_eq!(deny.verdict_request(&target, "POST", true, "/orders", &hdr), Verdict::Unsupported);
        }
    }
}
