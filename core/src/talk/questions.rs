//! Settling open conversation question cards when the owner sends a message.

use uuid::Uuid;

use crate::goals::{self, EndedBy, Ending, HoldSet, OpenQuestion, TodoId};
use crate::permissions::ask::todo::{Key, clarification, prefix};
use crate::store::{AgentId, StoreError, Transaction};

pub(crate) type AnsweredCard = (AgentId, Option<Key>, String);

/// A question that went ahead on its recommendation when the person's next message did not answer it.
pub(crate) struct WentAhead {
    pub(crate) todo: TodoId,
    pub(crate) what: String,
    pub(crate) recommend: String,
}

/// What the person's message did to the open questions of its conversation.
#[derive(Default)]
pub(crate) struct Heard {
    pub(crate) went: Vec<WentAhead>,
    pub(crate) answered: Vec<AnsweredCard>,
    /// The card the message answered.
    pub(crate) card: Option<Uuid>,
    /// It put one on hold.
    pub(crate) held: bool,
}

/// The messages that put the open question on hold (lina#607). Each one names the decision or the question itself:
/// "hold on", "wait" or a bare "later" may be about anything, so none of them counts.
const HOLDS: &[&str] = &[
    "i'll decide later",
    "i will decide later",
    "let me decide later",
    "i'll choose later",
    "i will choose later",
    "i'll answer later",
    "i will answer later",
    "don't decide yet",
    "do not decide yet",
    "put this question on hold",
    "나중에 정할게",
    "나중에 정할게요",
    "나중에 결정할게",
    "나중에 결정할게요",
    "나중에 고를게",
    "나중에 고를게요",
    "나중에 답할게",
    "나중에 답할게요",
    "아직 정하지 마",
    "아직 정하지 마세요",
    "이 질문은 보류해 줘",
    "이 질문은 보류해 주세요",
];

/// Whether the whole message is one of [`HOLDS`], apart from case, spacing and a closing full stop or exclamation mark.
/// Any other word makes it an ordinary message.
fn says_hold(message: &str) -> bool {
    let message = message.replace('’', "'").to_lowercase();
    let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
    HOLDS.contains(&message.trim_end_matches(['.', '!']))
}

async fn put_on_hold(tx: &Transaction<'_>, row: &OpenQuestion) -> Result<bool, StoreError> {
    Ok(matches!(
        goals::todo_hold(tx, row.todo, true).await?,
        HoldSet::Changed(_) | HoldSet::Unchanged
    ))
}

/// Closes the card with `answer`, which is an option or what the person typed. `said` is what may approve an act: the
/// whole message when the core put the text of a file or a page beside the words, so a yes there approves none.
async fn chat_answer(
    tx: &Transaction<'_>,
    row: &OpenQuestion,
    answer: &str,
    said: &str,
) -> Result<Option<AnsweredCard>, StoreError> {
    // A concurrent answer or timeout may have won since open_questions.
    if goals::todo_close(tx, row.todo, Some(answer), EndedBy::Person, None).await? {
        let key = Key::parse(&row.once_key);
        return Ok(Some((row.keeper.clone(), key, said.to_owned())));
    }
    Ok(None)
}

/// The person's next message in `conversation`, against its open questions (lina#112, the explicit answers of
/// lina#134). `words` is the whole message and `typed` what the person typed in it, from which alone an option is picked
/// and an answer kept. A clarification question shown on a card is answered only by a message sent as a reply to it
/// (`item`) or one whose typed text is one of its options, by label or number, when no other open card has that option. Any
/// other message ends its wait: it goes ahead on its recommendation, which the turn is told. A judgement's card, an approval card, a
/// secret's card and one not shown yet are left as they are: an approval card ends only on its own approve or reject
/// (lina#772), whatever the message says or whichever card it replies to. A question the person put on hold is answered
/// only on its card: a message about something else may well be "2" or "yes" while it waits (lina#607).
///
/// A message that only says to decide later ([`HOLDS`]) puts the question on hold: the one it replies to, or the only
/// `clarify` card open here. It does not when a second one or an approval card is open too, or when it is not `plain` (it
/// carries more than its words, or replies to some other message), since it may then be about that.
pub(crate) async fn heard(
    tx: &Transaction<'_>,
    conversation: Uuid,
    item: Option<Uuid>,
    words: &str,
    typed: &str,
    plain: bool,
) -> Result<Heard, StoreError> {
    let rows = goals::open_questions(tx, &prefix(conversation)).await?;
    let said = typed.trim();
    let approves = |answer: &str| {
        let alone = words.trim() == said;
        if alone { answer } else { words }.to_owned()
    };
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
    let hold = plain && says_hold(said);
    let held = || Heard {
        held: true,
        ..Heard::default()
    };
    let mut answered = Vec::new();
    if let Some(id) = item
        && let Some(row) = rows.iter().find(|r| shown_clarify(r) && r.todo.0 == id)
    {
        let option = matches(row);
        if hold && option.is_none() && put_on_hold(tx, row).await? {
            return Ok(held());
        }
        let answer = option.unwrap_or_else(|| typed.to_owned());
        answered.extend(chat_answer(tx, row, &answer, &approves(&answer)).await?);
        return Ok(Heard {
            card: (!answered.is_empty()).then_some(id),
            answered,
            ..Heard::default()
        });
    }
    let open: Vec<&OpenQuestion> = rows.iter().filter(|r| r.shown && !r.on_hold).collect();
    if hold
        && item.is_none()
        && let [row] = open.as_slice()
        && clarification(&row.once_key)
        && matches(row).is_none()
        && put_on_hold(tx, row).await?
    {
        return Ok(held());
    }
    let waiting = |r: &&OpenQuestion| shown_clarify(r) && !r.on_hold;
    let labelled = rows
        .iter()
        .filter(waiting)
        .filter(|r| matches(r).is_some())
        .count();
    let (mut went, mut card) = (Vec::new(), None);
    for r in rows.iter().filter(waiting) {
        if let Some(answer) = matches(r).filter(|_| labelled == 1) {
            answered.extend(chat_answer(tx, r, &answer, &approves(&answer)).await?);
            card = (!answered.is_empty()).then_some(r.todo.0);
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
    Ok(Heard {
        went,
        answered,
        card,
        held: false,
    })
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

#[cfg(test)]
mod tests {
    use super::says_hold;

    #[test]
    fn only_a_message_that_is_nothing_but_a_hold_on_the_question_says_one() {
        for message in [
            "I'll decide later",
            "I’ll decide later.",
            "  let me  decide later! ",
            "Put this question on hold.",
            "나중에 정할게",
            "나중에 정할게요.",
            "아직 정하지 마세요",
        ] {
            assert!(says_hold(message), "{message}");
        }
        for message in [
            "",
            "Later",
            "Hold on",
            "Wait.",
            "나중에",
            "잠깐만",
            "I'll decide later?",
            "I'll decide later, order lunch now.",
            "I'll decide later whether to come",
            "She said I'll decide later",
            "\"I'll decide later\"",
            "I'll decide",
            "I won't decide later",
            "Put this question on hold for the other team",
            "Don't put this question on hold",
            "점심은 나중에 정할게",
            "나중에 정할게 아니라 지금 정하자",
            "나중에 정할게요?",
        ] {
            assert!(!says_hold(message), "{message}");
        }
    }
}
