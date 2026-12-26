// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Background refine loop: derives summaries, person facts, extracted lines, promotions, consolidations, and vectors.

pub mod consolidate;
pub mod embed;
pub(crate) mod episodes;
pub mod extract;
pub mod peer;
pub mod person;
pub mod promote;
mod reads;
pub mod summary;

use std::collections::HashSet;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use tokio_postgres::Row;

use crate::memory::learn;
use crate::model::{Magpie, ModelError, Purpose, Request};
use crate::quoted::{self, Quoted};
use crate::services::Services;
use crate::store::{self, AgentId, StoreError, Transaction};
use crate::talk::records;

const CURRENT_AGENT: &str = "SELECT public.lina_current_agent()";
const NOTE: &str = "INSERT INTO memory.refine_passed (refiner, subject, reason) VALUES ($1, $2, $3)
    ON CONFLICT (refiner, subject) DO NOTHING";
const MARK: &str = "SELECT mark FROM memory.refine_marks WHERE refiner = $1 AND subject = $2";
const SET_MARK: &str =
    "INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ($1, $2, $3)
    ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark";
/// How many unreadable answers one batch may get before its refiner passes over it, so it cannot hold back the next.
const UNREADABLE_TRIES: u32 = 3;
const UNREADABLE: &str = "the answer could not be read";
const NIGHT_CALLS: usize = 20;
const NIGHT_CHARS: usize = 100_000;
/// The refiner name of the marks that say where the next night starts. Its subject is the nightly refiner, its mark the
/// agent and the page its last budget did not reach.
const NIGHT_START: &str = "nightly";

/// Reads the id and name of each agent the core serves, in id order. `memory` has no arrow to `world`, so the caller
/// hands the read in. It is a function and not a list because each use reads the agents as they stand at that point,
/// in the transaction that acts on them.
pub type ReadServed =
    for<'a> fn(&'a Transaction<'a>) -> BoxFuture<'a, Result<Vec<(AgentId, String)>, StoreError>>;

pub trait Refiner: Send + Sync {
    const NAME: &'static str;
    type Batch: Send;
    type Output: Send;

    fn next(
        &self,
        transaction: &Transaction<'_>,
    ) -> impl Future<Output = Result<Option<Self::Batch>, StoreError>> + Send;
    fn refine(
        &self,
        model: &Magpie,
        agent: &AgentId,
        batch: &Self::Batch,
    ) -> impl Future<Output = Option<Self::Output>> + Send;
    fn passed(&self, _output: &Self::Output) -> u32 {
        0
    }
    fn store(
        &self,
        transaction: &Transaction<'_>,
        batch: Self::Batch,
        output: Self::Output,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
}

#[derive(Clone)]
pub(crate) struct ModelSpec {
    pub(crate) name: String,
    pub(crate) effort: String,
    pub(crate) timezone: String,
    /// The agent's own setting, which dates the rules it is shown.
    pub(crate) own_timezone: String,
    pub(super) context_window: i32,
}

impl ModelSpec {
    pub(super) fn from_row(row: &Row) -> Self {
        Self {
            name: row.get("model"),
            effort: row.get("reasoning_effort"),
            timezone: row.get("timezone"),
            own_timezone: row.get("own_timezone"),
            context_window: row.get("context_window"),
        }
    }
}

pub async fn run(services: &Services, night: &Notify, read_served: ReadServed) {
    let mut nightly = false;
    loop {
        // Capture clock before pass so deadlines arriving mid-pass still schedule a wake.
        let opened = services
            .store
            .shared(async |tx| Ok(tx.query_one("SELECT now()", &[]).await?.get(0)))
            .await
            .ok();
        if nightly {
            batch(services, read_served).await;
        } else {
            pass(services, read_served).await;
        }
        services.inner_life.notify_one();
        let wait = [
            person::quiet_wait(&services.store, read_served, opened).await,
            extract::due_wait(&services.store, read_served, opened).await,
            learn::due_wait(&services.store, read_served, opened).await,
        ]
        .into_iter()
        .flatten()
        .min();
        nightly = tokio::select! {
            () = services.refine.notified() => false,
            () = night.notified() => true,
            () = tokio::time::sleep(wait.unwrap_or(Duration::ZERO)), if wait.is_some() => false,
        };
    }
}

pub(crate) async fn current_agent(
    tx: &Transaction<'_>,
) -> Result<Option<(AgentId, ModelSpec)>, StoreError> {
    let agent = AgentId::new(tx.query_one(CURRENT_AGENT, &[]).await?.get::<_, String>(0));
    Ok(records::agent(tx, &agent)
        .await?
        .map(|row| (agent, ModelSpec::from_row(&row))))
}

async fn served(services: &Services, read_served: ReadServed) -> Vec<AgentId> {
    services
        .store
        .shared(async |tx| read_served(tx).await)
        .await
        .unwrap_or_else(|error| {
            store::report(&error);
            Vec::new()
        })
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

async fn pass(services: &Services, read_served: ReadServed) {
    let agents = served(services, read_served).await;
    for agent in &agents {
        drain(services, agent, &extract::Extract::Cited).await;
    }
    for agent in &agents {
        summary::drain(services, agent, &summary::Summary::LOOP).await;
        drain(services, agent, &person::Person::waiting(read_served)).await;
        drain(services, agent, &peer::Peer).await;
        drain(services, agent, &extract::Extract::Remaining).await;
        // Vectors run last so newly refined rows are embedded in the same pass.
        drain(services, agent, &embed::Vectors(&services.embed)).await;
        learn::drain(services, agent).await;
    }
}

async fn batch(services: &Services, read_served: ReadServed) {
    let agents = served(services, read_served).await;
    for agent in &agents {
        drain(services, agent, &extract::Extract::Cited).await;
    }
    for agent in &agents {
        summary::drain(services, agent, &summary::Summary::NIGHT).await;
        drain(services, agent, &person::Person::nightly(read_served)).await;
        drain(services, agent, &peer::Peer).await;
        drain(services, agent, &extract::Extract::Remaining).await;
    }
    let promote = promote::Promote::default();
    drain_night(services, &agents, &promote, &promote.night).await;
    let consolidate = consolidate::Consolidate::default();
    drain_night(services, &agents, &consolidate, &consolidate.night).await;
    for agent in &agents {
        drain(services, agent, &embed::Vectors(&services.embed)).await;
    }
    eprintln!(
        "lina-core: the nightly batch ended: promote {}; consolidate {}",
        promote.night, consolidate.night
    );
}

/// Starts at the page the last budget did not reach and goes round, so pages that change every day cannot keep the
/// budget from the ones after them. The first agent's earlier pages come last.
async fn drain_night<R: Refiner>(
    services: &Services,
    agents: &[AgentId],
    refiner: &R,
    night: &Night,
) {
    let mark = services
        .store
        .shared(async |tx| Ok(tx.query_opt(MARK, &[&NIGHT_START, &R::NAME]).await?))
        .await
        .unwrap_or_else(|error| {
            store::report(&error);
            None
        });
    let start = mark
        .and_then(|row| serde_json::from_str::<(String, String)>(row.get(0)).ok())
        .and_then(|(agent, page)| Some((agents.iter().position(|a| a.as_str() == agent)?, page)));
    let Some((at, page)) = start else {
        for agent in agents {
            drain(services, agent, refiner).await;
        }
        return;
    };
    night.start_at(page);
    drain(services, &agents[at], refiner).await;
    night.start_at(String::new());
    for agent in agents[at + 1..].iter().chain(&agents[..=at]) {
        drain(services, agent, refiner).await;
    }
}

pub(crate) async fn drain<R: Refiner>(services: &Services, agent: &AgentId, refiner: &R) {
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

pub struct Advance {
    pub more: bool,
    pub passed: u32,
}

pub async fn step<R: Refiner>(
    services: &Services,
    agent: &AgentId,
    refiner: &R,
) -> Result<Advance, StoreError> {
    let stop = Advance {
        more: false,
        passed: 0,
    };
    let Some(batch) = services
        .store
        .scoped(agent, async |tx| refiner.next(tx).await)
        .await?
    else {
        return Ok(stop);
    };
    let Some(output) = refiner.refine(&services.model, agent, &batch).await else {
        return Ok(stop);
    };
    let passed = refiner.passed(&output);
    services
        .store
        .scoped(agent, async move |tx| {
            refiner.store(tx, batch, output).await
        })
        .await?;
    Ok(Advance { more: true, passed })
}

/// Counts an unreadable answer for the batch `batch` of `subject`, and says whether to give up on that batch.
pub(super) async fn unreadable(
    tx: &Transaction<'_>,
    refiner: &str,
    subject: &str,
    batch: &str,
) -> Result<bool, StoreError> {
    let counter = format!("{refiner}_unreadable");
    let before = tx
        .query_opt(MARK, &[&counter, &subject])
        .await?
        .and_then(|row| {
            let mark: String = row.get(0);
            mark.strip_prefix(batch)?.strip_prefix(' ')?.parse().ok()
        })
        .unwrap_or(0);
    let tries: u32 = before + 1;
    set_mark(tx, &counter, subject, &format!("{batch} {tries}")).await?;
    Ok(tries >= UNREADABLE_TRIES)
}

pub(crate) async fn note(
    tx: &Transaction<'_>,
    refiner: &str,
    subject: &str,
    reason: &str,
) -> Result<(), StoreError> {
    tx.execute(NOTE, &[&refiner, &subject, &reason]).await?;
    Ok(())
}

pub async fn ask(
    model: &Magpie,
    purpose: Purpose<'_>,
    name: &str,
    effort: &str,
    conversation: &str,
    system: &str,
    input: &str,
) -> Result<String, ModelError> {
    let request = Request {
        purpose,
        model: name,
        effort,
        conversation,
        system,
        input,
    };
    model.complete(request).await.map(|done| done.text)
}

pub(super) async fn ask_night(
    model: &Magpie,
    purpose: Purpose<'_>,
    spec: &ModelSpec,
    refiner: &str,
    subject: &str,
    system: &str,
    input: &str,
) -> Option<String> {
    ask(
        model,
        purpose,
        &spec.name,
        &spec.effort,
        subject,
        system,
        input,
    )
    .await
    .map_err(|err| {
        eprintln!(
            "lina-core: the {refiner} refiner leaves {subject} for a later night: {}",
            err.into_message()
        )
    })
    .ok()
}

pub(super) fn json_object(answer: &str) -> Option<Map<String, Value>> {
    let answer = answer.trim();
    let json = answer
        .strip_prefix("```")
        .and_then(|f| f.strip_suffix("```"))
        .map_or(answer, |f| f.trim_start_matches("json").trim());
    serde_json::from_str(json).ok()
}

pub(crate) fn parse_json<T: DeserializeOwned>(answer: &str) -> Option<T> {
    serde_json::from_str(answer.get(answer.find('{')?..=answer.rfind('}')?)?).ok()
}

pub(super) fn quoted_block(rows: &[(String, String, String, String)]) -> String {
    let q: Vec<_> = rows
        .iter()
        .map(|(source, date, origin, text)| Quoted {
            source,
            date,
            origin,
            text,
        })
        .collect();
    quoted::block(&q)
}

#[derive(Default)]
pub struct Night(Mutex<Spent>);

#[derive(Default)]
struct Spent {
    calls: usize,
    chars: usize,
    asked: HashSet<String>,
    stopped: Option<&'static str>,
    from: String,
}

pub enum Admit {
    Skip,
    Ask,
    Spent,
}

impl Night {
    fn start_at(&self, page: String) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).from = page;
    }

    /// The first page slug to read; empty for all of them.
    pub fn first_page(&self) -> String {
        let spent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        spent.from.clone()
    }

    /// `page` is the agent and the slug the next night starts at when the budget ends here, for a refiner that goes
    /// page by page.
    pub async fn admit(
        &self,
        tx: &Transaction<'_>,
        refiner: &str,
        page: Option<(&AgentId, &str)>,
        subject: &str,
        system: &str,
        input: &str,
    ) -> Result<Admit, StoreError> {
        let mark: Option<String> = tx
            .query_opt(MARK, &[&refiner, &subject])
            .await?
            .map(|r| r.get(0));
        if mark.as_deref() == Some(digest(system, input).as_str()) {
            return Ok(Admit::Skip);
        }
        let chars = system.chars().count() + input.chars().count();
        {
            let mut spent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if spent.stopped.is_some() {
                return Ok(Admit::Spent);
            }
            if spent.asked.contains(subject) {
                return Ok(Admit::Skip);
            }
            if chars > NIGHT_CHARS {
                // No night can hold it: stopping here would keep every other page waiting for good.
                eprintln!(
                    "lina-core: the {refiner} refiner skips {subject}: {chars} characters are more than a night's budget"
                );
                spent.asked.insert(subject.to_owned());
                return Ok(Admit::Skip);
            }
            if spent.calls >= NIGHT_CALLS {
                spent.stopped = Some("calls");
            } else if spent.chars + chars > NIGHT_CHARS {
                spent.stopped = Some("characters");
            } else {
                spent.calls += 1;
                spent.chars += chars;
                spent.asked.insert(subject.to_owned());
                return Ok(Admit::Ask);
            }
        }
        if let Some((agent, slug)) = page {
            let start = serde_json::json!([agent.as_str(), slug]).to_string();
            set_mark(tx, NIGHT_START, refiner, &start).await?;
        }
        Ok(Admit::Spent)
    }
}

impl fmt::Display for Night {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let spent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let stop = spent
            .stopped
            .map_or(String::new(), |b| format!(", stopped by its budget of {b}"));
        write!(f, "{} calls, {} characters{stop}", spent.calls, spent.chars)
    }
}

pub fn digest(system: &str, input: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(system.as_bytes());
    hash.update([0]);
    hash.update(input.as_bytes());
    base16ct::lower::encode_string(&hash.finalize())
}

/// Every subject `refiner` has marked in the caller's scope.
pub(crate) async fn marked(tx: &Transaction<'_>, refiner: &str) -> Result<Vec<String>, StoreError> {
    let sql = "SELECT subject FROM memory.refine_marks WHERE refiner = $1";
    let rows = tx.query(sql, &[&refiner]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

pub async fn set_mark(
    tx: &Transaction<'_>,
    refiner: &str,
    subject: &str,
    digest: &str,
) -> Result<(), StoreError> {
    tx.execute(SET_MARK, &[&refiner, &subject, &digest]).await?;
    Ok(())
}
