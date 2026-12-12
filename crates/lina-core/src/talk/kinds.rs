//! The kinds of request (lina#522): the table the core reads from `library/kinds.yaml` at build time, and where the
//! kind a turn named is stored.

use std::iter;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::json;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::Turn;
use crate::store::{StoreError, Transaction};

/// Embedded, never read from the home: a file written at runtime cannot change a kind.
const SOURCE: &str = include_str!("../../../../library/kinds.yaml");

/// On the person's message of the turn, like `goal_open` stores what it opened. A second call replaces the first.
const NAME: &str = "UPDATE talk.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('kind', jsonb_strip_nulls(jsonb_build_object('key', $2::text, 'reading', $3::text)))
    WHERE message_id = (SELECT message_id FROM talk.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

/// What `name` stored, read by the core where a commitment needs the kind (lina#522). No row: the turn holds no message
/// of the person.
const NAMED: &str = "SELECT native #>> '{kind,key}' FROM talk.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
    ORDER BY message_id DESC LIMIT 1";

/// The label goes on the one reply row the stream showed it above, by its uid.
const LABEL: &str = "UPDATE talk.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('kind_label', $2::text) WHERE uid = $1";

/// The words of the person's newest message of the turn: the one `NAME` marks.
const MINE: &str = "SELECT uid, content FROM talk.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner' ORDER BY message_id DESC LIMIT 1";

/// The person's message of the newest earlier turn of the conversation, and the kind it was sorted under.
const BEFORE: &str = "SELECT m.uid, m.native #>> '{kind,key}' FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id)
    WHERE t.conversation_id = $2 AND t.seq < (SELECT seq FROM talk.turns WHERE turn_id = $1)
        AND m.role = 'user' AND m.speaker = 'owner'
    ORDER BY t.seq DESC, m.message_id DESC LIMIT 1";

/// A turn holds one row: another call of the turn only changes the kind the person meant.
const REWRITE: &str =
    "UPDATE memory.corrections SET detail = jsonb_set(detail, '{to}', to_jsonb($2::text))
    WHERE about = 'sorting' AND message_uid IN (SELECT uid FROM talk.messages WHERE turn_id = $1)";

const CORRECT: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'sorting', $4)";

/// What the earlier notes of the conversation told, by correction id.
const TOLD: &str = "SELECT jsonb_array_elements_text(native -> 'kinds') FROM talk.messages
    WHERE conversation_id = $1 AND native ? 'kinds'";

/// The agent's own rows only: the row policy of the table keeps the others out.
const RECENT: &str =
    "SELECT c.correction_id::text, c.said, c.detail ->> 'from', c.detail ->> 'to', m.content
    FROM memory.corrections AS c LEFT JOIN talk.messages AS m ON m.uid = c.detail ->> 'request'
    WHERE c.about = 'sorting' ORDER BY c.at DESC, c.correction_id DESC LIMIT 5";

const NOTE: &str = "[LINA kinds]\n\nThe person corrected how a request of theirs was sorted. Sort a request like one of these their way.";
const SHOWN: usize = 160;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    pub kinds: Vec<Kind>,
    pub rules: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kind {
    pub key: String,
    pub phrase: String,
    pub route: Route,
    pub when: String,
    pub skills: Vec<String>,
    /// What the kind tool hands back for this kind instead of the usual sentence.
    pub next: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    Answer,
    Chat,
    Goal,
}

pub fn table() -> &'static Table {
    static TABLE: LazyLock<Table> = LazyLock::new(|| {
        serde_norway::from_str(SOURCE).expect("library/kinds.yaml holds the table of kinds")
    });
    &TABLE
}

pub fn get(key: &str) -> Option<&'static Kind> {
    table().kinds.iter().find(|kind| kind.key == key)
}

pub async fn name(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    key: &str,
    reading: Option<&str>,
) -> Result<(), StoreError> {
    tx.execute(NAME, &[&turn_id, &key, &reading]).await?;
    Ok(())
}

/// Where a turn stands on sorting its request.
pub enum Sorted {
    /// The turn holds no message of the person (a routine, a todo that went ahead, the end of a goal opened it), so
    /// there is no request to sort.
    NoRequest,
    /// The person's request has no kind yet: none named, or a key the table no longer holds.
    Unnamed,
    Named(&'static Kind),
}

pub async fn named(tx: &Transaction<'_>, turn_id: Uuid) -> Result<Sorted, StoreError> {
    let Some(row) = tx.query_opt(NAMED, &[&turn_id]).await? else {
        return Ok(Sorted::NoRequest);
    };
    let key: Option<String> = row.get(0);
    Ok(key
        .and_then(|key| get(&key))
        .map_or(Sorted::Unnamed, Sorted::Named))
}

/// Writes the person's correction of this turn's sorting: what the previous request was sorted as, and the kind they
/// meant. Runs after `name`, whose update of the message row makes two calls of one turn take turns.
pub async fn correct(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    conversation: Uuid,
    to: &str,
) -> Result<(), StoreError> {
    if tx.execute(REWRITE, &[&turn_id, &to]).await? > 0 {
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
    let before = tx.query_opt(BEFORE, &[&turn_id, &conversation]).await?;
    let (request, from): (Option<String>, Option<String>) =
        before.map_or((None, None), |row| (row.get(0), row.get(1)));
    let detail = Json(json!({"from": from, "to": to, "request": request}));
    tx.execute(CORRECT, &[&conversation, &uid, &said, &detail])
        .await?;
    Ok(())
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
    let mut rows = tx.query(RECENT, &[]).await?;
    if rows.iter().all(|row| told.contains(&row.get(0))) {
        return Ok(());
    }
    rows.reverse();
    let ids: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    let lines = rows.iter().map(|row| {
        let said = short(row.get(1));
        let to: &str = row.get(3);
        match row.get::<_, Option<&str>>(4) {
            Some(content) => {
                let from = row.get::<_, Option<&str>>(2).unwrap_or("no kind");
                let request = short(super::words(content));
                format!("- \"{request}\" was sorted as {from}. The person said: \"{said}\". They meant {to}.")
            }
            None => format!("- The person said: \"{said}\". They meant {to}."),
        }
    });
    let content = iter::once(NOTE.to_owned())
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n");
    super::insert_note(tx, turn, &content, json!({"kinds": ids})).await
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    #[test]
    fn the_table_loads_with_unique_keys_and_skills_that_exist() {
        let kinds = &table().kinds;
        assert_eq!(kinds.len(), 18);
        let keys: BTreeSet<_> = kinds.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(keys.len(), kinds.len());
        let skills = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library/skills");
        for kind in kinds {
            assert!(!kind.phrase.is_empty(), "{}", kind.key);
            assert!(
                kind.route != Route::Answer || kind.skills.is_empty(),
                "{} answers under the base rules and holds no skills",
                kind.key
            );
            for skill in &kind.skills {
                let file = skills.join(skill).join("SKILL.md");
                assert!(
                    file.is_file(),
                    "{} names {skill}, which has no SKILL.md",
                    kind.key
                );
            }
        }
        assert_eq!(get("tidy-up").map(|k| k.phrase.as_str()), Some("Tidy up"));
        assert!(get("not-a-kind").is_none());
    }
}
