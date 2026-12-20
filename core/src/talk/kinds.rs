//! Where the pair a turn named (crate::playbook) is stored, and what the person corrected of it (lina#522, lina#537).

use std::collections::BTreeMap;
use std::iter;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::Turn;
use crate::memory::corrections;
use crate::playbook::Pair;
use crate::store::{StoreError, Transaction};
use crate::voice::checks::{Language, language};

/// On the person's message of the turn, like `goal_open` stores what it opened. A second call replaces the first.
const NAME: &str = "UPDATE talk.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('kind', jsonb_build_object('how', $2::text, 'what', $3::text)
            || jsonb_strip_nulls(jsonb_build_object('reading', $4::text)))
    WHERE message_id = (SELECT message_id FROM talk.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

/// What `name` stored, read by the core where a commitment needs the pair (lina#522).
const NAMED: &str = "SELECT native #>> '{kind,how}', native #>> '{kind,what}' FROM talk.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
    ORDER BY message_id DESC LIMIT 1";

/// The label goes on the one reply row the stream showed it above, by its uid.
const LABEL: &str = "UPDATE talk.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('kind_label', $2::text) WHERE uid = $1";

/// The person's newest message of the turn: the one `NAME` marks.
const MINE: &str = "SELECT uid, content FROM talk.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner' ORDER BY message_id DESC LIMIT 1";

/// The person's message just before the correction `$1` in the conversation, and the pair it was sorted under. A
/// correction steered into a running turn shares that turn with the request it corrects.
const BEFORE: &str = "SELECT m.uid, m.native #>> '{kind,how}', m.native #>> '{kind,what}'
    FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id)
    WHERE t.conversation_id = $2 AND m.role = 'user' AND m.speaker = 'owner'
        AND m.message_id < (SELECT message_id FROM talk.messages WHERE uid = $1)
    ORDER BY m.message_id DESC LIMIT 1";

/// Every message of the turn, any of which may hold its correction: one that steered the turn came after the first.
const MESSAGES: &str = "SELECT uid FROM talk.messages WHERE turn_id = $1";

/// The words of the requests the corrections name.
const REQUESTS: &str = "SELECT uid, content FROM talk.messages WHERE uid = ANY($1)";

/// What the earlier notes of the conversation told, by correction id.
const TOLD: &str = "SELECT jsonb_array_elements_text(native -> 'kinds') FROM talk.messages
    WHERE conversation_id = $1 AND native ? 'kinds'";

const NOTE: &str = "[LINA kinds]\n\nThe person corrected how a request of theirs was sorted. Sort a request like one of these their way.";
const SHOWN: usize = 160;

pub async fn name(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    pair: &Pair,
    reading: Option<&str>,
) -> Result<(), StoreError> {
    let what = pair.what.map(|what| what.key.as_str());
    tx.execute(NAME, &[&turn_id, &pair.how.key, &what, &reading])
        .await?;
    Ok(())
}

/// The pair the turn named, if it did. A key the table no longer holds names nothing.
async fn named(tx: &Transaction<'_>, turn_id: Uuid) -> Result<Option<Pair>, StoreError> {
    let Some(row) = tx.query_opt(NAMED, &[&turn_id]).await? else {
        return Ok(None);
    };
    let (how, what): (Option<String>, Option<String>) = (row.get(0), row.get(1));
    Ok(how.and_then(|how| Pair::of(&how, what.as_deref())))
}

/// The language of the person's newest message of the turn; a turn that holds none reads as English.
pub async fn spoken(tx: &Transaction<'_>, turn_id: Uuid) -> Result<Language, StoreError> {
    let words = tx.query_opt(MINE, &[&turn_id]).await?;
    Ok(language(
        words
            .as_ref()
            .map_or("", |row| super::words(row.get::<_, &str>(1))),
    ))
}

/// The label of the pair the turn named, in the person's language, for a card that opens before any reply: none when
/// the turn named nothing.
pub async fn named_label(
    tx: &Transaction<'_>,
    turn_id: Uuid,
) -> Result<Option<String>, StoreError> {
    let Some(pair) = named(tx, turn_id).await? else {
        return Ok(None);
    };
    Ok(Some(pair.label(spoken(tx, turn_id).await?)))
}

/// A pair as the note reads it: the method's key, then `of` and the target's key when there is one.
#[derive(Deserialize, PartialEq)]
struct Sorted {
    how: String,
    what: Option<String>,
}

impl Sorted {
    fn read(&self) -> String {
        match &self.what {
            Some(what) => format!("{} of {what}", self.how),
            None => self.how.clone(),
        }
    }
}

/// Writes the person's correction of this turn's sorting: what the previous request was sorted as, and the pair they
/// meant. Runs after `name`, whose update of the message row makes two calls of one turn take turns.
pub async fn correct(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    conversation: Uuid,
    to: &Pair,
) -> Result<(), StoreError> {
    let to = to.json();
    let messages: Vec<String> = tx
        .query(MESSAGES, &[&turn_id])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    // A turn holds one correction: another call of the turn only changes what the person meant.
    if corrections::resort(tx, &messages, &to).await? {
        return Ok(());
    }
    let Some(mine) = tx.query_opt(MINE, &[&turn_id]).await? else {
        return Ok(());
    };
    let (uid, content): (String, String) = (mine.get(0), mine.get(1));
    let said = super::words(&content);
    // An image sent without words has none to keep.
    if said.trim().is_empty() {
        return Ok(());
    }
    let before = tx.query_opt(BEFORE, &[&uid, &conversation]).await?;
    let (request, from): (Option<String>, Option<Value>) = match before {
        Some(row) => {
            let (how, what): (Option<String>, Option<String>) = (row.get(1), row.get(2));
            (
                Some(row.get(0)),
                how.map(|how| json!({"how": how, "what": what})),
            )
        }
        None => (None, None),
    };
    let detail = json!({"from": from, "to": to, "request": request});
    corrections::add_sorting(tx, conversation, &uid, said, &detail).await
}

/// Tells the turn the person's newest corrections of sorting, once for each, as a hidden note after the opening message
/// (the system prompt and the rows before stay the same bytes).
pub async fn note(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    let told: Vec<String> = tx
        .query(TOLD, &[&turn.conversation.to_string()])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let mut recent = corrections::recent_sorting(tx).await?;
    if recent.iter().all(|one| told.contains(&one.id)) {
        return Ok(());
    }
    recent.reverse();
    let ids: Vec<&str> = recent.iter().map(|one| one.id.as_str()).collect();
    let named: Vec<&str> = recent
        .iter()
        .filter_map(|one| one.detail["request"].as_str())
        .collect();
    let requests: BTreeMap<String, String> = tx
        .query(REQUESTS, &[&named])
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let lines = recent.iter().map(|one| {
        let said = short(&one.said);
        let (from, to) = (sorted(&one.detail["from"]), sorted(&one.detail["to"]));
        let to = to.expect("a correction names what the person meant");
        let meant = match from
            .as_ref()
            .map(|from| (from.how != to.how, from.what != to.what))
        {
            Some((true, false)) => format!("They meant {} (only the method changed).", to.read()),
            Some((false, true)) => format!("They meant {} (only the target changed).", to.read()),
            _ => format!("They meant {}.", to.read()),
        };
        let request = one.detail["request"].as_str();
        match request.and_then(|uid| requests.get(uid)) {
            Some(content) => {
                let from = from.map_or_else(|| "plain talk".to_owned(), |from| from.read());
                let request = short(super::words(content));
                format!(
                    "- \"{request}\" was sorted as {from}. The person said: \"{said}\". {meant}"
                )
            }
            None => format!("- The person said: \"{said}\". {meant}"),
        }
    });
    let content = iter::once(NOTE.to_owned())
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n");
    super::insert_note(tx, turn, &content, json!({"kinds": ids})).await
}

/// A pair of a correction's `detail`; JSON null (no earlier request, or one that named nothing) is none.
fn sorted(pair: &Value) -> Option<Sorted> {
    Sorted::deserialize(pair).ok()
}

/// One line of at most `SHOWN` characters.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= SHOWN {
        return line;
    }
    let cut: String = line.chars().take(SHOWN - 3).collect();
    format!("{}...", cut.trim_end())
}

pub async fn label(tx: &Transaction<'_>, uid: &str, phrase: &str) -> Result<(), StoreError> {
    tx.execute(LABEL, &[&uid, &phrase]).await?;
    Ok(())
}
