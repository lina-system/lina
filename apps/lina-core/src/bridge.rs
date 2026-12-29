// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Keeps the Telegram bridge running next to the core.

use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::background::{Background, Ending, end};
use crate::config::Telegram;

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// After a run this long, the next pause is the first one again.
const STEADY: Duration = Duration::from_secs(60);
/// How long the bridge may take to end by itself.
const GRACE: Duration = Duration::from_secs(3);
/// A bridge that never reads its token must not hold up the end of the core.
const HANDOVER: Duration = Duration::from_secs(1);

/// Start it before anything else that runs programs: one of them could inherit the end of the
/// connection that this process holds, and the bridge would then outlive a killed core.
///
/// The core hides `bot_token` in every answer. The bridge gets this value and not the file, which
/// can hold another one by now.
pub fn start(
    telegram: Telegram,
    bot_token: String,
    core: &str,
    core_token_file: &Path,
) -> io::Result<Background> {
    let mut command = Command::new(&telegram.program);
    // Everyone can read the arguments, so no secret is among them.
    command
        .arg("--exit-with-stdin")
        .args(["--core", core, "--core-token-file"])
        .arg(core_token_file)
        .args(["--bot-token-file", "-"])
        .args(["--owner", &telegram.owner.to_string(), "--offset-file"])
        .arg(&telegram.offset_file);
    for (flag, value) in [
        ("--language", &telegram.language),
        ("--utc-offset", &telegram.utc_offset),
        ("--bot-api", &telegram.bot_api),
    ] {
        if let Some(value) = value {
            command.args([flag, value]);
        }
    }
    command
        .env_clear()
        .stdout(Stdio::null())
        // Ctrl-C in a terminal reaches the core alone, which then ends the bridge.
        .process_group(0);
    // One connection for every run, so that a restart does not open a new one beside the collectors.
    let (input, held) = UnixStream::pair()?;
    held.set_write_timeout(Some(HANDOVER))?;
    let run = move |mut held: &UnixStream| {
        let input = OwnedFd::from(input.try_clone()?);
        let child = command.stdin(input).spawn()?;
        if let Err(error) = writeln!(held, "{bot_token}") {
            end(child, Duration::ZERO);
            return Err(error);
        }
        Ok(child)
    };
    Ok(Background::start(move |ending| keep(run, held, ending)))
}

fn keep(mut run: impl FnMut(&UnixStream) -> io::Result<Child>, held: UnixStream, ending: &Ending) {
    let mut pause = FIRST_PAUSE;
    loop {
        let begun = Instant::now();
        let what = match run(&held) {
            Ok(mut child) => match ending.exit(&mut child, Duration::MAX) {
                Some(status) => format!("ended ({status})"),
                None => {
                    drop(held);
                    return end(child, GRACE);
                }
            },
            Err(error) => format!("did not start ({error})"),
        };
        if begun.elapsed() >= STEADY {
            pause = FIRST_PAUSE;
        }
        // A closed standard error must not end the restarts.
        let _ = writeln!(
            io::stderr(),
            "lina-core: the Telegram bridge {what}. Next start in {} s.",
            pause.as_secs()
        );
        if ending.within(pause) {
            return;
        }
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}
