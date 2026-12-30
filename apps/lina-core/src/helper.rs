// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Looks once whether LINA Helper answers the collectors that read through it.

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use lina_api::Collector;

use crate::background::{Background, Ending, end};
use crate::token::name;

const PROGRAM: &str = "lina-helperctl";
const LIMIT: Duration = Duration::from_secs(5);

/// It never starts the helper. That is the owner's app, with permissions of its own.
pub fn check(collectors: &[Collector]) -> Background {
    let programs = collectors
        .iter()
        .map(|collector| &collector.command.program);
    let programs: BTreeSet<PathBuf> = programs
        .filter(|program| program.file_name().is_some_and(|name| name == PROGRAM))
        .cloned()
        .collect();
    Background::start(move |ending| {
        for program in programs {
            if !ask(&program, ending) {
                return;
            }
        }
    })
}

/// Returns whether to go on, which the end of the core stops.
fn ask(program: &Path, ending: &Ending) -> bool {
    let child = Command::new(program)
        .arg("status")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let problem = match child {
        Err(error) => error.to_string(),
        Ok(mut child) => match ending.exit(&mut child, LIMIT) {
            Some(status) if status.success() => {
                let _ = writeln!(io::stdout(), "LINA Helper answers {}", name(program));
                return true;
            }
            Some(status) => status.to_string(),
            None => {
                end(child, Duration::ZERO);
                if ending.within(Duration::ZERO) {
                    return false;
                }
                format!("no answer within {} s", LIMIT.as_secs())
            }
        },
    };
    let _ = writeln!(
        io::stderr(),
        "warning: LINA Helper is not reachable through {} ({problem}). Open the LINA Helper app. Until then its collectors bring in nothing.",
        name(program)
    );
    true
}
