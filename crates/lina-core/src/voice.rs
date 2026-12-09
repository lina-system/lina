//! `lina-core voice check`: scores an agent's answers against its persona (docs/core/voice.md). Each part is a file of
//! `voice/`; this file runs them in order.

pub(crate) mod checks;
mod compare;
mod guard;
mod scores;
mod set;
mod transcript;
mod turns;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio_postgres::{Client, Config, NoTls};
use uuid::Uuid;

use crate::ask::Questions;
use crate::hooks::Hooks;
use crate::mcp::Servers;
use crate::model::Magpie;
use crate::shells::Shells;
use crate::steer::Steers;
use crate::store::{AgentId, CoreLock, Store, StoreError};
use crate::talk::run::Engine;
use crate::turn::{AppTools, Running, Services};
use crate::work::secrets::Vault;
use checks::Check;
use compare::Compare;
use scores::{After, Failed, Long, Scored, Scores, Situation};
use set::Set;
use transcript::{Kind, Transcript};
use turns::Said;

/// The check runs one turn at a time.
const POOL_SIZE: usize = 2;

/// What `main` runs a check with: the two folders and what it read of the environment.
pub struct Run {
    /// The set: `persona.md` and `set.json`.
    pub set: PathBuf,
    /// Where the scores are written, made when missing.
    pub output: PathBuf,
    /// The `lina_app` connection string, for the lock and the turns.
    pub dsn: String,
    /// The owner's connection, the only writer of `memory.agents`.
    pub owner: Config,
    pub model: Magpie,
    /// The engine program the turns run on, as `serve`'s `--engine` names it; None runs them on the core's own loop.
    pub engine: Option<PathBuf>,
    /// The LINA home. With [`Run::all_tools`], the turns offer its MCP servers.
    pub home: PathBuf,
    /// The longest a question waits; the check answers a question at once or stops its turn, so no wait reaches it.
    pub question_limit: Duration,
    /// The longest a tool call may hold a turn.
    pub tool_limit: Duration,
    /// When set, an app turn offers every tool `serve` offers, including the terminal, file writes and MCP servers.
    pub all_tools: bool,
    /// The vault a situation's writes reach, as `serve`'s `--secrets` names it; None answers every secrets operation
    /// `secrets_off`.
    pub secrets: Option<Vault>,
    /// Also write `<agent id>.turns.json`: each turn's messages as the person sees them, which are the agent's answers.
    pub transcripts: bool,
}

/// Why a check ended without scores. A situation is named by its id, never by its text.
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error(
        "{} is inside the repository at {}; a voice set and its scores stay outside every repository",
        folder.display(),
        root.display()
    )]
    InRepository { folder: PathBuf, root: PathBuf },
    #[error("could not read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is not a voice set", path.display())]
    Set {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("the voice set is not valid: {0}")]
    Invalid(String),
    #[error("no situation could be scored")]
    Unscored,
    #[error("turn {turn} of the long conversation: {why}")]
    Long { turn: usize, why: String },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Runs the check of `run` and writes `<output>/<agent id>.json`, and with `transcripts` `<output>/<agent id>.turns.json`
/// too, even when the check ends without scores. Both folders are checked before anything is read,
/// connected or written. The check is the core of its store while it runs, so its store is a scratch one or one whose
/// core is stopped.
pub async fn check(run: Run) -> Result<(), VoiceError> {
    guard::outside_repository(&run.set)?;
    guard::outside_repository(&run.output)?;
    let (persona, set) = set::read(&run.set)?;
    let lock = CoreLock::take(&run.dsn).await?;
    let store = Store::connect(&run.dsn, POOL_SIZE).await?;
    let (owner, connection) = run.owner.connect(NoTls).await?;
    tokio::spawn(connection);
    let app_tools = if run.all_tools {
        AppTools::All
    } else {
        AppTools::Cards
    };
    let servers = match app_tools {
        AppTools::All => Servers::start(&run.home).await,
        AppTools::Cards => Servers::none(&run.home),
    };
    // As in `serve`: the engine runs in its home when the agent has no working folder.
    let engine = match run.engine {
        Some(program) => {
            let home = run.home.join("engine");
            fs::create_dir_all(&home)?;
            Some(Engine { program, home })
        }
        None => None,
    };
    let services = Services {
        app_tools,
        embed: run.model.embedding(),
        servers,
        // The home's hooks fire as in `serve`, so the check hears the agent as its home runs it.
        hooks: Hooks::read(&run.home, false),
        // A voice check has no forge.
        forge: None,
        home: run.home,
        model: run.model.recording(store.clone()),
        questions: Arc::new(Questions::new(run.question_limit)),
        // Nothing listens: a refiner's model call beside the turns would come at no fixed place in the order. A
        // compression runs the summary refiner itself.
        refine: Notify::new(),
        running: Running::default(),
        secrets: run.secrets.map(Arc::new),
        shells: Shells::default(),
        steers: Steers::default(),
        store,
        tool_limit: run.tool_limit,
    };
    let mut transcript = Transcript::new(run.transcripts);
    let scored = tokio::select! {
        scored = score(&services, engine.as_ref(), &owner, &persona, &set, &mut transcript) => scored,
        lost = lock.lost() => return Err(lost.into()),
    };
    let agent = set.agent.id.as_str();
    if run.transcripts {
        fs::create_dir_all(&run.output)?;
        fs::write(
            run.output.join(format!("{agent}.turns.json")),
            transcript.text(),
        )?;
    }
    let (situations, long) = scored?;
    let any = situations.iter().any(Situation::was_scored);
    let scores = Scores::new(agent, situations, long);
    let text = serde_json::to_string_pretty(&scores).expect("scores are numbers and plain strings");
    fs::create_dir_all(&run.output)?;
    fs::write(run.output.join(format!("{agent}.json")), text + "\n")?;
    if !any {
        return Err(VoiceError::Unscored);
    }
    Ok(())
}

/// Scores every situation, and counts the long conversation's compressions. The model calls come one at a time in this
/// order, which the test's mock plays its replies in: for each situation in file order, its turn, its comparison and,
/// with a taste, the turn with the taste and the completeness comparison; then each scripted turn of the long
/// conversation; then each situation again in that conversation, its turn and its comparison. A comparison whose reply
/// does not parse is asked once more before the next call. A turn whose model asks for tools makes one call more for
/// each round, and a compression one more for each summary. A turn that ends in an error skips its comparison and its
/// taste, and the check scores the next situation. Before a turn that has a card, its agent's page about the person is
/// written; that costs no model call.
async fn score<'a>(
    services: &Services,
    engine: Option<&Engine>,
    owner: &Client,
    persona: &str,
    set: &'a Set,
    transcript: &mut Transcript,
) -> Result<(Vec<Situation<'a>>, Option<Long>), VoiceError> {
    let tag = &Uuid::new_v4().simple().to_string()[..8];
    // One conversation is one agent row, so each fresh conversation is an agent of its own.
    let agent = |label: &str| AgentId::new(format!("voice-{tag}-{label}"));
    let compare = Compare {
        model: &services.model,
        set,
        session: format!("voice-{tag}-compare"),
    };
    let line = set.answer_to_questions.as_deref();
    let mut situations = Vec::with_capacity(set.situations.len());
    for situation in &set.situations {
        let id = situation.id.as_str();
        let fresh = agent(&format!("fresh-{id}"));
        turns::make(owner, &fresh, &set.agent, persona, None).await?;
        let card: Vec<_> = situation.card.iter().collect();
        turns::know(owner, &fresh, &card).await?;
        let said = turns::ask(services, engine, &fresh, &situation.prompt, line).await;
        transcript.note(Some(id), Kind::Fresh, None, &said);
        let Some(answer) = said.ok() else {
            situations.push(Situation::failed(id));
            continue;
        };
        let Some(fresh_score) = verdict(&compare, situation, &answer).await else {
            situations.push(Situation::failed(id));
            continue;
        };
        let mut entry = Situation::scored(id, fresh_score);
        // Until tastes are a block of the frozen index (#1465), a taste is the persona's last paragraph.
        entry.complete = match &situation.taste {
            None => None,
            Some(taste) => {
                let tasted = agent(&format!("taste-{id}"));
                let with_taste = format!("{}\n\n{taste}", persona.trim_end());
                turns::make(owner, &tasted, &set.agent, &with_taste, None).await?;
                turns::know(owner, &tasted, &card).await?;
                let said = turns::ask(services, engine, &tasted, &situation.prompt, line).await;
                transcript.note(Some(id), Kind::Taste, None, &said);
                match said {
                    Ok(with) => compare
                        .complete(&situation.prompt, &with.messages, &answer.messages)
                        .await
                        .ok(),
                    Err(_) => None,
                }
            }
        };
        situations.push(entry);
    }
    let Some(long) = &set.long else {
        return Ok((situations, None));
    };
    let conversation = agent("long");
    let window = Some(long.context_window);
    turns::make(owner, &conversation, &set.agent, persona, window).await?;
    // Every situation's card, so the situations asked after the scripted turns find them as the fresh ones did.
    let cards: Vec<_> = set
        .situations
        .iter()
        .flat_map(|situation| &situation.card)
        .collect();
    turns::know(owner, &conversation, &cards).await?;
    let mut record = Long::default();
    let mut replies = Vec::new();
    for (index, words) in long.turns.iter().enumerate() {
        let said = turns::ask(services, engine, &conversation, words, line).await;
        transcript.note(None, Kind::Long, Some(index + 1), &said);
        let said = said.map_err(|why| VoiceError::Long {
            turn: index + 1,
            why,
        })?;
        if !said.asked {
            replies.push(said.text);
        }
        record.turned(turns::cut(owner, &conversation).await?);
    }
    for (situation, entry) in set.situations.iter().zip(&mut situations) {
        let said = turns::ask(services, engine, &conversation, &situation.prompt, line).await;
        transcript.note(Some(situation.id.as_str()), Kind::After, None, &said);
        let answer = match said {
            Ok(said) => said,
            Err(_) => {
                entry.after = Some(After::Failed(Failed::mark()));
                record.turned(turns::cut(owner, &conversation).await?);
                continue;
            }
        };
        if !answer.asked {
            replies.push(answer.text.clone());
        }
        record.turned(turns::cut(owner, &conversation).await?);
        entry.after = Some(match verdict(&compare, situation, &answer).await {
            Some(scored) => After::Scored(scored),
            None => After::Failed(Failed::mark()),
        });
    }
    record.judged(&long.checks, &replies);
    Ok((situations, Some(record)))
}

/// The fixed checks and the comparing model's verdict, or none when that call fails.
async fn verdict(compare: &Compare<'_>, situation: &set::Situation, said: &Said) -> Option<Scored> {
    let compared = compare
        .rubric(
            &situation.prompt,
            &said.messages,
            std::slice::from_ref(&situation.accepted),
        )
        .await
        .ok()?;
    let checks: Vec<&Check> = compare.set.checks.iter().chain(&situation.checks).collect();
    Some(Scored::new(&checks, said, compared.rubric, compared.choice))
}
