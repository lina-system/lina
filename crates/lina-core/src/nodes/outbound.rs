//! What a run may send out through its node's gate (ARCHITECTURE.md, nodes and workers; lina#619).
//! A request that fetches passes. A request that sends goes only to the core, the model gateway
//! and the hosts the run's kit declared; any other send is asked of Permissions through the core.
//! `lina-node` does the I/O; the destination rules live here.

use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::kits;
use crate::permissions::policy;

/// What the claim's answer gives a run that is held to the gate (docs/api/platform-node.yaml, `Outbound`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Outbound {
    /// The model gateway's address as the run reaches it, when distinct from the core's origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The hosts the run's kit declared, each a name as [`declared`] reads it.
    #[serde(default)]
    pub hosts: Vec<String>,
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
    /// It sends to the core, the model gateway or a declared host.
    Listed,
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

/// Whether a request sends: it has a body, or its method is not one that only fetches.
pub fn sends(method: &str, body: bool) -> bool {
    body || !matches!(method, "GET" | "HEAD" | "OPTIONS")
}

/// Whether a host is public by its name and at every address it resolves to. The gate connects
/// only to the addresses it judged here.
pub fn public(host: &str, at: &[IpAddr]) -> bool {
    Host::parse(host).is_ok_and(|h| {
        let h = match &h {
            Host::Domain(name) => Host::Domain(name.as_str()),
            Host::Ipv4(ip) => Host::Ipv4(*ip),
            Host::Ipv6(ip) => Host::Ipv6(*ip),
        };
        !policy::private_host(&h)
    }) && !at.is_empty()
        && !at.iter().any(|ip| policy::private_ip(*ip))
}

/// The places one run may send to.
#[derive(Clone, Debug)]
pub struct Sends {
    core: Origin,
    model: Option<Origin>,
    declared: Vec<Origin>,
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
        let declared = given
            .hosts
            .iter()
            .map(|h| declared(h))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            core,
            model,
            declared,
        })
    }

    /// Whether the destination is the core or the model gateway, which the node reaches where
    /// they are set to be, on this machine or its private network too.
    pub fn own(&self, to: &Origin) -> bool {
        *to == self.core || self.model.as_ref() == Some(to)
    }

    pub fn verdict(&self, to: &Origin, sends: bool) -> Verdict {
        if !sends {
            Verdict::Read
        } else if self.own(to) || self.declared.contains(to) {
            Verdict::Listed
        } else {
            Verdict::Ask
        }
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    fn sends_of(hosts: &[&str]) -> Sends {
        let given = Outbound {
            model: Some("http://127.0.0.1:3425/v1".into()),
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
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
        let given = Outbound { model: Some("http://127.0.0.1:3425".into()), hosts: vec!["api.example.com".into(), "*.example.com".into()] };
        assert_eq!(Sends::new("https://core.example.net", &given).unwrap_err(), Unheld::Declared("*.example.com".into()));
        let given = Outbound { model: Some("file:///model".into()), hosts: Vec::new() };
        assert_eq!(Sends::new("https://core.example.net", &given).unwrap_err(), Unheld::Address("model gateway's"));
        let given = Outbound { model: None, hosts: Vec::new() };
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
            assert_eq!(sends.verdict(&to, true), verdict, "{to:?}");
            assert_eq!(sends.verdict(&to, false), Verdict::Read, "{to:?}");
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
        for (host, at) in [
            ("example.com", vec![ip("93.184.215.14"), ip("127.0.0.1")]), ("example.com", vec![ip("10.1.2.3")]), ("example.com", vec![ip("100.64.0.9")]),
            ("example.com", vec![ip("169.254.169.254")]), ("example.com", vec![ip("::1")]), ("example.com", vec![ip("fd00::1")]),
            ("example.com", vec![ip("::ffff:10.0.0.1")]), ("example.com", Vec::new()), ("localhost", vec![ip("93.184.215.14")]),
            ("build.internal", vec![ip("93.184.215.14")]), ("intranet", vec![ip("93.184.215.14")]), ("127.0.0.1", vec![ip("127.0.0.1")]),
        ] {
            assert!(!public(host, &at), "{host} {at:?}");
        }
    }
}
