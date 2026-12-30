// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The account file. It holds a password, so no error repeats anything from inside it.

use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use lettre::Address;
use lina_api::backend::AccountId;
use lina_api::json::Json;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};

use crate::Limits;

const MAX_FILE: u64 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encryption {
    /// From the first byte.
    Implicit,
    /// After a plain greeting, and before the password.
    StartTls,
    /// Only on this machine.
    None,
}

pub(crate) struct Host {
    pub(crate) name: String,
    pub(crate) port: u16,
    pub(crate) tls: Encryption,
}

/// One mail account with its password.
pub struct MailAccount {
    pub(crate) id: AccountId,
    pub(crate) sender: Address,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) smtp: Host,
    pub(crate) imap: Host,
    /// `None`: the folder that the server marks as `\Sent`.
    pub(crate) sent_folder: Option<String>,
    pub(crate) limits: Limits,
    /// Trusted besides the built-in roots. Only the tests have one.
    pub(crate) extra_root: Option<CertificateDer<'static>>,
}

impl fmt::Debug for MailAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MailAccount({})", self.id)
    }
}

impl MailAccount {
    /// Reads the account file ([format](../README.md)). Nobody but its owner may have access.
    pub fn open(path: &Path, limits: Limits) -> Result<Self, String> {
        // Only the name, because errors must not show where the owner keeps things.
        let name = path.file_name().unwrap_or_default().display();
        let text =
            read_private(path).map_err(|reason| format!("mail account file {name}: {reason}"))?;
        Self::parse(&text, limits).map_err(|reason| format!("mail account file {name}: {reason}"))
    }

    fn parse(text: &str, limits: Limits) -> Result<Self, String> {
        let json = Json::parse(text).ok_or("it is not valid JSON")?;
        only(
            &json,
            &[
                "sender",
                "username",
                "password",
                "smtp",
                "imap",
                "sent_folder",
            ],
        )?;
        let sender = line(&json, "sender")?;
        // Without SMTPUTF8, which many servers lack, an address is ASCII.
        let address = address(&sender).ok_or("`sender` must be a plain mail address")?;
        let sent_folder = match json.get("sent_folder") {
            None => None,
            Some(_) => Some(line(&json, "sent_folder")?),
        };
        if sent_folder.as_ref().is_some_and(|name| !name.is_ascii()) {
            return Err("`sent_folder` must be the name as the IMAP server lists it".into());
        }
        Ok(Self {
            id: AccountId::new(sender).map_err(|_| "`sender` must be a plain mail address")?,
            sender: address,
            username: line(&json, "username")?,
            password: line(&json, "password")?,
            smtp: host(&json, "smtp")?,
            imap: host(&json, "imap")?,
            sent_folder,
            limits,
            extra_root: None,
        })
    }

    pub(crate) fn tls_config(&self) -> Arc<ClientConfig> {
        let mut roots: RootCertStore = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
        if let Some(root) = &self.extra_root {
            roots.add(root.clone()).expect("a valid test certificate");
        }
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .expect("the provider supports TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(config)
    }
}

pub(crate) fn address(text: &str) -> Option<Address> {
    text.is_ascii().then(|| text.parse().ok()).flatten()
}

fn read_private(path: &Path) -> Result<String, String> {
    let unreadable = |error: std::io::Error| format!("cannot read it: {}", error.kind());
    // Opening a pipe would wait for a writer.
    if !fs::metadata(path).map_err(unreadable)?.is_file() {
        return Err("it is not a file".into());
    }
    let file = File::open(path).map_err(unreadable)?;
    // Of the opened file, so it cannot be swapped after the check.
    let mode = file.metadata().map_err(unreadable)?.permissions().mode() & 0o7777;
    if mode & !0o600 != 0 {
        return Err(format!(
            "its permissions are {mode:04o}, but only its owner may have access (0600)"
        ));
    }
    let mut text = String::new();
    let read = file.take(MAX_FILE + 1).read_to_string(&mut text);
    if read.map_err(unreadable)? as u64 > MAX_FILE {
        return Err("it is too long".into());
    }
    Ok(text)
}

/// Every field must be known and named once, so a typing error cannot go unnoticed.
fn only(json: &Json, names: &[&str]) -> Result<(), String> {
    let Json::Object(fields) = json else {
        return Err("it must hold JSON objects".into());
    };
    for (i, (name, _)) in fields.iter().enumerate() {
        if !names.contains(&name.as_str()) {
            return Err(format!("a field is none of {}", names.join(", ")));
        }
        if fields[..i].iter().any(|(earlier, _)| earlier == name) {
            return Err(format!("`{name}` is there twice"));
        }
    }
    Ok(())
}

fn line(json: &Json, name: &str) -> Result<String, String> {
    json.get(name)
        .and_then(Json::text)
        .filter(|text| !text.trim().is_empty() && !text.contains(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| format!("`{name}` must be one line of text"))
}

fn host(json: &Json, name: &str) -> Result<Host, String> {
    let inside = |reason: String| format!("`{name}`: {reason}");
    let json = json
        .get(name)
        .ok_or_else(|| inside("it is missing".into()))?;
    only(json, &["host", "port", "tls"]).map_err(inside)?;
    let host = line(json, "host").map_err(inside)?;
    let port = match json.get("port") {
        Some(Json::Int(port)) => u16::try_from(*port).ok().filter(|port| *port != 0),
        _ => None,
    };
    let tls = match json.get("tls").and_then(Json::text) {
        Some("implicit") => Encryption::Implicit,
        Some("starttls") => Encryption::StartTls,
        // An address, because a name could lead off this machine.
        Some("none") if host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) => Encryption::None,
        Some("none") => {
            return Err(inside(
                "`tls` can be `none` only for a loopback address such as 127.0.0.1".into(),
            ));
        }
        _ => {
            return Err(inside(
                "`tls` must be `implicit`, `starttls` or `none`".into(),
            ));
        }
    };
    Ok(Host {
        name: host,
        port: port.ok_or_else(|| inside("`port` must be a port number".into()))?,
        tls,
    })
}
