// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `up --config FILE` runs the core on Psyche's runtime and PostgreSQL. `--local-demo` shows the same
//! app API over a scripted runtime, and `chat` is a terminal client for both. `worker` makes this
//! machine work for a core.

mod background;
mod bridge;
mod chat;
mod config;
mod demo;
mod helper;
mod mail;
mod token;
mod up;
mod worker;

use config::Config;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: lina-core up --config FILE | --local-demo | chat --server URL | worker join|run | --self-check. apps/lina-core/README.md explains each";
const DEMO_USAGE: &str =
    "usage: lina-core --local-demo [--config FILE | [--listen ADDRESS] [--token-file PATH]]";
const UP_USAGE: &str =
    "usage: lina-core up --config FILE [--new-ledger]. apps/lina-core/README.md lists the settings";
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

    fn serve(self) -> Result<(), String> {
        let listen = self.address.as_deref().unwrap_or(config::DEMO_LISTEN);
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
            [flag, path, rest @ ..]
                if flag == "--config" && (rest.is_empty() || rest == ["--new-ledger"]) =>
            {
                let (config, core) = Config::core(Path::new(path))?;
                up::core(config, core, !rest.is_empty())
            }
            _ => Err(UP_USAGE.into()),
        },
        Some("--local-demo") => match &args[1..] {
            [flag, path] if flag == "--config" => up::demo(Config::demo(Path::new(path))?),
            options => Options::parse(options, "--listen", DEMO_USAGE)?.serve(),
        },
        Some("chat") => {
            let options = Options::parse(&args[1..], "--server", CHAT_USAGE)?;
            let server = options.address.as_deref().ok_or(CHAT_USAGE)?;
            chat::run(server, &options.token_file()?)
        }
        Some("worker") => worker::command(&args[1..]),
        _ => Err(USAGE.into()),
    }
}

fn self_check() -> Result<(), &'static str> {
    lina_api::LinaCoreService::default().check_assembly()?;
    println!(
        "lina-core offline self-check passed ({} schemas registered in memory, app API assembled)",
        lina_psyche_bridge::product_schemas().len()
    );
    Ok(())
}
