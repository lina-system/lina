//! How a request is sorted (lina#522, lina#537): the table the core reads from `library/workflows/index.yaml` and the
//! part files beside it at build time, and where the pair a turn named is stored.

use std::collections::BTreeMap;
use std::iter;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::Turn;
use crate::memory::corrections;
use crate::store::{StoreError, Transaction};
use crate::voice::checks::{Language, language};

/// Embedded, never read from the home: a file written at runtime cannot change a part.
const SOURCE: &str = include_str!("../../../../library/workflows/index.yaml");

/// `(key, file text)` of each part file, by key.
const HOW: &[(&str, &str)] = &include!(concat!(env!("OUT_DIR"), "/how_parts.rs"));
const WHAT: &[(&str, &str)] = &include!(concat!(env!("OUT_DIR"), "/what_parts.rs"));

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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    pub how: Vec<How>,
    pub what: Vec<What>,
    pub rules: Vec<String>,
}

/// A method: what the person wants done, whatever it is done to.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct How {
    pub key: String,
    pub when: String,
    /// By language code. `with` holds `{what}` where the target's piece goes.
    pub label: BTreeMap<String, Phrases>,
    #[serde(skip)]
    pub part: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phrases {
    pub with: String,
    pub alone: String,
}

/// A target: what the method is done to.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct What {
    pub key: String,
    pub when: String,
    /// The piece a method's `with` phrase takes, by language code.
    pub label: BTreeMap<String, String>,
    #[serde(skip)]
    pub part: &'static str,
}

/// The text after a part file's front matter.
fn part(folder: &str, parts: &'static [(&str, &'static str)], key: &str) -> &'static str {
    let (_, file) = parts
        .iter()
        .find(|(name, _)| *name == key)
        .unwrap_or_else(|| panic!("library/workflows/{folder}/{key}.md is missing"));
    file.strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .unwrap_or_else(|| {
            panic!(
                "library/workflows/{folder}/{key}.md starts with no front matter between --- lines"
            )
        })
        .1
        .trim()
}

pub fn table() -> &'static Table {
    static TABLE: LazyLock<Table> = LazyLock::new(|| {
        let mut table: Table = serde_norway::from_str(SOURCE)
            .expect("library/workflows/index.yaml holds the table of methods and targets");
        for how in &mut table.how {
            assert!(
                how.label.contains_key("en"),
                "method {} has no en label",
                how.key
            );
            how.part = part("how", HOW, &how.key);
        }
        for what in &mut table.what {
            assert!(
                what.label.contains_key("en"),
                "target {} has no en label",
                what.key
            );
            what.part = part("what", WHAT, &what.key);
        }
        table
    });
    &TABLE
}

/// The method and the target a request is sorted by. The two are chosen on their own, so any pair is one.
#[derive(Clone, Copy)]
pub struct Pair {
    pub how: &'static How,
    pub what: Option<&'static What>,
}

impl Pair {
    /// `None` when a key is not in the table.
    pub fn of(how: &str, what: Option<&str>) -> Option<Self> {
        let table = table();
        Some(Self {
            how: table.how.iter().find(|how_of| how_of.key == how)?,
            what: match what {
                Some(key) => Some(table.what.iter().find(|what_of| what_of.key == key)?),
                None => None,
            },
        })
    }

    /// The short phrase a client shows, in the person's language; one the table has no words for reads as English.
    pub fn label(&self, language: Language) -> String {
        let code = match language {
            Language::Korean => "ko",
            Language::English => "en",
            Language::Spanish => "es",
            Language::Russian => "ru",
            Language::Japanese => "ja",
        };
        let phrases = self.how.label.get(code).unwrap_or(&self.how.label["en"]);
        match self.what {
            Some(what) => {
                let piece = what.label.get(code).unwrap_or(&what.label["en"]);
                phrases.with.replace("{what}", piece)
            }
            None => phrases.alone.clone(),
        }
    }

    /// What the `kind` tool hands the agent: the target's part and the method's part, the turn's playbook. Each part
    /// opens with its own heading, so the two are told apart without one added here.
    pub fn playbook(&self) -> String {
        let target = self
            .what
            .map_or_else(String::new, |what| format!("{}\n\n", what.part));
        format!("[LINA playbook]\n\n{target}{}", self.how.part)
    }

    fn json(&self) -> Value {
        json!({"how": self.how.key, "what": self.what.map(|what| &what.key)})
    }
}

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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use super::*;

    const PART_MAX: usize = 1_500;

    fn files(folder: &str) -> BTreeSet<String> {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../library/workflows")
            .join(folder);
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
            .map(|path| path.file_stem().unwrap().to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn keys_are_unique_and_every_key_has_a_part_and_every_part_a_key() {
        let table = table();
        let how: BTreeSet<_> = table.how.iter().map(|how| how.key.clone()).collect();
        let what: BTreeSet<_> = table.what.iter().map(|what| what.key.clone()).collect();
        assert_eq!(how.len(), table.how.len());
        assert_eq!(what.len(), table.what.len());
        assert!(
            how.is_disjoint(&what),
            "a key names a method or a target, not both"
        );
        assert_eq!(how, files("how"));
        assert_eq!(what, files("what"));
        let parts = table
            .how
            .iter()
            .map(|how| (&how.key, how.part))
            .chain(table.what.iter().map(|what| (&what.key, what.part)));
        for (key, part) in parts {
            assert!(!part.is_empty(), "{key} has no text after its front matter");
            assert!(
                part.chars().count() <= PART_MAX,
                "{key} is longer than {PART_MAX} characters"
            );
        }
    }

    #[test]
    fn every_method_and_target_has_english_and_korean_words() {
        let table = table();
        for how in &table.how {
            for code in ["en", "ko"] {
                let phrases = &how.label[code];
                assert_eq!(
                    phrases.with.matches("{what}").count(),
                    1,
                    "{} {code}",
                    how.key
                );
                assert!(
                    !phrases.alone.is_empty() && !phrases.alone.contains("{what}"),
                    "{} {code}",
                    how.key
                );
            }
        }
        for what in &table.what {
            for code in ["en", "ko"] {
                assert!(!what.label[code].is_empty(), "{} {code}", what.key);
            }
        }
    }

    #[test]
    fn a_pair_is_built_from_keys_and_read_in_the_language_of_the_person() {
        let table = table();
        let (how, what) = (&table.how[0], &table.what[0]);
        assert!(Pair::of("not-a-method", None).is_none());
        assert!(Pair::of(&how.key, Some("not-a-target")).is_none());
        let pair = Pair::of(&how.key, Some(&what.key)).unwrap();
        assert_eq!(
            pair.label(Language::English),
            how.label["en"].with.replace("{what}", &what.label["en"])
        );
        assert_eq!(
            pair.label(Language::Korean),
            how.label["ko"].with.replace("{what}", &what.label["ko"])
        );
        // A language the table has no words for reads as English.
        assert_eq!(pair.label(Language::Russian), pair.label(Language::English));
        let alone = Pair::of(&how.key, None).unwrap();
        assert_eq!(alone.label(Language::Korean), how.label["ko"].alone);
    }
}
