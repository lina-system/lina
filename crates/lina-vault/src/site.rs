// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The address a credential belongs to.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidSite;

impl fmt::Display for InvalidSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a site is https:// and a host, with a port if it has one")
    }
}

impl std::error::Error for InvalidSite {}

/// An `https` origin. Two sites are the same only when the whole host and the port are, so
/// `example.com` is neither `login.example.com` nor `example.com.evil.test`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site(String);

impl Site {
    /// Reads an origin such as `https://login.example.com`. A path, a user name, or a host that is
    /// not in ASCII form is refused.
    pub fn new(origin: &str) -> Result<Self, InvalidSite> {
        let origin = origin.to_ascii_lowercase();
        let rest = origin.strip_prefix("https://").ok_or(InvalidSite)?;
        let (host, port) = match rest.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (rest, None),
        };
        let label = |label: &str| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        };
        if !host.split('.').all(label) {
            return Err(InvalidSite);
        }
        let port = match port {
            None => 443,
            Some(text) if text.chars().all(|c| c.is_ascii_digit()) => {
                text.parse::<u16>().map_err(|_| InvalidSite)?
            }
            Some(_) => return Err(InvalidSite),
        };
        Ok(Self(match port {
            443 => format!("https://{host}"),
            port => format!("https://{host}:{port}"),
        }))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
