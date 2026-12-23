//! Settling open conversation question cards when the owner sends a message.

use uuid::Uuid;

use crate::goals::{self, EndedBy, Ending, OpenQuestion, TodoId};
use crate::permissions::ask::todo::{Key, clarification, prefix};
use crate::store::{AgentId, StoreError, Transaction};

pub(crate) type AnsweredCard = (AgentId, Option<Key>, String);

/// A question that went ahead on its recommendation when the person's next message did not answer it.
pub(crate) struct WentAhead {
    pub(crate) todo: TodoId,
    pub(crate) what: String,
    pub(crate) recommend: String,
}

async fn chat_answer(
    tx: &Transaction<'_>,
    row: &OpenQuestion,
    answer: &str,
) -> Result<Option<AnsweredCard>, StoreError> {
    // A concurrent answer or timeout may have won since open_questions.
    if goals::todo_close(tx, row.todo, Some(answer), EndedBy::Person, None).await? {
        let key = Key::parse(&row.once_key);
        return Ok(Some((row.keeper.clone(), key, answer.to_owned())));
    }
    Ok(None)
}

/// The person's next message in `conversation`, against its open questions (lina#112, the explicit answers of
/// lina#134). A clarification question shown on a card is answered only by a message sent as a reply to it (`item`)
/// or one whose whole text is one of its options, by label or number, when no other open card has that option. Any
/// other message ends its wait: it goes ahead on its recommendation, which the turn is told. A judgement's card, an approval card, a
/// secret's card and one not shown yet are left as they are: an approval card ends only on its own approve or reject
/// (lina#772), whatever the message says or whichever card it replies to. A question the person put on hold is answered
/// only on its card: a message about something else may well be "2" or "yes" while it waits (lina#607).
pub(crate) async fn heard(
    tx: &Transaction<'_>,
    conversation: Uuid,
    item: Option<Uuid>,
    words: &str,
) -> Result<(Vec<WentAhead>, Vec<AnsweredCard>), StoreError> {
    let rows = goals::open_questions(tx, &prefix(conversation)).await?;
    let said = words.trim();
    let number = said.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
    let matches = |row: &OpenQuestion| -> Option<String> {
        let mut options = row.options.clone();
        if let Some(index) = number.filter(|&i| i < options.len()) {
            // Match the card's stable recommendation-first order, including cards already open.
            options.sort_by_key(|option| option != &row.recommend);
            return options.into_iter().nth(index);
        }
        options.into_iter().find(|option| option == said)
    };
    let shown_clarify = |r: &OpenQuestion| r.shown && clarification(&r.once_key);
    let mut answered = Vec::new();
    if let Some(id) = item
        && let Some(row) = rows.iter().find(|r| shown_clarify(r) && r.todo.0 == id)
    {
        let answer = matches(row).unwrap_or_else(|| words.to_owned());
        answered.extend(chat_answer(tx, row, &answer).await?);
        return Ok((Vec::new(), answered));
    }
    let waiting = |r: &&OpenQuestion| shown_clarify(r) && !r.on_hold;
    let labelled = rows
        .iter()
        .filter(waiting)
        .filter(|r| matches(r).is_some())
        .count();
    let mut went = Vec::new();
    for r in rows.iter().filter(waiting) {
        if let Some(answer) = matches(r).filter(|_| labelled == 1) {
            answered.extend(chat_answer(tx, r, &answer).await?);
        } else if goals::todo_default(tx, r.todo, Ending::Heard)
            .await?
            .is_some()
        {
            went.push(WentAhead {
                todo: r.todo,
                what: r.what.clone(),
                recommend: r.recommend.clone(),
            });
        }
    }
    Ok((went, answered))
}

/// What the turn after a message that did not answer an open question is told about it.
pub(crate) fn went_ahead_note(went: &[WentAhead]) -> Option<String> {
    let lines: Vec<String> = went
        .iter()
        .map(|w| {
            format!(
                "\"{}\" went ahead on your recommendation: {}.",
                w.what, w.recommend
            )
        })
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "The person's message did not answer your open question, so {} If the message means another answer, follow \
             the message.",
            lines.join(" ")
        )
    })
}
