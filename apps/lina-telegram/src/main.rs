// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Telegram bridge using the shared core protocol.

use lina_contract::{
    AgentId, ConversationId, OnceKey,
    delivery::{DeliveryLedger, Receipt, Report, Status},
};
use lina_telegram::{Bridge, Words, dispatch_due};
use std::io;
use std::path::Path;
use std::process::{self, ExitCode};
use std::thread;
use std::time::SystemTime;

const BOT_API: &str = "https://api.telegram.org";

const USAGE: &str = "usage: lina-telegram --bot-token-file <file, or - for the first line of standard input> --core <http address on this machine> \
--core-token-file <file> --owner <Telegram user id> --offset-file <file> \
[--bot-api <https address, or http address on this machine>] [--language <ko or en>] [--utc-offset <+09:00>] \
[--exit-with-stdin]";

fn self_check() -> Result<(), &'static str> {
    let mut ledger = DeliveryLedger::default();
    let report = Report {
        key: OnceKey::new("offline").unwrap(),
        conversation: ConversationId::new("check").unwrap(),
        agent: AgentId::new("check").unwrap(),
        promised_at: SystemTime::UNIX_EPOCH,
        kind: "check".into(),
        text: "ok".into(),
    };
    let mut records = 0;
    let mut alerts = 0;
    let mut dispatch = || {
        dispatch_due(
            &mut ledger,
            report.clone(),
            |_| records += 1,
            |_| alerts += 1,
        )
    };
    let first = dispatch().ok_or("missing notification")?;
    if dispatch().is_some()
        || records != 1
        || alerts != 1
        || !ledger.reconcile(&first, Receipt::Received)
        || ledger.status(&report.key) != Some(Status::Sent)
    {
        return Err("Telegram delivery check failed");
    }
    println!("lina-telegram self-check passed (offline)");
    Ok(())
}

fn connect(args: &[String]) -> Result<Bridge, String> {
    let mut values = [const { None }; 8];
    let flags = [
        "--bot-api",
        "--bot-token-file",
        "--core",
        "--core-token-file",
        "--owner",
        "--offset-file",
        "--language",
        "--utc-offset",
    ];
    let mut ends_with_stdin = false;
    let mut args = args.iter();
    while let Some(given) = args.next() {
        if given == "--exit-with-stdin" && !ends_with_stdin {
            ends_with_stdin = true;
            continue;
        }
        let place = flags.iter().position(|flag| flag == given);
        match (place, args.next()) {
            (Some(place), Some(value)) if values[place].is_none() => {
                values[place] = Some(value.as_str());
            }
            _ => return Err(USAGE.into()),
        }
    }
    let [
        bot_api,
        Some(bot_token),
        Some(core),
        Some(core_token),
        Some(owner),
        Some(offset),
        language,
        offset_from_utc,
    ] = values
    else {
        return Err(USAGE.into());
    };
    // The Bot API may be anywhere over TLS. The core may not, and plain HTTP is refused outside this machine.
    if !core.starts_with("http://") {
        return Err("core address must start with http://".into());
    }
    let words = Words {
        language: language.map_or(Ok(Default::default()), str::parse)?,
        zone: offset_from_utc.map_or(Ok(Default::default()), str::parse)?,
    };
    // Files, because arguments show in the process list.
    let secret = |path: &str| {
        let text = if path == "-" {
            let mut line = String::new();
            io::stdin().read_line(&mut line).map(|_| line)
        } else {
            std::fs::read_to_string(path)
        };
        text.map(|text| text.trim().to_owned())
            .map_err(|error| format!("cannot read {path}: {error}"))
    };
    let bot_token = secret(bot_token)?;
    if ends_with_stdin {
        // The system closes the pipe also when the program that holds it is killed.
        thread::spawn(|| {
            let _ = io::copy(&mut io::stdin(), &mut io::sink());
            process::exit(0);
        });
    }
    Bridge::new(
        bot_api.unwrap_or(BOT_API),
        &bot_token,
        core,
        &secret(core_token)?,
        owner.parse().map_err(|_| USAGE)?,
        Path::new(offset),
        words,
    )
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let error = if args == ["--self-check"] {
        match self_check() {
            Ok(()) => return ExitCode::SUCCESS,
            Err(error) => error.to_owned(),
        }
    } else {
        match connect(&args) {
            Ok(bridge) => bridge.run().to_owned(),
            Err(error) => format!("not connected: {error}"),
        }
    };
    eprintln!("lina-telegram: {error}");
    ExitCode::FAILURE
}
