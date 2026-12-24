//! Cards of the person's feed (lina#818): one announcement and its change, with every report of it the person may read. The
//! store groups them (migration 0387) from the whole set the person may read, never from the order of arrival. A card's id
//! is the item id that [`preferences`](super::preferences) keeps signals for. It can change when reports come or go, and
//! every id the card had still opens it.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use tokio_postgres::types::{Json, ToSql};
use uuid::Uuid;

use super::preferences::{Signal, Target, TargetState, all_compared, compared};
use super::{CONTRIBUTION, Contribution};
use crate::store::{StoreError, Transaction};

const LABEL: &str = "SELECT memory.feed_label($1, $2, $3)";
const READ_AGAIN: &str = "SELECT memory.feed_read_again($1, $2)";
const JOIN: &str = "SELECT memory.feed_card_join($1, $2, $3)";
const SPLIT: &str = "SELECT memory.feed_card_split($1, $2, $3)";
const UNDO: &str = "SELECT memory.feed_card_undo($1, $2)";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Card {
    pub id: String,
    /// These four are those of the latest report.
    pub title: String,
    pub summary: String,
    pub event: String,
    pub change: String,
    /// That of the latest report that names a day.
    pub event_on: Option<String>,
    /// The earliest day a report was published. None: no report states one.
    pub published_on: Option<String>,
    /// The latest read.
    pub read_at: String,
    /// The agents that reported it, each once.
    pub contributors: Vec<String>,
    /// Every report, the latest first. Their number is the card's count.
    pub reports: Vec<Contribution>,
    pub state: TargetState,
    /// The signals behind `state`, for an undo. A card can have several of one kind, from the cards it was put together of.
    pub feedback: Vec<Given>,
    /// The person's corrections that shaped this card, for an undo.
    pub corrections: Vec<Correction>,
    pub linked: Vec<Linked>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Given {
    pub id: i64,
    pub signal: Signal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Join,
    Split,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correction {
    pub id: i64,
    pub kind: Kind,
}

/// Another card on an event of the same name: a cancellation, a new day, another edition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Linked {
    pub card: String,
    pub change: String,
    pub event_on: Option<String>,
    pub hidden: bool,
    /// The same change for the same day, or one of the two names no day, so it may be the same announcement. Only the person joins the two.
    pub unsure: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Cards {
    pub cards: Vec<Card>,
    /// The `before` of the next page. None at the end.
    pub next: Option<i64>,
}

/// A correction, and the card to look at after it: the one joined into, the new one, or after an undo the one corrected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Corrected {
    pub correction: i64,
    pub card: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("your feed has no card with this id")]
    UnknownCard,
    #[error("a card cannot be joined with itself")]
    SameCard,
    #[error("name one or more reports of this card")]
    NotInCard,
    #[error("leave at least one report in the card")]
    NothingLeft,
    #[error("no correction of yours has this id")]
    UnknownCorrection,
    #[error("this request id was used for another change")]
    RequestReused,
}

#[derive(Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Answer {
    Done(Corrected),
    UnknownCard,
    SameCard,
    NotInCard,
    NothingLeft,
    UnknownCorrection,
    RequestReused,
}

/// Keeps what the calling agent's own *contribution* is about and who publishes it, so that an excluded topic or publisher
/// leaves its card out. Call it once, in the transaction that added the contribution.
pub async fn label(
    tx: &Transaction<'_>,
    contribution: i64,
    topics: &[String],
    publisher: &str,
) -> Result<(), StoreError> {
    let topics = all_compared(Target::Topic, topics);
    let publisher = compared(Target::Source, publisher);
    tx.execute(LABEL, &[&contribution, &topics, &publisher])
        .await?;
    Ok(())
}

/// Keeps that the page of the calling agent's own *contribution* had its words again in *source*, a later read. Its card
/// appears again if the page said something else in between.
pub(super) async fn read_again(
    tx: &Transaction<'_>,
    contribution: i64,
    source: i64,
) -> Result<(), StoreError> {
    tx.execute(READ_AGAIN, &[&contribution, &source]).await?;
    Ok(())
}

/// The person's cards, the latest report first: those they hid, or the others. The store refuses it in an agent scope.
pub async fn cards(
    tx: &Transaction<'_>,
    before: Option<i64>,
    limit: u16,
    hidden: bool,
) -> Result<Cards, StoreError> {
    let mut found = read(tx, None, before, i32::from(limit) + 1, hidden).await?;
    let more = found.len() > usize::from(limit);
    found.truncate(usize::from(limit));
    let next = found.last().filter(|_| more).map(|(place, _)| *place);
    Ok(Cards {
        cards: found.into_iter().filter_map(|(_, card)| card).collect(),
        next,
    })
}

/// The card that *id* opens now, hidden or not. Its own id may be another one: see the module.
pub async fn card(tx: &Transaction<'_>, id: &str) -> Result<Option<Card>, StoreError> {
    Ok(read(tx, Some(id), None, 1, false)
        .await?
        .pop()
        .and_then(|(_, card)| card))
}

/// Each card with its place. None: no report of it matches its page any more.
async fn read(
    tx: &Transaction<'_>,
    id: Option<&str>,
    before: Option<i64>,
    limit: i32,
    hidden: bool,
) -> Result<Vec<(i64, Option<Card>)>, StoreError> {
    let rows = tx
        .query(
            &format!(
                "SELECT card, place, state, feedback, corrections, linked, {CONTRIBUTION}
                FROM memory.feed_cards($1, $2, $3, $4)"
            ),
            &[&id, &before, &limit, &hidden],
        )
        .await?;
    Ok(rows
        .chunk_by(|a, b| a.get::<_, &str>("card") == b.get::<_, &str>("card"))
        .map(|rows| (rows[0].get("place"), assemble(rows)))
        .collect())
}

fn assemble(rows: &[Row]) -> Option<Card> {
    let reports: Vec<Contribution> = rows
        .iter()
        .filter(|row| row.get::<_, Option<&str>>("passage").is_some())
        .map(Contribution::read)
        .collect();
    let shown = reports.first()?;
    let contributors: BTreeSet<&String> = reports.iter().map(|r| &r.agent).collect();
    let row = &rows[0];
    let (Json(state), Json(feedback), Json(corrections), Json(linked)) = (
        row.get("state"),
        row.get("feedback"),
        row.get("corrections"),
        row.get("linked"),
    );
    Some(Card {
        id: row.get("card"),
        title: shown.title.clone(),
        summary: shown.summary.clone(),
        event: shown.event.clone(),
        change: shown.change.clone(),
        event_on: reports.iter().find_map(|r| r.event_on.clone()),
        published_on: reports.iter().filter_map(|r| r.published_on.clone()).min(),
        read_at: reports.iter().map(|r| &r.read_at).max()?.clone(),
        contributors: contributors.into_iter().cloned().collect(),
        state,
        feedback,
        corrections,
        linked,
        reports,
    })
}

async fn correct(
    tx: &Transaction<'_>,
    correction: &str,
    given: &[&(dyn ToSql + Sync)],
) -> Result<Result<Corrected, Refused>, StoreError> {
    let Json(answer) = tx.query_one(correction, given).await?.get(0);
    Ok(match answer {
        Answer::Done(corrected) => Ok(corrected),
        Answer::UnknownCard => Err(Refused::UnknownCard),
        Answer::SameCard => Err(Refused::SameCard),
        Answer::NotInCard => Err(Refused::NotInCard),
        Answer::NothingLeft => Err(Refused::NothingLeft),
        Answer::UnknownCorrection => Err(Refused::UnknownCorrection),
        Answer::RequestReused => Err(Refused::RequestReused),
    })
}

/// Records that *other* is the same announcement as *card*, for this person only. The joined card keeps the id *card*, and
/// what the person said about either holds for it. A retry with the same *request* changes nothing.
pub async fn join(
    tx: &Transaction<'_>,
    request: Uuid,
    card: &str,
    other: &str,
) -> Result<Result<Corrected, Refused>, StoreError> {
    correct(tx, JOIN, &[&request, &card, &other]).await
}

/// Records that *reports* of *card* are another announcement. They become a card of their own, which starts unread, not
/// saved and not hidden.
pub async fn split(
    tx: &Transaction<'_>,
    request: Uuid,
    card: &str,
    reports: &[i64],
) -> Result<Result<Corrected, Refused>, StoreError> {
    correct(tx, SPLIT, &[&request, &card, &reports]).await
}

/// Takes one join or split back.
pub async fn undo(
    tx: &Transaction<'_>,
    request: Uuid,
    correction: i64,
) -> Result<Result<Corrected, Refused>, StoreError> {
    correct(tx, UNDO, &[&request, &correction]).await
}
