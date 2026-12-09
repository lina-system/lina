//! The refine loop: one task that derives, off the turn path, what the stored rows hold for later. A refiner reads its
//! next input from the rows in one scoped transaction, works on it with the model while no transaction is open, and
//! stores what it made in a second. What is due is recomputed from the rows each time, so the loop keeps no queue and
//! no state, and a killed core repeats at most the one model call that was in flight. It runs once at start and again
//! each time a turn ends (`Services::refine`); no turn waits for it. A short conversation that is not quiet yet also
//! wakes it when that conversation has been quiet for an hour. The nightly batch runs in the same task when its
//! routine fires: every refiner with no minimum batch, then `promote`, then `consolidate`, each of those two within
//! its own budget for the night.

pub mod consolidate;
pub mod embed;
pub mod extract;
pub mod person;
pub mod promote;
pub mod summary;

use std::collections::HashSet;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use sha2::{Digest as _, Sha256};
use tokio::sync::{Notify, mpsc};

use crate::model::{Message, Model, ModelError, Purpose, Request};
use crate::services::Services;
use crate::store::{self, AgentId, Store, StoreError, Transaction};

const AGENTS: &str = "SELECT id FROM work.agents WHERE model IS NOT NULL ORDER BY id";

/// One kind of row the loop derives, for one agent at a time: every call runs in a transaction scoped to that agent.
pub trait Refiner: Send + Sync {
    /// Its name in `memory.refine_marks`; the loop names it when it reports an error.
    const NAME: &'static str;
    type Batch: Send;
    type Output: Send;

    /// The next input, or None. It reads raw rows only, never a summary as evidence.
    fn next(
        &self,
        transaction: &Transaction<'_>,
    ) -> impl Future<Output = Result<Option<Self::Batch>, StoreError>> + Send;

    /// The model work. No transaction is open. A refiner decides itself what a failed call gives; None leaves the
    /// input for a later pass and ends the drain, so a call that keeps failing is not asked again before the next wake.
    fn refine(
        &self,
        model: &impl Model,
        agent: &AgentId,
        batch: &Self::Batch,
    ) -> impl Future<Output = Option<Self::Output>> + Send;

    /// How many rows of `output` were passed over. The loop adds these up and reports the count for the pass.
    fn passed(&self, _output: &Self::Output) -> u32 {
        0
    }

    /// The output rows and the new mark, in one transaction.
    fn store(
        &self,
        transaction: &Transaction<'_>,
        batch: Self::Batch,
        output: Self::Output,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
}

/// A pass at once, then one after each wake. A wake that comes during a pass is kept, so the pass after it sees the
/// turn that woke it. A short conversation that is not quiet yet wakes the loop when its hour ends, unless a turn
/// ends first. `night` wakes it for the nightly batch instead of a pass. The sleep holds no transaction.
pub async fn run(services: &Services, night: &Notify) {
    let mut nightly = false;
    loop {
        // The clock at the start of the pass. A short conversation that becomes quiet during the pass was not due
        // when `next` looked, so the wait below still owes it a pass. One that was already quiet is left out, and a
        // failed model call waits for the next turn.
        let opened = opened(&services.store).await;
        if nightly {
            batch(services).await;
        } else {
            pass(services).await;
        }
        let wait = person::quiet_wait(&services.store, opened).await;
        nightly = tokio::select! {
            () = services.refine.notified() => false,
            () = night.notified() => true,
            () = tokio::time::sleep(wait.unwrap_or(Duration::ZERO)), if wait.is_some() => false,
        };
    }
}

/// The database clock as the pass opens, or none when the store cannot say.
async fn opened(store: &Store) -> Option<SystemTime> {
    store
        .shared(async |transaction| Ok(transaction.query_one("SELECT now()", &[]).await?.get(0)))
        .await
        .ok()
}

/// The agents the core serves; none when the store cannot say, which is reported.
async fn served(services: &Services) -> Vec<AgentId> {
    let agents = services
        .store
        .shared(async |transaction| {
            Ok(transaction
                .query(AGENTS, &[])
                .await?
                .iter()
                .map(|row| AgentId::new(row.get::<_, String>(0)))
                .collect::<Vec<_>>())
        })
        .await;
    agents.unwrap_or_else(|error| {
        store::report(&error);
        Vec::new()
    })
}

/// Every refiner of every agent the core serves, until none has an input.
async fn pass(services: &Services) {
    for agent in &served(services).await {
        drain(services, agent, &summary::Summary::LOOP).await;
        drain(services, agent, &person::Person::LOOP).await;
        drain(services, agent, &extract::Extract).await;
        // After the three above, so what they made in this pass gets its vector in it too. A model the gateway does
        // not list, or has refused as unknown, is not asked.
        if services.embed.asking() {
            drain(services, agent, &embed::Vectors(&services.embed)).await;
        }
    }
}

/// The nightly batch: the refiners of a pass with no minimum batch, then `promote` for every agent, then
/// `consolidate`, so a line confirmed tonight enters compiled truth tonight, and the vectors last. It ends with one
/// line on the core's standard error that says what the two spent.
async fn batch(services: &Services) {
    let agents = served(services).await;
    for agent in &agents {
        drain(services, agent, &summary::Summary::NIGHT).await;
        drain(services, agent, &person::Person::NIGHT).await;
        drain(services, agent, &extract::Extract).await;
    }
    let promote = promote::Promote::default();
    for agent in &agents {
        drain(services, agent, &promote).await;
    }
    let consolidate = consolidate::Consolidate::default();
    for agent in &agents {
        drain(services, agent, &consolidate).await;
    }
    for agent in &agents {
        if services.embed.asking() {
            drain(services, agent, &embed::Vectors(&services.embed)).await;
        }
    }
    eprintln!(
        "lina-core: the nightly batch ended: promote {}; consolidate {}",
        promote.night, consolidate.night
    );
}

/// Refines the agent's inputs of one refiner until it has none. A store error ends the agent's pass, so a store that
/// fails is not asked again until the next wake. Rows passed over in the pass are counted on the core's standard error.
async fn drain<R: Refiner>(services: &Services, agent: &AgentId, refiner: &R) {
    let mut passed = 0;
    loop {
        match step(services, agent, refiner).await {
            Ok(advance) if advance.more => passed += advance.passed,
            Ok(_) => break,
            Err(error) => {
                eprintln!(
                    "lina-core: the {} refiner stopped for agent {}",
                    R::NAME,
                    agent.as_str()
                );
                store::report(&error);
                break;
            }
        }
    }
    if passed > 0 {
        eprintln!("lina-core: the {} refiner passed over {passed}", R::NAME);
    }
}

/// One input. `more` is false when the refiner had none or left this input for a later pass.
pub struct Advance {
    pub more: bool,
    pub passed: u32,
}

/// One input refined and stored. `more` is false when the refiner had none or left it for a later pass.
pub async fn step<R: Refiner>(
    services: &Services,
    agent: &AgentId,
    refiner: &R,
) -> Result<Advance, StoreError> {
    let Some(batch) = services
        .store
        .scoped(agent, async |transaction| refiner.next(transaction).await)
        .await?
    else {
        return Ok(Advance {
            more: false,
            passed: 0,
        });
    };
    let Some(output) = refiner.refine(&services.model, agent, &batch).await else {
        return Ok(Advance {
            more: false,
            passed: 0,
        });
    };
    let passed = refiner.passed(&output);
    services
        .store
        .scoped(agent, async move |transaction| {
            refiner.store(transaction, batch, output).await
        })
        .await?;
    Ok(Advance { more: true, passed })
}

const NOTE: &str = "INSERT INTO memory.refine_passed (refiner, subject, reason) VALUES ($1, $2, $3)
    ON CONFLICT (refiner, subject) DO NOTHING";

/// Records one row a refiner passed over, or read only in part, and why.
pub(super) async fn note(
    transaction: &Transaction<'_>,
    refiner: &str,
    subject: &str,
    reason: &str,
) -> Result<(), StoreError> {
    transaction
        .execute(NOTE, &[&refiner, &subject, &reason])
        .await?;
    Ok(())
}

/// One call of the agent's model with one user message and no tools, in one attempt. Nobody reads the text as it
/// comes: the answer is taken whole.
pub async fn ask(
    model: &impl Model,
    purpose: Purpose<'_>,
    name: &str,
    effort: &str,
    conversation: &str,
    system: &str,
    input: &str,
) -> Result<String, ModelError> {
    let messages = [Message::User {
        content: input.to_owned(),
        parts: Vec::new(),
    }];
    let request = Request {
        purpose,
        model: name,
        effort,
        conversation,
        system,
        messages: &messages,
        tools: &[],
    };
    let (text, mut deltas) = mpsc::channel(32);
    let (completion, ()) = tokio::join!(model.complete(request, text), async {
        while deltas.recv().await.is_some() {}
    });
    completion.map(|completion| completion.text)
}

/// The most model calls one refiner of the nightly batch makes in a night.
const NIGHT_CALLS: usize = 20;
/// The most input characters, system prompt included, one refiner of the nightly batch sends in a night.
const NIGHT_CHARS: usize = 100_000;

const MARK: &str = "SELECT mark FROM memory.refine_marks WHERE refiner = $1 AND subject = $2";
const SET_MARK: &str =
    "INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ($1, $2, $3)
    ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark";

/// What one refiner of the nightly batch spent tonight, and the subjects it asked. Its mark for a subject is the
/// digest of the last request it read a valid answer to, so an input that did not change is not asked again; an
/// answer off its shape leaves the mark, so the subject is asked again the next night.
#[derive(Default)]
pub struct Night(Mutex<Spent>);

#[derive(Default)]
struct Spent {
    calls: usize,
    chars: usize,
    asked: HashSet<String>,
    /// The budget that stopped the refiner, once one did.
    stopped: Option<&'static str>,
}

/// Whether a refiner of the nightly batch asks about a subject.
pub enum Admit {
    /// Its mark holds this request, or it was asked tonight.
    Skip,
    /// Ask: the call is counted.
    Ask,
    /// The budget is spent: ask nothing more tonight.
    Spent,
}

impl Night {
    /// Admits the request about `subject`, and counts it when it is to be asked.
    pub async fn admit(
        &self,
        transaction: &Transaction<'_>,
        refiner: &str,
        subject: &str,
        system: &str,
        input: &str,
    ) -> Result<Admit, StoreError> {
        let mark: Option<String> = transaction
            .query_opt(MARK, &[&refiner, &subject])
            .await?
            .map(|row| row.get(0));
        if mark.as_deref() == Some(digest(system, input).as_str()) {
            return Ok(Admit::Skip);
        }
        let chars = system.chars().count() + input.chars().count();
        let mut spent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if spent.stopped.is_some() {
            return Ok(Admit::Spent);
        }
        if spent.asked.contains(subject) {
            return Ok(Admit::Skip);
        }
        if spent.calls >= NIGHT_CALLS {
            spent.stopped = Some("calls");
            return Ok(Admit::Spent);
        }
        if spent.chars + chars > NIGHT_CHARS {
            spent.stopped = Some("characters");
            return Ok(Admit::Spent);
        }
        spent.calls += 1;
        spent.chars += chars;
        spent.asked.insert(subject.to_owned());
        Ok(Admit::Ask)
    }
}

impl fmt::Display for Night {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let spent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        write!(f, "{} calls, {} characters", spent.calls, spent.chars)?;
        match spent.stopped {
            Some(budget) => write!(f, ", stopped by its budget of {budget}"),
            None => Ok(()),
        }
    }
}

/// The sha256 of a request in hex: a mark of the nightly batch.
pub fn digest(system: &str, input: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(system.as_bytes());
    hash.update([0]);
    hash.update(input.as_bytes());
    format!("{:x}", hash.finalize())
}

/// Moves a mark of the nightly batch for `subject` to `digest`.
pub async fn set_mark(
    transaction: &Transaction<'_>,
    refiner: &str,
    subject: &str,
    digest: &str,
) -> Result<(), StoreError> {
    transaction
        .execute(SET_MARK, &[&refiner, &subject, &digest])
        .await?;
    Ok(())
}
