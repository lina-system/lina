// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `lina-core worker`: this machine works for a core, on this computer or on another one.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

use lina_api::backend::Fault;
use lina_psyche_bridge::worker;

use crate::{token, up};

const USAGE: &str = "usage: lina-core worker join URL --invitation-file FILE [--folder FOLDER] [--name NAME] | worker run TOOL PROGRAM [--folder FOLDER]";

struct Options<'a> {
    plain: Vec<&'a OsString>,
    folder: Option<PathBuf>,
    invitation: Option<PathBuf>,
    name: Option<String>,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [OsString]) -> Result<Self, String> {
        let mut options = Self {
            plain: vec![],
            folder: None,
            invitation: None,
            name: None,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(flag) = arg.to_str().filter(|arg| arg.starts_with("--")) else {
                options.plain.push(arg);
                continue;
            };
            let value = args.next().ok_or(USAGE)?;
            let repeated = match flag {
                "--folder" => options.folder.replace(value.into()).is_some(),
                "--invitation-file" => options.invitation.replace(value.into()).is_some(),
                "--name" => {
                    let name = value.to_str().ok_or(USAGE)?.to_owned();
                    options.name.replace(name).is_some()
                }
                _ => true,
            };
            if repeated {
                return Err(USAGE.into());
            }
        }
        Ok(options)
    }

    fn folder(&self) -> Result<PathBuf, String> {
        let usual = || {
            let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
            home.map(|home| Path::new(&home).join(".lina/worker"))
        };
        let folder = self.folder.clone().or_else(usual);
        folder.ok_or_else(|| "HOME is not set. Use --folder.".into())
    }
}

pub fn command(args: &[OsString]) -> Result<(), String> {
    let (command, args) = args.split_first().ok_or(USAGE)?;
    let options = Options::parse(args)?;
    let problem = |fault: Fault| fault.message;
    match (command.to_str(), &options.plain[..], &options.invitation) {
        (Some("join"), [url], Some(file)) => {
            let url = url.to_str().ok_or(USAGE)?;
            let invitation = token::read_secret(file)?;
            let name = options.name.as_deref().unwrap_or("worker");
            worker::join(&options.folder()?, url, &invitation, name).map_err(problem)?;
            println!("This machine has joined. Start it with: lina-core worker run TOOL PROGRAM");
            Ok(())
        }
        (Some("run"), [tool, program], None) if options.name.is_none() => {
            let tool = tool.to_str().ok_or(USAGE)?;
            let mut signals =
                up::end_signals().map_err(|error| format!("cannot listen for signals: {error}"))?;
            println!("This machine works with the tool {tool} until you stop it.");
            let quit = move || {
                let _ = signals.read_exact(&mut [0]);
            };
            worker::work(&options.folder()?, tool, Path::new(program), quit).map_err(problem)
        }
        _ => Err(USAGE.into()),
    }
}
