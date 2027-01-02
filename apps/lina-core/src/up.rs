// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `lina-core up`: the core on Psyche and PostgreSQL. It never becomes the demo: a part that is
//! missing ends it with the reason. Both run the Telegram bridge, the mail account and the
//! collectors of their config in the same way.

use std::env;
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::{Duration, Instant};

use lina_api::backend::{ChannelStore, Fault, MemoryChannels};
use lina_api::client::Client;
use lina_api::{Collectors, Server};
use lina_mail::{Limits, MailAccount};
use lina_psyche_bridge::{
    BrowserSettings, Database, JournalStore, ModelSettings, Place, PsycheRuntime, RuntimeSettings,
    SendLedger, Workers,
};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::low_level::pipe;

use crate::config::{self, Config, Core, Key, Model, Postgres};
use crate::mail::{Agent, Mailbox};
use crate::token::{self, Token};
use crate::{bridge, demo, helper};

/// Ending the run of a crash takes longest, because its programs have to be gone.
const START: Duration = Duration::from_secs(60);
const PACE: Duration = Duration::from_millis(20);
/// How long another machine may be silent before its work is given to the next one.
const SILENCE: Duration = Duration::from_secs(90);

pub fn demo(config: Config) -> Result<(), String> {
    let mut outside = Outside::open(&config)?;
    let channels = MemoryChannels::default();
    exclude(&channels, &config)?;
    let mail = outside.mail.take();
    let server = demo::start(&config.listen, &config.token_file, channels.clone(), mail)?;
    outside.attend(config, &server, channels)
}

/// With `new_ledger` the owner accepts that what was sent before is not known.
pub fn core(config: Config, core: Core, new_ledger: bool) -> Result<(), String> {
    if demo::default_token_file().is_ok_and(|file| file == config.token_file) {
        return Err("this token_file is the one of the local demo. Name another one".into());
    }
    let mut outside = Outside::open(&config)?;
    let token = Token::prepare(&config.token_file)?;
    let model = model(core.model)?;
    let place = place(core.postgres)?;
    let sender = outside.mail.as_ref().map(|mail| mail.id().clone());

    // Dropped in reverse: the server, the conversation, the database.
    let problem = |fault: Fault| fault.message;
    let database = Database::open(&place, &core.product).map_err(problem)?;
    let settings = RuntimeSettings {
        folder: core.data.join("psyche"),
        worker: core.worker,
        model,
        mail: sender.clone(),
        browser: BrowserSettings {
            program: core.browser.program,
            args: core.browser.args,
        },
    };
    let psyche = PsycheRuntime::open(database.clone(), settings).map_err(problem)?;
    let mut workers = Workers::on_database(database.clone(), SILENCE).map_err(problem)?;
    let joins = match core.workers {
        Some(config::Workers { listen, tools }) => {
            let certificate = core.data.join("workers.cert");
            let address = workers.listen(&listen, &certificate).map_err(problem)?;
            let mut files = vec![];
            for tool in tools {
                let file = core.data.join(format!("worker.{tool}.invitation"));
                token::write_invitation(&file, &workers.invite(&tool).map_err(problem)?)?;
                files.push((tool, file));
            }
            Some((address, files))
        }
        None => None,
    };
    let mut ledger = SendLedger::new(core.ledger.clone(), core.data.clone());
    if new_ledger {
        ledger = ledger.replace();
    }
    let journal = JournalStore::new(database, ledger.clone());
    let messages = psyche.messages();
    exclude(&messages, &config)?;
    let agent = Agent {
        psyche: psyche.clone(),
        mail: Mailbox(outside.mail.take()),
    };
    let server = Server::start(
        config.listen.as_str(),
        token.value.clone(),
        lina_api::Config {
            quiet: core.quiet,
            quiet_limit: core.quiet_limit,
            ..lina_api::Config::default()
        },
        Box::new(journal),
        Box::new(messages.clone()),
        Box::new(agent),
        Box::new(workers),
    )
    .map_err(|error| format!("cannot serve on {}: {error}", config.listen))?;
    wait_until_ready(&server, &token.value, START)?;
    token.publish()?;
    if let Some(reason) = ledger.stopped() {
        eprintln!(
            "lina-core: WARNING: nothing is sent to Telegram or by mail, and the rest goes on. {reason} The ledger is the folder {}. Put it back and start again. apps/lina-core/README.md says what to do when it is lost",
            core.ledger.display()
        );
    }
    println!("lina-core is ready on http://{}", server.addr());
    println!(
        "Connect with: lina-core chat --server http://{} --token-file {}",
        server.addr(),
        config.token_file.display()
    );
    if let Some((address, files)) = joins {
        println!("Workers reach it on {address}.");
        for (tool, file) in files {
            println!(
                "The next one for {tool} joins with the invitation in {}",
                file.display()
            );
        }
    }
    if let Some(sender) = sender {
        println!("A mail that you approve goes out from {sender}.");
    }
    outside.attend(config, &server, messages)
}

fn place(postgres: Postgres) -> Result<Place, String> {
    match postgres {
        Postgres::Local {
            programs: Some(programs),
            folder: root,
        } => Ok(Place::Local { programs, root }),
        Postgres::Local {
            programs: None,
            folder,
        } => Place::local(folder).map_err(|fault| fault.message),
        Postgres::Server {
            url_file,
            password_file,
        } => Ok(Place::Server {
            owner: token::read_secret(&url_file)?,
            password: token::read_secret(&password_file)?,
        }),
    }
}

fn model(model: Model) -> Result<ModelSettings, String> {
    let key = match model.key {
        Key::File(file) => token::read_secret(&file)?,
        Key::Env(name) => env::var(&name)
            .ok()
            .filter(|key| !key.is_empty())
            .ok_or_else(|| format!("the variable {name} with the key of the model is not set"))?,
    };
    Ok(ModelSettings {
        url: model.url,
        protocol: model.protocol,
        name: model.name,
        key,
        effort: model.effort,
        max_output: model.max_output,
        context: model.context,
    })
}

/// `Server::start` opens the socket before the runtime accepts requests.
pub fn wait_until_ready(server: &Server, token: &str, limit: Duration) -> Result<(), String> {
    let failed = |error: io::Error| error.to_string();
    let client = Client::new(&format!("http://{}", server.addr()), token).map_err(failed)?;
    let deadline = Instant::now() + limit;
    loop {
        let response = client.call("GET", "/health/ready", None).map_err(failed)?;
        if response.status == 200 {
            return Ok(());
        }
        if response.code() != Some("not_ready") || Instant::now() >= deadline {
            let why = response.body.text_at(&["error", "message"]);
            return Err(format!(
                "the core did not become ready: {}",
                why.unwrap_or("no reason was given")
            ));
        }
        thread::sleep(PACE);
    }
}

/// Exclusions of the file hold before anything is read or shown.
fn exclude<S>(channels: &S, config: &Config) -> Result<(), String>
where
    S: ChannelStore<Error = Fault> + Clone,
{
    let mut channels = channels.clone();
    for exclusion in &config.excluded {
        let excluded = channels.exclude(exclusion.clone());
        excluded.map_err(|fault| fault.to_string())?;
    }
    Ok(())
}

/// What connects the core with the world, whichever runtime answers.
struct Outside {
    bot_token: Option<String>,
    mail: Option<MailAccount>,
    signals: UnixStream,
}

impl Outside {
    /// Reads every private file first, so that a mistake in one shows before anything starts.
    fn open(config: &Config) -> Result<Self, String> {
        let bot_token = config
            .telegram
            .as_ref()
            .map(|telegram| token::read_secret(&telegram.bot_token_file))
            .transpose()?;
        let mail = config
            .mail
            .as_ref()
            .map(|file| MailAccount::open(file, Limits::default()))
            .transpose()?;
        let signals =
            end_signals().map_err(|error| format!("cannot listen for signals: {error}"))?;
        Ok(Self {
            bot_token,
            mail,
            signals,
        })
    }

    /// Runs the bridge and the collectors until a signal asks for the end.
    fn attend<S>(mut self, config: Config, server: &Server, channels: S) -> Result<(), String>
    where
        S: ChannelStore<Error = Fault> + Send + 'static,
    {
        // Dropped in reverse: the plugins end first, then the bridge. The caller ends the server.
        let core = format!("http://{}/api/lina", server.addr());
        let _bridge = config
            .telegram
            .zip(self.bot_token.take())
            .map(|(telegram, token)| bridge::start(telegram, token, &core, &config.token_file))
            .transpose()
            .map_err(|error| format!("cannot start the Telegram bridge: {error}"))?;
        let _collectors = Collectors::start(Box::new(channels), config.collectors.clone())
            .map_err(|error| format!("cannot start the collectors: {error}"))?;
        let _helper = helper::check(&config.collectors);

        self.signals
            .read_exact(&mut [0])
            .map_err(|error| format!("cannot wait for a signal: {error}"))
    }
}

/// Gets a byte for each signal that asks this process to end.
pub fn end_signals() -> io::Result<UnixStream> {
    let (signals, sender) = UnixStream::pair()?;
    for signal in [SIGHUP, SIGINT, SIGTERM] {
        pipe::register(signal, sender.try_clone()?)?;
    }
    Ok(signals)
}
