//! A correction the person writes on a done goal opens one goal that follows it (lina#55, lina#54). The goal opens in
//! the transaction that stores the person's message, and a message's client id is stored once, so a retry or a race of
//! one message opens one goal and two messages open two, in the order they were stored.

use uuid::Uuid;

use super::{GoalId, goal_closed, goal_follow, session};
use crate::store::{AgentId, StoreError, Transaction};

const DONE: &str = "SELECT goal_id, title, direction, purpose, area, line FROM goals.goals
    WHERE conversation_id = $1 AND goal_id::text = $2 AND state = 'done'";
/// Goals opened in one transaction share `now()`, and `followed_by` lists by `created_at`: two corrections stored
/// together, as steers of one turn are, keep the order they were stored in.
const STORED_AT: &str = "UPDATE goals.goals SET created_at = clock_timestamp() WHERE goal_id = $1";

/// The person's message as a correction reads it.
pub(crate) struct Said<'a> {
    /// The item the message was written on.
    pub(crate) item: Option<&'a str>,
    /// What the person typed, without what the core added for references and files.
    pub(crate) typed: &'a str,
    /// The words the model reads.
    pub(crate) words: &'a str,
}

/// Opens the goal that follows a done goal when the person's message on its own item, in its conversation, corrects
/// its result. A question, a message on one of its to-dos or in another conversation, and an agent the core no longer
/// serves open none.
pub(crate) async fn on_correction(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    said: Said<'_>,
) -> Result<Option<GoalId>, StoreError> {
    let Some(item) = said.item.filter(|_| corrects(said.typed)) else {
        return Ok(None);
    };
    let Some(done) = tx.query_opt(DONE, &[&conversation, &item]).await? else {
        return Ok(None);
    };
    let old: Uuid = done.get(0);
    let Some(closed) = goal_closed(tx, agent, GoalId(old)).await? else {
        return Ok(None);
    };
    let Some(taker) = session::taker(tx, agent).await? else {
        return Ok(None);
    };
    let (title, direction, line): (&str, &str, &str) = (done.get(1), done.get(2), done.get(5));
    let direction = format!(
        "{direction}\n\nThis goal follows goal {old} \"{title}\", which ended with: {line}\n\
         The person's correction of that result: {}",
        said.words
    );
    let goal = session::open(
        tx,
        agent,
        &taker.row,
        title,
        &direction,
        None,
        done.get(3),
        done.get(4),
    )
    .await?;
    tx.execute(STORED_AT, &[&goal.0]).await?;
    goal_follow(tx, goal, closed).await?;
    Ok(Some(goal))
}

/// Words that end in a question mark ask about the result; any other words say what is still wanted of it.
fn corrects(words: &str) -> bool {
    let words = words.trim_end();
    !words.is_empty() && !words.ends_with(['?', '？', '؟'])
}

#[cfg(test)]
mod tests {
    use super::corrects;

    #[test]
    fn a_question_corrects_nothing_and_other_words_correct() {
        for question in [
            "Which paint did you use?",
            "어떤 페인트 썼어? ",
            "どの色？",
            "ما اللون؟",
            "  ",
        ] {
            assert!(!corrects(question), "{question:?}");
        }
        for correction in [
            "The shed should be green.",
            "문은 북쪽으로",
            "Why? It should be green",
        ] {
            assert!(corrects(correction), "{correction:?}");
        }
    }
}
