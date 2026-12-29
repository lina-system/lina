// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `lina-core up`: the local demo with the Telegram bridge, the mail account and the collectors of its config.

use std::io::{self, Read};
use std::os::unix::net::UnixStream;

use lina_api::backend::{ChannelStore, MemoryChannels};
use lina_api::{Collectors, Secrets};
use lina_mail::{Limits, MailAccount};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::low_level::pipe;

use crate::config::Config;
use crate::{bridge, demo, helper, token};

pub fn run(config: Config) -> Result<(), String> {
    let bot_token = config
        .telegram
        .as_ref()
        .map(|telegram| token::read_secret(&telegram.bot_token_file))
        .transpose()?;
    let mail = config
        .mail
        .map(|file| MailAccount::open(&file, Limits::default()))
        .transpose()?;
    let secrets = mail.iter().flat_map(MailAccount::secrets);
    let secrets = Secrets::new(secrets.chain(bot_token.clone()));
    let mut channels = MemoryChannels::default();
    for exclusion in config.excluded {
        channels
            .exclude(exclusion)
            .map_err(|fault| fault.to_string())?;
    }
    let mut signals =
        end_signals().map_err(|error| format!("cannot listen for signals: {error}"))?;

    // Dropped in reverse: the plugins end first, then the bridge, then the server.
    let server = demo::start(
        &config.listen,
        &config.token_file,
        secrets,
        channels.clone(),
        mail,
    )?;
    let core = format!("http://{}/api/lina", server.addr());
    let _bridge = config
        .telegram
        .zip(bot_token)
        .map(|(telegram, token)| bridge::start(telegram, token, &core, &config.token_file))
        .transpose()
        .map_err(|error| format!("cannot start the Telegram bridge: {error}"))?;
    let _collectors = Collectors::start(Box::new(channels), config.collectors.clone())
        .map_err(|error| format!("cannot start the collectors: {error}"))?;
    let _helper = helper::check(&config.collectors);

    signals
        .read_exact(&mut [0])
        .map_err(|error| format!("cannot wait for a signal: {error}"))
}

/// Gets a byte for each signal that asks this process to end.
fn end_signals() -> io::Result<UnixStream> {
    let (signals, sender) = UnixStream::pair()?;
    for signal in [SIGHUP, SIGINT, SIGTERM] {
        pipe::register(signal, sender.try_clone()?)?;
    }
    Ok(signals)
}
