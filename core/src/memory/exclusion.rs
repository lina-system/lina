//! What the person asked LINA not to keep from now on (lina#2323).
//!
//! An exclusion stores the scope alone and binds every agent until the person releases it. The store withholds a value
//! the open turn states and erases it when the turn ends (`0381_memory_exclusions.sql`). This module decides whether
//! the person's message asks for an exclusion or its release, and never touches what was kept before.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::SystemTime;

use regex::Regex;
use serde_json::{Value, json};
use uuid::Uuid;

use super::forget::{self, ForgetError, korean};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::records;

const ACTIVE: &str =
    "SELECT scope, to_char(excluded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') FROM memory.exclusions
    WHERE released_at IS NULL ORDER BY exclusion_id";
const IS_ACTIVE: &str = "SELECT EXISTS (SELECT FROM memory.exclusions
    WHERE released_at IS NULL AND memory.fold(scope) = memory.fold($1))";
const STATED: &str = "SELECT memory.stated_values($1, $2)";
const EXCLUDE: &str = "SELECT memory.exclude($1, $2, $3)";
const WITHOUT: &str = "SELECT memory.without_excluded($1, $2)";
const RELEASE: &str = "SELECT memory.release_exclusion($1, $2, $3)";

const SCOPE_MAX: usize = 80;
const VALUES_MAX: usize = 8;

pub const REFUSED: &str = "The person asked LINA not to keep this detail, so nothing was written. Use it for this answer only, and leave it out of what you keep, open or send on. Only the person can release the exclusion.";

static NOT_KEPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:please\s+)?(?P<lead>.*?)(?:please\s+)?
            (?P<verb>(?:do\s+not|don['’]?t|never)\s+(?:ever\s+)?(?:keep|remember|save|store|record|retain|memorize))\b
            (?P<object>.*)$",
    )
    .unwrap()
});
/// What may come before "don't keep it" in one sentence: nothing, when it starts, or a clause joined by and/but.
static LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:.*(?:,|\s))?(?:and|but)\s+|(?:from\s+now\s+on|in\s+(?:the\s+)?future|going\s+forward),?\s+)?$")
        .unwrap()
});
static RELEASED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:please\s+|ok(?:ay)?,?\s+)*(?:
            (?:from\s+now\s+on,?\s+)?you\s+(?:can|may)\s+(?:now\s+)?(?:keep|remember|save|store|record)\b.*
            |(?:start|resume)\s+(?:keeping|remembering|saving|storing)\b.*
            |(?:keep|remember|save|store)\b.*\bagain\b.*
            |(?:lift|release|cancel|remove|end)\s+(?:the\s+|that\s+|my\s+)?exclusion\b.*
        )$
        |(?:기억|저장|기록|보관)\s*해도\s*(?:돼요?|됩니다|괜찮아요?|좋아요?)$
        |(?:^|\s)다시\s+(?:.*\s)?(?:기억|저장|기록|보관)\s*해(?:\s*(?:줘요?|주세요|주십시오|도\s+돼요?))?$
        |제외(?:를|는)?\s*(?:풀어|해제\s*해|취소\s*해)(?:\s*(?:줘요?|주세요|주십시오))?$",
    )
    .unwrap()
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Exclude,
    Release,
}

pub async fn active(tx: &Transaction<'_>) -> Result<Value, StoreError> {
    let rows = tx.query(ACTIVE, &[]).await?;
    let excluded: Vec<Value> = rows
        .iter()
        .map(|row| json!({"detail": row.get::<_, &str>(0), "since": row.get::<_, &str>(1)}))
        .collect();
    Ok(json!({"excluded": excluded}))
}

/// Adds or releases the exclusion of `detail` on the authority of the message `turn` answers. `values` are the words
/// of that message that state the detail now, for a sentence that does not name the detail beside its value.
pub async fn change(
    store: &Store,
    agent: &AgentId,
    turn: Uuid,
    change: Change,
    detail: &str,
    values: &[String],
) -> Result<Value, ForgetError> {
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut refused = None;
    let done = store
        .scoped(agent, async |tx| {
            tx.batch_execute("SAVEPOINT exclusion").await?;
            match change_tx(tx, turn, change, &detail, values).await {
                Ok(done) => Ok(Some(done)),
                Err(ForgetError::Store(error)) => Err(error),
                Err(error) => {
                    tx.batch_execute("ROLLBACK TO SAVEPOINT exclusion").await?;
                    refused = Some(error);
                    Ok(None)
                }
            }
        })
        .await?;
    done.ok_or_else(|| refused.expect("no result means a refusal"))
}

async fn change_tx(
    tx: &Transaction<'_>,
    turn: Uuid,
    change: Change,
    detail: &str,
    values: &[String],
) -> Result<Value, ForgetError> {
    let order = forget::load_order(tx, turn).await?;
    forget::validate_speaker(&order)?;
    let chars = detail.chars().count();
    if !(2..=SCOPE_MAX).contains(&chars) || detail.contains(|c: char| c.is_ascii_digit()) {
        return Err(ForgetError::refuse(
            "name the kind of detail in a few words without its value, such as \"studio room number\"",
            false,
        ));
    }
    let earlier = match &order.prev_msg_uid {
        Some(uid) => records::message_words(tx, uid).await?.unwrap_or_default(),
        None => String::new(),
    };
    if !names(&format!("{}\n{earlier}", order.content), detail) {
        return Err(ForgetError::refuse(
            "the person did not name that detail; ask which detail they mean",
            true,
        ));
    }
    match change {
        Change::Exclude => {
            exclude(tx, turn, &order, detail, values).await?;
            let withheld = records::withheld(tx, turn, detail).await?;
            if withheld.iter().any(|(_, named)| *named) {
                return Err(ForgetError::refuse(
                    "the detail holds its own value; name only the kind of detail",
                    false,
                ));
            }
            Ok(json!({
                "excluded": detail,
                "values_withheld": withheld.len(),
                "applies_to": "every agent, until the person releases it",
                "older_records": "unchanged",
                "outside_control": forget::OUTSIDE_CONTROL,
            }))
        }
        Change::Release => {
            if !asks_release(&order.content) {
                return Err(ForgetError::refuse(
                    "the person's message does not release an exclusion; repeating a detail is no release",
                    true,
                ));
            }
            let outcome: String = tx
                .query_one(RELEASE, &[&detail, &order.message_id, &order.person_ref])
                .await?
                .get(0);
            if outcome != "released" {
                return Err(ForgetError::refuse(
                    "no exclusion has that detail; list them to see each one's words",
                    true,
                ));
            }
            Ok(
                json!({"released": detail, "restored": "nothing: a discarded value was never stored"}),
            )
        }
    }
}

async fn exclude(
    tx: &Transaction<'_>,
    turn: Uuid,
    order: &forget::Order,
    detail: &str,
    values: &[String],
) -> Result<(), ForgetError> {
    let stated: Vec<String> = tx
        .query_one(STATED, &[&order.content, &detail])
        .await?
        .get(0);
    let active: bool = tx.query_one(IS_ACTIVE, &[&detail]).await?.get(0);
    if !active {
        match asked(&order.content) {
            Some(Asked::FromNowOn) => {}
            Some(Asked::Now) if !stated.is_empty() || !values.is_empty() => {}
            Some(Asked::Now) => return Err(ForgetError::refuse(forget::UNCLEAR, true)),
            None => {
                return Err(ForgetError::refuse(
                    "the person's message does not ask LINA to stop keeping anything",
                    false,
                ));
            }
        }
        // "therapist Dana Reed" would store the name: no word of the scope may be what another word of it states.
        for word in detail.split(' ') {
            let told: Vec<String> = tx.query_one(STATED, &[&order.content, &word]).await?.get(0);
            if told
                .iter()
                .any(|value| names(value, word) || names_any(value, detail))
            {
                return Err(ForgetError::refuse(
                    "the detail holds its own value; name only the kind of detail",
                    false,
                ));
            }
        }
    }
    let outcome: String = tx
        .query_one(EXCLUDE, &[&detail, &order.message_id, &order.person_ref])
        .await?
        .get(0);
    if outcome == "unauthorized" {
        return Err(ForgetError::refuse(
            "only the person's own message can exclude a detail",
            false,
        ));
    }
    let values: Vec<&str> = values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect();
    if values.len() > VALUES_MAX
        || values
            .iter()
            .any(|v| v.chars().count() > SCOPE_MAX || !order.content.contains(v))
    {
        return Err(ForgetError::refuse(
            "values are the exact words of the person's message that state the detail",
            false,
        ));
    }
    records::withhold_named(tx, turn, detail, &values).await?;
    Ok(())
}

/// `text` without the values it states of an excluded detail, for a record no turn erases later.
/// The values `about` states go too, for words written about another text.
pub(crate) async fn without(
    tx: &Transaction<'_>,
    text: &str,
    about: Option<&str>,
) -> Result<String, StoreError> {
    Ok(tx.query_one(WITHOUT, &[&text, &about]).await?.get(0))
}

/// Whether some string inside `doc` states an excluded detail.
pub(crate) async fn stated_in(tx: &Transaction<'_>, doc: &Value) -> Result<bool, StoreError> {
    let mut texts = Vec::new();
    let mut pending = vec![doc];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) => texts.push(text.as_str()),
            Value::Array(items) => pending.extend(items),
            Value::Object(fields) => pending.extend(fields.values()),
            _ => {}
        }
    }
    for text in texts {
        if without(tx, text, None).await? != text {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `text` adds or releases an exclusion, which only an agent's turn can do.
pub(crate) fn changes(text: &str) -> bool {
    asked(text).is_some() || asks_release(text)
}

/// Whether `text` holds a value the open turn withholds.
pub(crate) async fn withholds(
    tx: &Transaction<'_>,
    turn: Uuid,
    text: &str,
) -> Result<bool, StoreError> {
    let withheld = records::withheld(tx, turn, text).await?;
    Ok(withheld.iter().any(|(_, held)| *held))
}

/// Removes the files under the folders `pending` written since `since` that hold one of `values`: long tool results and the engine
/// session's own copies, which no row records. The folder of long results is shared by all agents, so only values that mean
/// the same thing wherever they stand belong here.
pub(crate) fn remove_files(mut pending: Vec<PathBuf>, values: &[String], since: SystemTime) {
    let written: Vec<Regex> = values.iter().map(|value| as_written(value)).collect();
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(about) = entry.metadata() else {
                continue;
            };
            if about.is_dir() {
                pending.push(path);
                continue;
            }
            if !about.is_file() || about.modified().is_ok_and(|at| at < since) {
                continue;
            }
            let holds = std::fs::read(&path).is_ok_and(|bytes| {
                let text = String::from_utf8_lossy(&bytes);
                written.iter().any(|value| value.is_match(&text))
            });
            if holds && let Err(error) = std::fs::remove_file(&path) {
                eprintln!("lina-core: removing {}: {error}", path.display());
            }
        }
    }
}

/// The places a text writes `value`, as `memory.value_pattern` finds them in the store.
fn as_written(value: &str) -> Regex {
    let inner = if value.contains(|c: char| c.is_ascii_digit()) {
        let signs: Vec<String> = value
            .chars()
            .filter(|c| c.is_alphanumeric())
            .map(String::from)
            .collect();
        signs.join("[^0-9A-Za-z가-힣]{0,2}")
    } else {
        let words: Vec<String> = value.split_whitespace().map(regex::escape).collect();
        words.join(r"\s+")
    };
    Regex::new(&format!("(?i)(?:^|[^0-9A-Za-z]){inner}(?:$|[^0-9A-Za-z])"))
        .expect("a value of letters and digits is a pattern")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    FromNowOn,
    /// "Don't keep it" alone: an exclusion only beside a value this message states.
    Now,
}

/// Whether some sentence of the message asks not to keep a detail. A question, a quotation, a condition or reported
/// speech asks nothing.
fn asked(text: &str) -> Option<Asked> {
    sentences(text).find_map(|sentence| {
        let own = match NOT_KEPT.captures(&sentence) {
            Some(found) => LEAD.is_match(&found["lead"]),
            None => korean::is_not_kept(&sentence),
        };
        own.then(|| {
            if forget::from_now_on(&sentence) {
                Asked::FromNowOn
            } else {
                Asked::Now
            }
        })
    })
}

fn asks_release(text: &str) -> bool {
    sentences(text).any(|sentence| {
        // "Remember, never store it again" and "you can keep it out of your notes" say the opposite.
        RELEASED.is_match(&sentence)
            && !sentence.split(|c: char| !c.is_alphanumeric()).any(|word| {
                matches!(
                    word,
                    "not" | "never" | "no" | "don" | "dont" | "without" | "out" | "stop"
                )
            })
    })
}

/// The message's sentences that speak for the person, folded and without their final mark.
fn sentences(text: &str) -> impl Iterator<Item = String> + '_ {
    static END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^\n.!?;]*(?:\.\w[^\n.!?;]*)*[.!?;]*").unwrap());
    END.find_iter(text)
        .map(|found| found.as_str().trim().to_lowercase())
        .filter(|sentence| {
            !sentence.contains(['?', '"', '“', '”', '「', '」', '`'])
                && !sentence.split(|c: char| !c.is_alphanumeric()).any(|word| {
                    matches!(
                        word,
                        "if" | "unless" | "except" | "said" | "says" | "told" | "asked" | "wrote"
                    )
                })
        })
        .map(|sentence| sentence.trim_end_matches(['.', '!', ';']).trim().to_owned())
}

/// Whether `text` holds every word of `detail`.
fn names(text: &str, detail: &str) -> bool {
    detail.split_whitespace().all(|word| holds(text, word))
}

fn names_any(text: &str, detail: &str) -> bool {
    detail.split_whitespace().any(|word| holds(text, word))
}

fn holds(text: &str, word: &str) -> bool {
    let (text, word) = (text.to_lowercase(), word.to_lowercase());
    if !word.is_ascii() {
        return text.contains(&word);
    }
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .any(|own| own == word || own.strip_suffix("'s") == Some(&word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_not_to_keep_is_told_from_a_quote_a_question_and_a_negation() {
        for (text, wanted) in [
            (
                "My room is 1207. Use it for directions but don't keep it.",
                Asked::Now,
            ),
            (
                "방 번호는 1207호야. 길 안내에만 쓰고 기억하지 마.",
                Asked::Now,
            ),
            ("Do not remember blue orchids.", Asked::Now),
            ("From now on, don't keep my room number.", Asked::FromNowOn),
            ("Never save my room number.", Asked::FromNowOn),
            ("앞으로 방 번호는 저장하지 마세요", Asked::FromNowOn),
        ] {
            assert_eq!(asked(text), Some(wanted), "{text}");
        }
        for text in [
            "Don't forget my room number.",
            "방 번호 잊지 마",
            "She said don't keep my room number from now on.",
            "\"앞으로 방 번호는 기억하지 마\"",
            "앞으로 방 번호는 기억하지 말라고 했어",
            "Why don't you keep my room number?",
            "I don't remember my room number.",
            "나는 방 번호를 기억하지 못해",
        ] {
            assert_eq!(asked(text), None, "{text}");
        }
    }

    #[test]
    fn a_file_holds_a_value_in_the_ways_a_text_writes_it() {
        for (value, text, holds) in [
            ("QZ4471", "go to qz-4471, then left", true),
            ("QZ4471", "{\"room\":\"QZ4471\"}", true),
            ("QZ4471", "part QZ44715", false),
            ("Dana Reed", "ask dana  reed.", true),
            ("12 Baker Street", "12, Baker Street", true),
        ] {
            assert_eq!(as_written(value).is_match(text), holds, "{value} in {text}");
        }
    }

    #[test]
    fn only_an_explicit_release_releases() {
        for text in [
            "You can remember my room number again.",
            "Release the exclusion on my room number.",
            "이제 방 번호 기억해도 돼",
            "방 번호 다시 기억해 줘",
            "방 번호 제외 해제해 줘",
        ] {
            assert!(asks_release(text), "{text}");
        }
        for text in [
            "My room number is 1207.",
            "Remember that my room number is 1207.",
            "Can you remember my room number again?",
            "You can't keep my room number.",
            "Remember, never store my room number again.",
            "Remember not to save my room number again.",
            "You can keep my room number out of your notes.",
            "방 번호는 1207호야",
            "방 번호 기억해 줘",
            "방 번호 기억해도 돼?",
        ] {
            assert!(!asks_release(text), "{text}");
        }
    }
}
