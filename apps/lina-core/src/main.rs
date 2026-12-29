// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The core cannot serve anyone until Psyche is connected: Psyche owns migration
//! execution, the live registry and the runtime. `up --config FILE` and `--local-demo` show the app API
//! over a scripted runtime, and `chat` is a terminal client for it.

mod chat;
mod demo;
mod token;

use lina_psyche_bridge::{LinaDomain, ProductSchemaRegistry, product_schemas};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct OfflineRegistry {
    schemas: BTreeMap<String, Vec<String>>,
}

impl ProductSchemaRegistry for OfflineRegistry {
    type Extension = BTreeMap<String, Vec<String>>;
    type Error = &'static str;

    fn register(&mut self, schemas: Self::Extension) -> Result<(), Self::Error> {
        if schemas.len() != 7 {
            return Err("expected seven LINA product schemas");
        }
        for domain in LinaDomain::ALL {
            let history = schemas
                .get(&domain.product_namespace())
                .ok_or("missing LINA schema")?;
            if history.is_empty() || history.iter().any(|sql| sql.trim().is_empty()) {
                return Err("empty LINA migration history");
            }
        }
        self.schemas = schemas;
        Ok(())
    }
}

const NOT_CONNECTED: &str = "lina-core is not connected yet. Psyche is required to serve requests. Use --self-check for offline diagnostics or --local-demo to try the app API without a model.";
const DEMO_USAGE: &str = "usage: lina-core --local-demo [--listen ADDRESS] [--token-file PATH]";
const UP_USAGE: &str = "usage: lina-core up --config FILE (local demo without Psyche). Use one setting per line: listen=127.0.0.1:7420 and token_file=state/token";
const CHAT_USAGE: &str = "usage: lina-core chat --server URL [--token-file PATH]";

#[derive(Default)]
struct Options {
    address: Option<String>,
    token_file: Option<PathBuf>,
}

impl Options {
    /// `address` is the command's option for where it listens or connects.
    fn parse(args: &[OsString], address: &str, usage: &str) -> Result<Self, String> {
        let mut options = Self::default();
        for pair in args.chunks(2) {
            let [name, value] = pair else {
                return Err(usage.into());
            };
            let repeated = if name == address {
                let value = value.to_str().ok_or(usage)?.to_owned();
                options.address.replace(value).is_some()
            } else if name == "--token-file" {
                options.token_file.replace(value.into()).is_some()
            } else {
                return Err(usage.into());
            };
            if repeated {
                return Err(usage.into());
            }
        }
        Ok(options)
    }

    fn from_config(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let mut options = Self::default();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let invalid = || {
                format!(
                    "{}:{}: invalid or repeated setting. {UP_USAGE}",
                    path.display(),
                    index + 1
                )
            };
            let (name, value) = line.split_once('=').ok_or_else(invalid)?;
            let value = value.trim();
            if value.is_empty() {
                return Err(invalid());
            }
            match name.trim() {
                "listen" if options.address.is_none() => options.address = Some(value.into()),
                "token_file" if options.token_file.is_none() => {
                    options.token_file = Some(path.parent().unwrap_or(Path::new("")).join(value));
                }
                _ => return Err(invalid()),
            }
        }
        if options.token_file.is_none() {
            return Err(format!("missing token_file. {UP_USAGE}"));
        }
        Ok(options)
    }

    fn serve(self) -> Result<(), String> {
        let listen = self.address.as_deref().unwrap_or("127.0.0.1:7420");
        demo::serve(listen, &self.token_file()?)
    }

    fn token_file(&self) -> Result<PathBuf, String> {
        self.token_file
            .clone()
            .map_or_else(demo::default_token_file, Ok)
    }
}

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|arg| arg.to_str()) {
        Some("--self-check") if args.len() == 1 => self_check().map_err(Into::into),
        Some("up") => match &args[1..] {
            [flag, path] if flag == "--config" => Options::from_config(Path::new(path))?.serve(),
            _ => Err(UP_USAGE.into()),
        },
        Some("--local-demo") => Options::parse(&args[1..], "--listen", DEMO_USAGE)?.serve(),
        Some("chat") => {
            let options = Options::parse(&args[1..], "--server", CHAT_USAGE)?;
            let server = options.address.as_deref().ok_or(CHAT_USAGE)?;
            chat::run(server, &options.token_file()?)
        }
        _ => Err(NOT_CONNECTED.into()),
    }
}

fn self_check() -> Result<(), &'static str> {
    let mut registry = OfflineRegistry::default();
    registry.register(product_schemas())?;
    lina_api::LinaCoreService::default().check_assembly()?;
    println!(
        "lina-core offline self-check passed ({} schemas registered in memory, app API assembled)",
        registry.schemas.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_namespace_or_empty_history_leaves_the_registry_empty() {
        let mut registry = OfflineRegistry::default();
        for key in ["unrelated".to_owned(), LinaDomain::Talk.product_namespace()] {
            let mut schemas = product_schemas();
            schemas.remove(&LinaDomain::Talk.product_namespace());
            schemas.insert(key, vec![]);
            assert!(registry.register(schemas).is_err());
            assert!(registry.schemas.is_empty());
        }
    }
}
