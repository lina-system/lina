//! The refine loop: one task that derives, off the turn path, what the stored rows hold for later. A refiner reads its
//! next input from the rows in one scoped transaction, works on it with the model while no transaction is open, and
//! stores what it made in a second. What is due is recomputed from the rows each time, so the loop keeps no queue and
//! no state, and a killed core repeats at most the one model call that was in flight. It runs once at start and again
//! each time a turn ends (`Services::refine`); no turn waits for it. A short conversation that is not quiet yet also
//! wakes it when that conversation has been quiet for an hour.

pub mod embed;
pub mod extract;
pub mod person;
pub mod summary;

use std::time::SystemTime;

use tokio::sync::mpsc;

use crate::model::{Message, Model, ModelError, Request};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::turn::{self, Services};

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
/// ends first. The sleep holds no transaction.
pub async fn run(services: &Services) {
    loop {
        // The clock at the start of the pass. A short conversation that becomes quiet during the pass was not due
        // when `next` looked, so the wait below still owes it a pass. One that was already quiet is left out, and a
        // failed model call waits for the next turn.
        let opened = opened(&services.store).await;
        pass(services).await;
        if let Some(wait) = person::quiet_wait(&services.store, opened).await {
            tokio::select! {
                () = services.refine.notified() => {}
                () = tokio::time::sleep(wait) => {}
            }
        } else {
            services.refine.notified().await;
        }
    }
}

/// The database clock as the pass opens, or none when the store cannot say.
async fn opened(store: &Store) -> Option<SystemTime> {
    store
        .shared(async |transaction| Ok(transaction.query_one("SELECT now()", &[]).await?.get(0)))
        .await
        .ok()
}

/// Every refiner of every agent the core serves, until none has an input.
async fn pass(services: &Services) {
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
    let agents = match agents {
        Ok(agents) => agents,
        Err(error) => return turn::report(&error),
    };
    for agent in &agents {
        drain(services, agent, &summary::Summary::LOOP).await;
        drain(services, agent, &person::Person).await;
        drain(services, agent, &extract::Extract).await;
        // After the three above, so what they made in this pass gets its vector in it too. A model the gateway does
        // not list, or has refused as unknown, is not asked.
        if services.embed.asking() {
            drain(services, agent, &embed::Vectors(&services.embed)).await;
        }
    }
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
                turn::report(&error);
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
    let Some(output) = refiner.refine(&services.model, &batch).await else {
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
