//! The kinds of request (lina#522): the table the core reads from `library/kinds.yaml` at build time, and where the
//! kind a turn named is stored.

use std::sync::LazyLock;

use serde::Deserialize;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

/// Embedded, never read from the home: a file written at runtime cannot change a kind.
const SOURCE: &str = include_str!("../../../../library/kinds.yaml");

/// On the person's message of the turn, like `goal_open` stores what it opened. A second call replaces the first.
const NAME: &str = "UPDATE talk.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('kind', jsonb_strip_nulls(jsonb_build_object('key', $2::text, 'reading', $3::text)))
    WHERE message_id = (SELECT message_id FROM talk.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

/// What `name` stored, read by the core where a commitment needs the kind (lina#522).
const NAMED: &str = "SELECT native #>> '{kind,key}' FROM talk.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
    ORDER BY message_id DESC LIMIT 1";

/// The label goes on the one reply row the stream showed it above, by its uid.
const LABEL: &str = "UPDATE talk.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('kind_label', $2::text) WHERE uid = $1";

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

/// The kind the turn named, if it named one in the table. A key the table no longer holds reads as none.
pub async fn named(
    tx: &Transaction<'_>,
    turn_id: Uuid,
) -> Result<Option<&'static Kind>, StoreError> {
    let key: Option<String> = tx
        .query_opt(NAMED, &[&turn_id])
        .await?
        .and_then(|row| row.get(0));
    Ok(key.and_then(|key| get(&key)))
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
