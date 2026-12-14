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
    fn questions_and_thanks_correct_nothing() {
        for said in [
            "Which paint did you use?",
            "Which source did you use",
            "why is it blue",
            "Did you check the April numbers",
            "Is this the final version",
            "Do you have the sources",
            "Can I see the sources?",
            "Could you tell me which source you used?",
            "Please explain why you picked blue",
            "Let me know where the file is",
            "Would you mind showing me the sources",
            "Thanks!",
            "Thank you so much, looks great.",
            "ok",
            "LGTM 👍",
            "🙏",
            "Thanks! Which source did you use?",
            "어떤 페인트 썼어? ",
            "어떤 자료 썼어",
            "출처가 뭐야",
            "왜 파란색으로 했어",
            "이거 다 끝났나요",
            "어디서 찾았는지 알려줘",
            "출처 설명해 줄래?",
            "고마워요",
            "완벽해요 감사합니다!",
            "오케이 ㅋㅋ",
            "どの色？",
            "ما اللون؟",
            "  ",
        ] {
            assert!(!corrects(said), "{said:?}");
        }
    }

    #[test]
    fn what_is_still_wanted_corrects_even_asked_as_a_question() {
        for said in [
            "Could you change the title to April?",
            "Could you change the title to April",
            "can you please use the April numbers instead?",
            "Would you mind making the door face north?",
            "Can we make it green?",
            "Please change the title to April.",
            "Change the title to April",
            "The shed should be green.",
            "Why? It should be green",
            "Thanks, but the title should say April.",
            "Which paint did you use? The trim should be white.",
            "제목을 4월로 바꿔 줄래?",
            "제목 4월로 바꿔줄 수 있어?",
            "초록색으로 해 주세요",
            "4월로 하면 안 돼?",
            "문은 북쪽으로",
            "왜 파란색이야? 초록색이어야 해",
        ] {
            assert!(corrects(said), "{said:?}");
        }
    }
}
