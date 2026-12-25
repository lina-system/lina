// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! An agent's own episodes, for a refiner that reads them once each (lina#96): one conversation on one day, or one
//! finished goal. The refiner's mark on a conversation is the last turn it read.

use uuid::Uuid;

use crate::memory::refine;
use crate::store::{StoreError, Transaction};
use crate::talk::records::{self, EPISODE_LINES};

/// Characters of one reading. A longer day or goal is read in several, all of the same episode.
const MOST: i64 = 12_000;

/// What a refiner reads at once: whole turns of one episode.
pub(crate) struct Episode {
    /// The same for every reading of the episode.
    pub(crate) key: String,
    pub(crate) goal: Option<Uuid>,
    pub(crate) day: String,
    /// The system prompt of the conversation, which says what the agent knew of itself in it.
    pub(crate) prompt: String,
    pub(crate) lines: Vec<Line>,
    /// Whether a line is longer than one reading and was cut.
    pub(crate) cut: bool,
    conversation: Uuid,
    to_turn: i64,
}

pub(crate) struct Line {
    pub(crate) message: i64,
    pub(crate) uid: String,
    pub(crate) revision: String,
    /// The agent said it; the person typed every other line.
    pub(crate) own: bool,
    pub(crate) text: String,
    /// The local hour it was said.
    pub(crate) hour: i32,
}

impl Episode {
    /// Names this reading apart from the others of its episode.
    pub(crate) fn subject(&self) -> String {
        format!("{}:{}", self.key, self.to_turn)
    }

    pub(crate) async fn read(&self, tx: &Transaction<'_>, refiner: &str) -> Result<(), StoreError> {
        let conversation = self.conversation.to_string();
        refine::set_mark(tx, refiner, &conversation, &self.to_turn.to_string()).await
    }

    /// Whether every line still says what was read. It locks the messages, before any lock a store takes after it.
    pub(crate) async fn stands(&self, tx: &Transaction<'_>) -> Result<bool, StoreError> {
        let ids: Vec<i64> = self.lines.iter().map(|l| l.message).collect();
        let held = records::lock_context_messages(tx, &ids).await?;
        Ok(self
            .lines
            .iter()
            .all(|l| held.get(&l.message).and_then(Option::as_deref) == Some(&l.revision)))
    }
}

/// The oldest episode of the calling agent with a turn `refiner` has not read. Without `goals` a finished goal is passed
/// over and stays unread.
pub(crate) async fn next(
    tx: &Transaction<'_>,
    refiner: &str,
    timezone: &str,
    goals: bool,
) -> Result<Option<Episode>, StoreError> {
    let finished = if goals {
        records::finished_goals(tx, timezone).await?
    } else {
        Vec::new()
    };
    let sessions: Vec<Uuid> = finished.iter().map(|g| g.conversation).collect();
    let unread = format!(
        "SELECT e.conversation_id, e.system_prompt
         FROM ({EPISODE_LINES}) AS e
         WHERE e.seq > coalesce((SELECT mark.mark::bigint FROM memory.refine_marks AS mark
                                 WHERE mark.refiner = $1 AND mark.subject = e.conversation_id::text), 0)
             AND (e.kind = 'app' OR e.conversation_id = ANY($2))
         ORDER BY e.began, e.message_id LIMIT 1"
    );
    let Some(row) = tx.query_opt(&unread, &[&refiner, &sessions]).await? else {
        return Ok(None);
    };
    let (conversation, prompt): (Uuid, String) = (row.get(0), row.get(1));
    let goal = finished
        .into_iter()
        .find(|g| g.conversation == conversation);
    let turns = format!(
        "SELECT e.seq, to_char(e.began AT TIME ZONE $3::text, 'YYYY-MM-DD'), sum(char_length(e.text))::bigint
         FROM ({EPISODE_LINES}) AS e
         WHERE e.conversation_id = $2
             AND e.seq > coalesce((SELECT mark.mark::bigint FROM memory.refine_marks AS mark
                                   WHERE mark.refiner = $1 AND mark.subject = $2::text), 0)
         GROUP BY e.seq, e.began ORDER BY e.seq LIMIT 200"
    );
    let turns = tx
        .query(&turns, &[&refiner, &conversation, &timezone])
        .await?;
    let Some(first) = turns.first() else {
        return Ok(None);
    };
    let (from_turn, mut to_turn): (i64, i64) = (first.get(0), first.get(0));
    let day: String = first.get(1);
    let mut size: i64 = first.get(2);
    let cut = size > MOST;
    for turn in &turns[1..] {
        size += turn.get::<_, i64>(2);
        if size > MOST || (goal.is_none() && turn.get::<_, &str>(1) != day) {
            break;
        }
        to_turn = turn.get(0);
    }
    let lines = format!(
        "SELECT e.message_id, e.uid, e.revision, e.own, e.text,
             extract(hour FROM e.at AT TIME ZONE $4::text)::integer
         FROM ({EPISODE_LINES}) AS e
         WHERE e.conversation_id = $1 AND e.seq BETWEEN $2 AND $3
         ORDER BY e.seq, e.message_id"
    );
    let mut room = usize::try_from(MOST).unwrap_or(0);
    let mut kept = Vec::new();
    for row in tx
        .query(&lines, &[&conversation, &from_turn, &to_turn, &timezone])
        .await?
    {
        let text: String = row.get::<_, String>(4).chars().take(room).collect();
        room -= text.chars().count();
        if text.is_empty() {
            break;
        }
        kept.push(Line {
            message: row.get(0),
            uid: row.get(1),
            revision: row.get(2),
            own: row.get(3),
            text,
            hour: row.get(5),
        });
    }
    let (key, goal, day) = match goal {
        Some(goal) => (format!("goal:{}", goal.id), Some(goal.id), goal.day),
        None => (format!("conversation:{conversation}:{day}"), None, day),
    };
    Ok(Some(Episode {
        key,
        goal,
        day,
        prompt,
        lines: kept,
        cut,
        conversation,
        to_turn,
    }))
}
