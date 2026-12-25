//! What the person asked LINA not to keep from now on (lina#2323).
//!
//! An exclusion stores the scope alone and binds every agent until the person releases it. The store withholds what the
//! open turn states of it and erases that when the turn ends (`0453_memory_exclusions.sql`). This module decides whether
//! the person's message asks for an exclusion or its release, and never touches what was kept before.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::forget::{self, ForgetError, korean};
use crate::removal::remove_session_file;
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::records::{self, Withholding};

const ACTIVE: &str =
    "SELECT scope, to_char(excluded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') FROM memory.exclusions
    WHERE released_at IS NULL ORDER BY exclusion_id";
const IS_ACTIVE: &str = "SELECT EXISTS (SELECT FROM memory.exclusions
    WHERE released_at IS NULL AND memory.fold(scope) = memory.fold($1))";
const STATED: &str = "SELECT ARRAY(SELECT memory.statements($1, $2)),
    ARRAY(SELECT value FROM memory.stated($1, $2) WHERE reach <> 'statement')";
const EXCLUDE: &str = "SELECT memory.exclude($1, $2, $3)";
const GIVES_VALUE: &str = "SELECT EXISTS (SELECT FROM memory.exclusions AS e, memory.stated($1, e.scope) AS v
    WHERE e.holder = public.lina_current_person() AND e.released_at IS NULL AND v.reach <> 'statement')";
const WITHOUT: &str = "SELECT memory.without_excluded($1, $2)";
const RELEASE: &str = "SELECT memory.release_exclusion($1, $2, $3)";

const SCOPE_MAX: usize = 80;
const VALUES_MAX: usize = 8;

const NOT_ABOUT: &str = "Nothing was excluded: the person's request does not say clearly that it is about this detail. Ask the person which detail they mean; do not try a wider or shorter name for it.";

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
/// "My room number is 3, don't keep it": a request right after a comma, behind a statement of the person's own. It says no
/// more than that, because "don't" may also stand for "I don't" or go on about somebody's rule: "My code is 3, don't
/// remember why", "My landlord's rule is simple, don't store the code".
static AFTER_COMMA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:my|our)\s.*\b(?:is|was)\s+[^\s,].*,\s+(?:please\s+)?
            (?:do\s+not|don['’]?t)\s+(?:ever\s+)?(?:keep|save|store|record|retain|memorize)\s+(?:it|that|this)
            (?:,?\s+(?:please|thanks|thank\s+you))?$",
    )
    .unwrap()
});
static REPORTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:(?:say|tell|ask|think|insist|warn|want)(?:s|ed|ing)?|thought|beg(?:s|ged|ging)?)\b",
    )
    .unwrap()
});
static RELEASED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:please\s+)?(?:
            (?:from\s+now\s+on,?\s+)?you\s+(?:can|may)\s+(?:now\s+)?(?:keep|remember|save|store|record)\b.*
            |(?:start|resume)\s+(?:keeping|remembering|saving|storing)\b.*
            |(?:keep|remember|save|store)\b.*\bagain\b.*
            |(?:lift|release|cancel|remove|end)\s+(?:the\s+|that\s+|my\s+)?exclusion\b.*
        )$
        |(?:기억|저장|기록|보관)\s*해도\s*(?:돼요?|됩니다|괜찮아요?|좋아요?)$
        |^(?:이제|이제부터|이젠)\s+.+\s(?:기억|저장|기록|보관)\s*해(?:\s*(?:줘요?|주세요|주십시오))?$
        |(?:^|\s)다시\s+(?:.*\s)?(?:기억|저장|기록|보관)\s*해(?:\s*(?:줘요?|주세요|주십시오|도\s+돼요?))?$
        |제외(?:를|는)?\s*(?:풀어|해제\s*해|취소\s*해)(?:\s*(?:줘요?|주세요|주십시오))?$",
    )
    .unwrap()
});

/// A whole message that agrees to keeping. Without the "yes" it could be about anything.
static AGREED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:yes|yeah|yep|sure|ok(?:ay)?)[,.!\s]+)+(?:please\s+)?keep\s+it(?:[,.!\s]+(?:thanks|thank\s+you))?[.!\s]*$",
    )
    .unwrap()
});

static SENTENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\n.!?;]*(?:\.\w[^\n.!?;]*)*[.!?;]*").unwrap());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Exclude,
    Release,
}

/// One exclusion as a restore repeats it (`withdrawals.json`). It names the detail and never its value.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Excluded {
    holder: String,
    scope: String,
    excluded_at: String,
    released_at: Option<String>,
}

impl Excluded {
    fn same(&self, other: &Self) -> bool {
        (&self.holder, &self.scope, &self.excluded_at)
            == (&other.holder, &other.scope, &other.excluded_at)
    }
}

const ALL: &str = r#"SELECT holder, scope, to_char(excluded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
        to_char(released_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
    FROM memory.exclusions ORDER BY exclusion_id"#;
const RELEASED_SINCE: &str =
    "UPDATE memory.exclusions SET released_at = $4::text::timestamptz
    WHERE holder = $1 AND scope = $2 AND excluded_at = $3::text::timestamptz AND released_at IS NULL";
const EXCLUDED_SINCE: &str = "INSERT INTO memory.exclusions (holder, scope, excluded_at)
    SELECT $1, $2, $3::text::timestamptz WHERE NOT EXISTS (SELECT FROM memory.exclusions
        WHERE holder = $1 AND scope = $2 AND excluded_at = $3::text::timestamptz)
    ON CONFLICT DO NOTHING";

/// Every exclusion, also a released one: a backup can hold it as active.
pub(crate) async fn all(tx: &Transaction<'_>) -> Result<Vec<Excluded>, StoreError> {
    let rows = tx.query(ALL, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| Excluded {
            holder: row.get(0),
            scope: row.get(1),
            excluded_at: row.get(2),
            released_at: row.get(3),
        })
        .collect())
}

/// Adds to `now` what only `kept` knows.
pub(crate) fn keep(now: &mut Vec<Excluded>, kept: Vec<Excluded>) {
    for one in kept {
        match now.iter_mut().find(|own| own.same(&one)) {
            Some(own) => own.released_at = own.released_at.take().or(one.released_at),
            None => now.push(one),
        }
    }
}

/// Repeats in a restored store what it lacks of `entries`. Answers how many. The releases come first, because a detail
/// excluded again after its release is active once.
pub(crate) async fn again(tx: &Transaction<'_>, entries: &[Excluded]) -> Result<u64, StoreError> {
    let mut applied = 0;
    for one in entries.iter().filter(|one| one.released_at.is_some()) {
        applied += tx
            .execute(
                RELEASED_SINCE,
                &[&one.holder, &one.scope, &one.excluded_at, &one.released_at],
            )
            .await?;
    }
    for one in entries.iter().filter(|one| one.released_at.is_none()) {
        applied += tx
            .execute(EXCLUDED_SINCE, &[&one.holder, &one.scope, &one.excluded_at])
            .await?;
    }
    Ok(applied)
}

/// Changes with every exclusion and every release.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    let sql = "SELECT count(*) || ':' || count(released_at) FROM memory.exclusions";
    Ok(tx.query_one(sql, &[]).await?.get(0))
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
/// Gives the other turns that withhold something as well: one that ends at this moment may miss a new exclusion at its own
/// end, so the caller finishes those (`talk::change_exclusion`).
pub(crate) async fn change(
    store: &Store,
    agent: &AgentId,
    turn: Uuid,
    change: Change,
    detail: &str,
    values: &[String],
) -> Result<(Value, Vec<Withholding>), ForgetError> {
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut refused = None;
    let mut others = Vec::new();
    let done = store
        .scoped(agent, async |tx| {
            tx.batch_execute("SAVEPOINT exclusion").await?;
            match change_tx(tx, turn, change, &detail, values).await {
                Ok(done) => {
                    if change == Change::Exclude {
                        // Read here: a turn that ends right after this transaction erases the values, not its files.
                        others = records::withholding(tx).await?;
                        others.retain(|other| other.turn != turn);
                    }
                    Ok(Some(done))
                }
                Err(ForgetError::Store(error)) => Err(error),
                Err(error) => {
                    tx.batch_execute("ROLLBACK TO SAVEPOINT exclusion").await?;
                    refused = Some(error);
                    Ok(None)
                }
            }
        })
        .await?;
    let done = done.ok_or_else(|| refused.expect("no result means a refusal"))?;
    Ok((done, others))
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
    let said = format!("{}\n{earlier}", order.content);
    if !names(&said, detail) {
        return Err(ForgetError::refuse(
            "the person did not name that detail; ask which detail they mean",
            true,
        ));
    }
    match change {
        Change::Exclude => {
            let missing = exclude(tx, turn, &order, &earlier, detail, values).await?;
            let (sentences, values) = records::count_withheld(tx, turn, detail).await?;
            let mut done = json!({
                "excluded": detail,
                "sentences_withheld": sentences,
                "values_withheld": values,
                "applies_to": "every agent, until the person releases it",
                "older_records": "unchanged",
                "outside_control": forget::OUTSIDE_CONTROL,
            });
            if !missing.is_empty() {
                done["values_not_withheld"] = json!(missing);
                done["not_withheld_because"] = json!(
                    "the message has these only as part of a longer word, or they are words of the detail; call exclude again with the whole word"
                );
            }
            Ok(done)
        }
        Change::Release => {
            if !asks_release(&order.content, detail, &earlier) {
                return Err(ForgetError::refuse(
                    "the person's message does not clearly say that this detail may be kept again; ask whether it may",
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

/// The sentences of `text` that state `scope`, and the values in them.
async fn stated(
    tx: &Transaction<'_>,
    text: &str,
    scope: &str,
) -> Result<(Vec<String>, Vec<String>), StoreError> {
    let row = tx.query_one(STATED, &[&text, &scope]).await?;
    Ok((row.get(0), row.get(1)))
}

/// Returns those of `values` that could not be withheld.
async fn exclude(
    tx: &Transaction<'_>,
    turn: Uuid,
    order: &forget::Order,
    earlier: &str,
    detail: &str,
    values: &[String],
) -> Result<Vec<String>, ForgetError> {
    let said = &*format!("{}\n{earlier}", order.content);
    let active: bool = tx.query_one(IS_ACTIVE, &[&detail]).await?.get(0);
    if !active {
        match asked_about(&order.content, earlier, detail) {
            Some(Asked::FromNowOn) => {}
            Some(Asked::Now) => {
                // The sentence that asks must not count as the statement, nor take along the one after it.
                let (beside, asking): (Vec<&str>, Vec<&str>) = SENTENCE
                    .find_iter(&order.content)
                    .map(|found| found.as_str())
                    .partition(|sentence| states_beside(sentence, detail));
                let mut clear =
                    !values.is_empty() || !stated(tx, &beside.concat(), detail).await?.0.is_empty();
                for sentence in asking {
                    clear = clear || !stated(tx, sentence, detail).await?.1.is_empty();
                }
                if !clear {
                    return Err(ForgetError::refuse(forget::UNCLEAR, true));
                }
            }
            None if asked(&order.content).is_some() => {
                return Err(ForgetError::refuse(NOT_ABOUT, true));
            }
            None => {
                return Err(ForgetError::refuse(
                    "the person's message does not ask LINA to stop keeping anything",
                    false,
                ));
            }
        }
        let mut told: Vec<String> = Vec::new();
        for word in detail.split(' ') {
            told.extend(stated(tx, said, word).await?.1);
        }
        if holds_value(said, detail, told) {
            return Err(ForgetError::refuse(
                "the detail holds its own value; name only the kind of detail",
                false,
            ));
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
    let content = plain(&order.content);
    if values.len() > VALUES_MAX
        || values
            .iter()
            .any(|v| v.chars().count() > SCOPE_MAX || !content.contains(&plain(v)))
    {
        return Err(ForgetError::refuse(
            "values are the exact words of the person's message that state the detail",
            false,
        ));
    }
    Ok(records::withhold_named(tx, turn, detail, &values).await?)
}

/// `text` without the sentences that state an excluded detail, for a record no turn erases later.
/// The values these sentences and `about` state go too, the latter for words written about another text.
pub(crate) async fn without(
    tx: &Transaction<'_>,
    text: &str,
    about: Option<&str>,
) -> Result<String, StoreError> {
    Ok(tx.query_one(WITHOUT, &[&text, &about]).await?.get(0))
}

/// Whether `text` says nothing beside an excluded detail.
pub(crate) async fn is_all_excluded(tx: &Transaction<'_>, text: &str) -> Result<bool, StoreError> {
    static MARK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[not kept(?:: [^\]]*)?\]").unwrap());
    let left = without(tx, text, None).await?;
    Ok(left != text && !MARK.replace_all(&left, "").contains(char::is_alphanumeric))
}

/// Whether `text` gives a value of an excluded detail. "Health news" only names one.
pub(crate) async fn gives_value(tx: &Transaction<'_>, text: &str) -> Result<bool, StoreError> {
    Ok(tx.query_one(GIVES_VALUE, &[&text]).await?.get(0))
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

/// Whether `text` may add or release an exclusion, which only an agent's turn can do.
pub(crate) fn changes(text: &str) -> bool {
    asked(text).is_some()
        || AGREED.is_match(&plain(text).trim().to_lowercase())
        || sentences(text).any(|sentence| RELEASED.is_match(without_courtesy(&sentence)))
}

/// Whether `text` holds a value the open turn withholds from everything it writes: one the agent named or a long number.
pub(crate) async fn withholds(
    tx: &Transaction<'_>,
    turn: Uuid,
    text: &str,
) -> Result<bool, StoreError> {
    records::withholds(tx, turn, text).await
}

/// Removes the files among `pending`, and in the folders among it, that were written since `since` and hold one of
/// `values`: long tool results and the engine session's own copies, which no row records. No link is followed. Returns whether none
/// of them is left; what cannot be read or removed is reported.
pub(crate) fn remove_files(
    mut pending: Vec<PathBuf>,
    values: &[String],
    since: SystemTime,
) -> bool {
    let mut left = 0;
    let mut keeps = |path: &Path, error: std::io::Error| {
        // Gone already, as when another cleanup was faster.
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("lina-core: removing {}: {error}", path.display());
            left += 1;
        }
    };
    let written: Vec<(&String, Option<Regex>)> = values
        .iter()
        .map(|value| (value, as_written(value)))
        .collect();
    while let Some(path) = pending.pop() {
        let about = match std::fs::symlink_metadata(&path) {
            Ok(about) => about,
            Err(error) => {
                keeps(&path, error);
                continue;
            }
        };
        if about.is_dir() {
            match std::fs::read_dir(&path) {
                Ok(entries) => pending.extend(entries.flatten().map(|entry| entry.path())),
                Err(error) => keeps(&path, error),
            }
            continue;
        }
        if !about.is_file() || about.modified().is_ok_and(|at| at < since) {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                keeps(&path, error);
                continue;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        let holds = written.iter().any(|(value, pattern)| match pattern {
            Some(pattern) => pattern.is_match(&text),
            None => text.contains(value.as_str()),
        });
        // A stopped engine leaves its session's folder locked.
        if holds
            && let Some(folder) = path.parent()
            && let Err(error) = remove_session_file(folder, &path)
        {
            keeps(&path, error);
        }
    }
    left == 0
}

/// A year, a date or a time, or a span of them, and the pattern of each kind: `memory.when_pattern` in the store.
static WHEN: LazyLock<(Regex, [String; 3])> = LazyLock::new(|| {
    let (month, day) = ("(?:0?[1-9]|1[0-2])", "(?:0?[1-9]|[12][0-9]|3[01])");
    let year = "(?:19|20)[0-9]{2}";
    let date = format!(
        "{year}(?:[/-]{month}(?:[/-]{day})?|[.] ?{month}[.] ?{day}[.]?)\
        |(?:{month}[./-]{day}|{day}[./-]{month})(?:[./-](?:{year}|[0-9]{{2}}))?"
    );
    let time = "(?:[01]?[0-9]|2[0-4])[:.][0-5][0-9](?::[0-5][0-9](?:[.][0-9]+)?)?(?:[AaPp][Mm]|Z|[+-][0-9]{2}:[0-9]{2})?|(?:0?[1-9]|1[0-2])[AaPp][Mm]";
    let one = format!("{date}|{year}|{time}");
    (
        Regex::new(&format!("^(?:{one})(?:[T~–-](?:{one}))*$")).unwrap(),
        [year.to_owned(), date, time.to_owned()],
    )
});

/// The places a text writes `value`: the pattern of `memory.value_pattern` in the store. `None` when it is too long for
/// a pattern and is looked for as it stands, as `memory.writes` does.
fn as_written(value: &str) -> Option<Regex> {
    /// An address, a handle or a joined name, dana_reed, is a code like one with a digit.
    static JOINED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^@|[A-Za-z][_.@/]+[A-Za-z]").unwrap());
    if value.chars().count() > 200 {
        return None;
    }
    let (when, kinds) = &*WHEN;
    let is_when = when.is_match(value);
    let has_digit = value.contains(|c: char| c.is_ascii_digit());
    let sign = |c: char| match c {
        ' ' => r"\s+".to_owned(),
        '\'' | '‘' | '’' => "['‘’]".to_owned(),
        '-' | '\u{2010}' | '\u{2011}' => r"[\u{2010}\u{2011}-]".to_owned(),
        // "US" is not "us", while "iron" may start a sentence.
        'a'..='z' => format!("[{c}{}]", c.to_ascii_uppercase()),
        _ => regex::escape(&c.to_string()),
    };
    let words: Vec<&str> = value.split_whitespace().collect();
    let mut inner: String = words.join(" ").chars().map(sign).collect();
    // A handle is found with its @ alone.
    if has_digit && !value.starts_with('@') && !is_when {
        let signs: Vec<String> = value
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '가'..='힣'))
            .map(String::from)
            .collect();
        let between = r"(?:[ ./_\u{a0}\u{2010}\u{2011}\u{2013}\u{2014}-]|\) ?)?";
        inner = format!("{inner}|{}", signs.join(between));
    }
    let is_code = has_digit || JOINED.is_match(value);
    let case = if is_code { "(?i)" } else { "" };
    let korean = value.starts_with(|c: char| matches!(c, '가'..='힣'));
    // The regex crate looks neither back nor ahead, so the signs around the value are part of the match.
    let (before, after) = if is_when {
        let mut before = r"^[./:~–-]?|[^0-9A-Za-z./:~–-]|[^0-9][./:~–-]".to_owned();
        let mut after = r"[./:~–-]?$|[^0-9A-Za-z./:~–-]|[./:~–-][^0-9]".to_owned();
        // 10:30 is also one end of 10:30-11:30, but no part of 2026-12-28T10:30.
        let same: Vec<&str> = kinds
            .iter()
            .filter(|kind| {
                Regex::new(&format!("^(?:{kind})$"))
                    .unwrap()
                    .is_match(value)
            })
            .map(String::as_str)
            .collect();
        if !same.is_empty() {
            let same = same.join("|");
            before = format!("{before}|(?:^|[^0-9A-Za-z./:~–-])(?:(?:{same})[~–-])+");
            after = format!("(?:[~–-](?:{same}))*(?:{after})");
        }
        (before, after)
    } else {
        (
            if korean {
                "^|[^0-9A-Za-z가-힣]"
            } else {
                "^|[^0-9A-Za-z]"
            }
            .to_owned(),
            "$|[^0-9A-Za-z]".to_owned(),
        )
    };
    Some(
        Regex::new(&format!(
            r"{case}(?:{before}|\\[nrt])(?:{inner})(?:{after})"
        ))
        .expect("a value of up to 200 signs is a pattern"),
    )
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
    sentences(text).find_map(|sentence| request(&sentence))
}

fn request(sentence: &str) -> Option<Asked> {
    let own = match NOT_KEPT.captures(sentence) {
        Some(found) => {
            LEAD.is_match(&found["lead"])
                || AFTER_COMMA.is_match(sentence) && !REPORTS.is_match(sentence)
        }
        None => korean::is_not_kept(sentence),
    };
    own.then(|| {
        if forget::from_now_on(sentence) {
            Asked::FromNowOn
        } else {
            Asked::Now
        }
    })
}

/// Whether some sentence of the message asks not to keep `detail`: it names the detail itself, or says "it" right after the
/// one detail the message states, or after the message `earlier` when this one states none.
fn asked_about(text: &str, earlier: &str, detail: &str) -> Option<Asked> {
    let mut before = String::new();
    let all: Vec<String> = SENTENCE
        .find_iter(text)
        .map(|found| plain(found.as_str()).trim().to_lowercase())
        .collect();
    for (at, raw) in all.iter().enumerate() {
        if let Some(sentence) = spoken(raw)
            && let Some(asked) = request(&sentence)
            && is_about(&sentence, &before, earlier, detail)
            && !ASK_FIRST.is_match(raw)
            && !all[at + 1..]
                .iter()
                .find(|next| next.contains(char::is_alphanumeric))
                .is_some_and(|next| ASK_FIRST.is_match(next))
            && !all[..at].iter().any(|other| keeps_elsewhere(other, detail))
            && !all[at + 1..]
                .iter()
                .any(|other| keeps_elsewhere(other, detail) || TAKEN_BACK.is_match(other))
        {
            return Some(asked);
        }
        before.push_str(raw);
        before.push('\n');
    }
    None
}

/// "Actually, keep it" after the request.
static TAKEN_BACK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:actually|no|wait|sorry),?\s+)*(?:please\s+)?(?:keep|save|store|remember)\s+(?:it|them)(?:\s+after\s+all|,?\s+please)?[.!]*$",
    )
    .unwrap()
});

/// "Never save it, ask me first" is a condition, in the request or right after it.
static ASK_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)\b(?:ask|be\s+asked)\s+(?:me\s+)?(?:first|before)\b|\bcheck\s+with\s+me\b
            |(?:먼저|미리|전에)\s+(?:꼭\s+)?(?:(?:나|저)한테\s+)?(?:꼭\s+)?물어
            |(?:나|저)한테\s+(?:먼저\s+)?확인|물어보고\s+(?:저장|기록|기억)\s*해",
    )
    .unwrap()
});
/// "Save it in my contacts": a place of the person's own. "Put it in my letter" only uses the detail, so these words need
/// a place that keeps contacts.
static PLACED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)\b(?:keep|save|store|remember|record)\s+(?:it|them|that)\s+(?:(?:only|just)\s+)?
                (?:in|to|into)\s+(?:my|the\s+contacts)\b
            |\b(?:put|add|want)\s+(?:it|them|that)\s+(?:(?:only|just)\s+)?
                (?:in|to|into)\s+(?:my|the)\s+(?:contacts?|phone|notebook|diary)\b
            |에(?:만|는)?\s*(?:저장|기록)\s*해
            |(?:연락처|전화번호부|수첩|다이어리|폰)에(?:만|는)?\s*(?:추가\s*해|넣어|적어)",
    )
    .unwrap()
});

/// Whether a part of the sentence matches `wish` and is no "don't". Korean says that right after it: "적어 두지 마".
fn wishes(sentence: &str, wish: &Regex) -> bool {
    static CLAUSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[,:(–—]|\b(?:and|but|then)\b").unwrap());
    static NOT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(?:not|never|don['’]?t)\b").unwrap());
    static NOT_AFTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*\S*지(?:도|는)?\s*(?:마|말)").unwrap());
    CLAUSE.split(sentence).any(|clause| {
        !NOT.is_match(clause)
            && wish
                .find_iter(clause)
                .any(|found| !NOT_AFTER.is_match(&clause[found.end()..]))
    })
}

/// Whether another sentence of the message wants the detail kept in a place of the person's own.
fn keeps_elsewhere(sentence: &str, detail: &str) -> bool {
    // These words name the place, no other detail.
    let sentence = sentence
        .replace("address book", "contacts")
        .replace("주소록", "연락처")
        .replace("under my name", "");
    wishes(&sentence, &PLACED) && (!KIND.is_match(&sentence) || beside(&sentence, detail).is_some())
}

/// What "it" stands for in a request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Back {
    One,
    /// "Them": the details of one sentence, or one with several values.
    Many,
    Both,
    All,
}

/// Words that say when not to keep something, or name a place of LINA's own. "In the file" may be the person's.
static ASIDE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)\b(?:from\s+now\s+on|in\s+(?:the\s+)?future|going\s+forward|for\s+later|at\s+all|thank\s+you|any\s+(?:more|longer)
            |for\s+(?:next\s+time|future\s+(?:use|reference))|after\s+(?:this|that|today)(?:\s+(?:conversation|chat))?|afterwards?
            |(?:in|to)\s+(?:your\s+(?:own\s+)?(?:notes?|memory|records?|files?|system)|memory)|on\s+(?:file|record)
            |as\s+well|anymore|anywhere|ever|either|please|thanks|permanently)\b",
    )
    .unwrap()
});
static OWN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:my|our)\b|(?:^|\s)(?:내|제|우리)\s").unwrap());
/// "X is Y", "X = Y" or "X: Y".
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)(?P<subject>\S+)\s+(?:is|are|was|were)\s+\S|\S\s*=\s*\S|\S:\s+\S").unwrap()
});
static KOREAN_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\s\S*(?:야|예요|에요|입니다|이다|이고|인데|이며|이지만|니까)$").unwrap()
});
/// The nouns most details end in.
static KIND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)\b(?:(?P<number>numbers?|codes?|passwords?|pins?)|(?P<name>names?)|(?P<address>address(?:es)?)|(?P<mail>e-?mails?))\b
            |(?P<number_ko>번호|비번|코드)|(?P<name_ko>이름|성함)|(?P<address_ko>주소)|(?P<mail_ko>이메일)",
    )
    .unwrap()
});

/// Whether a request is about `detail`. Only a request that says nothing else counts, because any other word may ask for
/// something else: "don't keep asking me for my phone number".
fn is_about(sentence: &str, before: &str, earlier: &str, detail: &str) -> bool {
    /// Here the sentence goes on to something else than what it asks not to keep.
    static GOES_ON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)\b(?:but|because|since|though|although)\b
            |,\s+(?:only|just|instead|rather|unlike|besides|not|i\s+(?:just|only))\b
            |(?:,|\b(?:and|or|then|please))\s+(?:please\s+)?
                (?:do|do\s+not|don't|never|always|keep|remember|save|store|record|retain|memorize|forget|note)\b
            |,\s+(?:it|this|that)(?:'s|\s+is)\b|\s-+\s|[–—:(]",
        )
        .unwrap()
    });
    /// "Don't keep my number secret" asks for the opposite, "don't save it without asking" only for a condition.
    static LIMITS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)\b(?:secret|private|hidden|confidential|out|away|from|waiting|yourself|together|separately|same
                |only|just|without|until|yet|however|as|side\s+by\s+side|(?:in|on)\s+(?:the|an?))\b",
        )
        .unwrap()
    });
    /// "Remember my phone number, but don't save it" asks for both.
    static KEEPS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?:^|[,:]|\b(?:and|but|then|please)\b)\s*(?:keep|remember|save|store|record|retain|memorize)\b",
        )
        .unwrap()
    });
    /// "Do not save or share my number".
    static OR_SHARE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*or\s+(?:share|keep|remember|save|store|record)\b").unwrap()
    });
    static AGAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bagain\b").unwrap());
    /// "I don't remember my number anymore" without the "I".
    static FORGOT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:do\s+not|don['’]?t)\s+remember\b.*\b(?:anymore|any\s+(?:more|longer))\b")
            .unwrap()
    });
    static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r",|\b(?:and|or)\b").unwrap());
    static POINTS_BACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\s*(?:(?:any|all|a\s+record)\s+of\s+)?(?:(?:it|this|that)(?:\s+(?:number|name|address|detail|information|info|value))?|the\s+(?:number|name|address|detail|information|info|value)|(?P<many>them|these|those)|(?P<both>both(?:\s+of\s+them)?))\s*$",
        )
        .unwrap()
    });
    if korean::is_not_kept(sentence) {
        return korean_is_about(sentence, before, earlier, detail);
    }
    if keeps_it(sentence) || FORGOT.is_match(sentence) {
        return false;
    }
    let mut start = 0;
    while let Some(found) = NOT_KEPT.captures(&sentence[start..]) {
        let lead = &found["lead"];
        if start > 0 && !LEAD.is_match(lead) && !lead.trim_end().ends_with(',') {
            return false;
        }
        let verb = start + found.name("verb").expect("the pattern has one").start();
        let object = found.name("object").expect("the pattern has one");
        start += object.start();
        let object = OR_SHARE.replace(object.as_str(), "");
        let asked = GOES_ON.splitn(&object, 2).next().unwrap_or_default();
        let mut asked = ASIDE.replace_all(asked, " ").into_owned();
        // "Don't save it again" may only mean not twice.
        if sentence[verb..].starts_with("never") {
            asked = AGAIN.replace_all(&asked, " ").into_owned();
        }
        if LIMITS.is_match(&asked) {
            continue;
        }
        if PART.split(&asked).any(|part| names_alone(part, detail))
            || PART.is_match(detail) && names_alone(&asked, detail)
        {
            return true;
        }
        let first = PART.splitn(&asked, 2).next().unwrap_or_default();
        if let Some(back) = POINTS_BACK.captures(first)
            && !OWN.is_match(&asked[first.len()..])
            && may_mean(first, detail)
            && !KEEPS.is_match(&sentence[..verb])
        {
            let back = if back.name("many").is_some() {
                Back::Many
            } else if back.name("both").is_some() {
                Back::Both
            } else {
                Back::One
            };
            if points_to(before, &sentence[..verb], earlier, detail, back) {
                return true;
            }
        }
    }
    false
}

/// Whether an English sentence also asks to keep "it": "don't save my number in your notes, save it in my contacts".
fn keeps_it(sentence: &str) -> bool {
    static KEEPS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:keep|remember|save|store|record|retain|memorize)\s+(?:it|them)\b")
            .unwrap()
    });
    wishes(sentence, &KEEPS) || wishes(sentence, &PLACED)
}

/// Whether "that number" or "이 주소" can stand for `detail`. An address is no room number.
fn may_mean(pointer: &str, detail: &str) -> bool {
    let kinds = |text: &str| {
        let mut kinds = [false; 4];
        for found in KIND.captures_iter(text) {
            for (at, names) in [
                ["number", "number_ko"],
                ["name", "name_ko"],
                ["address", "address_ko"],
                ["mail", "mail_ko"],
            ]
            .iter()
            .enumerate()
            {
                kinds[at] |= names.iter().any(|name| found.name(name).is_some());
            }
        }
        kinds
    };
    let (told, own) = (kinds(pointer), kinds(&detail.to_lowercase()));
    told.iter().zip(own).any(|(told, own)| *told && own)
        || !told.contains(&true)
        || !own.contains(&true)
}

/// The words of `text` beside those of `detail`, when it has all of these as words of their own.
fn beside(text: &str, detail: &str) -> Option<Vec<String>> {
    const PARTICLES: &str = "은는이가을를도";
    let detail = detail.to_lowercase();
    let (korean, latin): (Vec<&str>, Vec<&str>) =
        detail.split_whitespace().partition(|word| is_korean(word));
    let mut text = spaced_as(text, &detail);
    for word in latin {
        let pattern = named(word, "[은는이가을를도]?");
        if !pattern.is_match(&text) {
            return None;
        }
        text = pattern.replace_all(&text, "$1 $2").into_owned();
    }
    let is = |word: &str, own: &str| {
        word.strip_prefix(own).is_some_and(|rest| {
            rest.is_empty() || rest.chars().count() == 1 && PARTICLES.contains(rest)
        })
    };
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '-'))
        .filter(|word| word.contains(char::is_alphanumeric))
        .map(str::to_owned)
        .collect();
    if !korean
        .iter()
        .all(|own| words.iter().any(|word| is(word, own)))
    {
        return None;
    }
    Some(
        words
            .into_iter()
            .filter(|word| !korean.iter().any(|own| is(word, own)))
            .collect(),
    )
}

/// Whether `part` names `detail` and nothing beside it.
fn names_alone(part: &str, detail: &str) -> bool {
    // The value itself, "my phone number 5550199". A digit before the detail narrows it: "my 2024 salary".
    let valued = part
        .find(|c: char| c.is_ascii_digit())
        .is_some_and(|at| beside(&part[..at], detail).is_some());
    beside(part, detail).is_some_and(|left| {
        left.iter().all(|word| {
            korean_aside(word)
                || valued && word.contains(|c: char| c.is_ascii_digit())
                || matches!(
                    &**word,
                    "my" | "our"
                        | "the"
                        | "a"
                        | "an"
                        | "any"
                        | "all"
                        | "of"
                        | "about"
                        | "this"
                        | "that"
                        | "anything"
                        | "everything"
                        | "information"
                        | "info"
                        | "detail"
                        | "details"
                        | "value"
                        | "record"
                        | "이"
                        | "그"
                        | "정보"
                        | "정보는"
                        | "정보를"
                        | "정보도"
                )
        })
    })
}

fn korean_aside(word: &str) -> bool {
    matches!(
        word,
        "앞으로"
            | "앞으로는"
            | "앞으로도"
            | "이제"
            | "이제는"
            | "이제부터"
            | "지금부터"
            | "다음부터"
            | "다음부터는"
            | "향후"
            | "제발"
            | "좀"
            | "절대"
            | "절대로"
            | "더"
            | "이상"
            | "더이상"
            | "다시는"
            | "그리고"
            | "그런데"
            | "근데"
            | "하지만"
            | "그냥"
            | "꼭"
            | "따로"
            | "어디에도"
            | "메모리에"
            | "기록에"
            | "내"
            | "제"
            | "우리"
    )
}

/// Korean puts the request last: what it is about stands in the last clause, "전화번호는 기억하고 방 번호는 기억하지 마".
fn korean_is_about(sentence: &str, before: &str, earlier: &str, detail: &str) -> bool {
    static EXCEPT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("빼고|제외|말고|외에|이외|밖에").unwrap());
    /// "전화번호는 연락처에 저장하고 기억하지 마" asks for both.
    static KEEPS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:기억|저장|기록|보관|메모)[은는을를]?\s*(?:하고|하되|하지만|해)").unwrap()
    });
    static POINTS_BACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)^(?:
                (?P<both>둘(?:\s*다|\s+모두)?)|(?P<all>다|모두|전부)|(?P<many>[그이]것들)[은을도]?
                |(?:[그이]\s*(?:거|것|건|걸|번호|이름|주소|정보|내용|값)|방금\s+(?:말한|한|얘기한)\s*(?:거|것|건|걸|말|번호|내용))[은는을를도]?
            )?$",
        )
        .unwrap()
    });
    /// "Not without asking me" is a condition: "물어보지 않고 저장하지 마".
    static LIMITS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"않고|(?:^|\s)안\s+\S+고(?:\s|$)|없이").unwrap());
    let body = korean::before_not_kept(sentence);
    if LIMITS.is_match(body) {
        return false;
    }
    let words: Vec<&str> = body.split_whitespace().collect();
    let last = clause_ends(&words, detail)
        .iter()
        .rposition(|ends| *ends)
        .map_or(0, |at| at + 1);
    let mut parts: Vec<Vec<&str>> = vec![Vec::new()];
    for word in &words[last..] {
        let (stem, joined) = joins(word, detail);
        if !stem.is_empty() {
            parts.last_mut().expect("one is always there").push(stem);
        }
        if joined {
            parts.push(Vec::new());
        }
    }
    if parts
        .iter()
        .any(|part| names_alone(&part.join(" "), detail))
    {
        return true;
    }
    let asked: Vec<&str> = parts
        .last()
        .expect("one is always there")
        .iter()
        .copied()
        .filter(|word| !korean_aside(word))
        .collect();
    let asked = asked.join(" ");
    let Some(back) = POINTS_BACK.captures(&asked) else {
        return false;
    };
    let back = if back.name("both").is_some() {
        Back::Both
    } else if back.name("all").is_some() {
        Back::All
    } else if back.name("many").is_some() {
        Back::Many
    } else {
        Back::One
    };
    let own: usize = parts.last().map_or(0, Vec::len);
    let lead = words[..words.len().saturating_sub(own)].join(" ");
    !EXCEPT.is_match(body)
        && !KEEPS.is_match(&lead)
        && may_mean(&asked, detail)
        && points_to(before, &lead, earlier, detail, back)
}

/// A Korean word without what joins it to the next one of a list, and whether something does: "번호하고", "번호,".
fn joins<'a>(word: &'a str, detail: &str) -> (&'a str, bool) {
    let bare = word.trim_end_matches(',');
    if matches!(bare, "및" | "그리고") {
        return ("", true);
    }
    let is_own = detail
        .to_lowercase()
        .split_whitespace()
        .any(|own| own == bare);
    // 신랑, 치과 and 안과 are nouns.
    let is_noun = [
        "안과",
        "인과",
        "정신과",
        "경과",
        "성과",
        "학과",
        "결과",
        "효과",
        "사랑",
    ]
    .iter()
    .any(|noun| bare.ends_with(noun));
    // "번호나" is "number or", but 유나 is a name.
    let is_detail = |stem: &str| {
        KIND.is_match(stem)
            || detail
                .to_lowercase()
                .split_whitespace()
                .any(|own| own == stem)
    };
    let stem = ["하고", "이랑", "랑", "와", "과", "이나", "나"]
        .iter()
        .find_map(|join| {
            let stem = bare.strip_suffix(join)?;
            let fits = match *join {
                "랑" | "와" => korean::fits(stem, false),
                "과" => korean::fits(stem, true),
                "이나" => korean::fits(stem, true) && is_detail(stem),
                "나" => korean::fits(stem, false) && is_detail(stem),
                _ => !stem.is_empty(),
            };
            fits.then_some(stem)
        })
        .filter(|_| !is_own && !is_noun);
    (stem.unwrap_or(bare), stem.is_some() || bare != word)
}

/// Which of the words of a Korean sentence end a clause. 엄마, 언니 and 금고 look like it, so a verb form counts only after a
/// word with a particle or a value, unless it can be nothing else.
fn clause_ends(words: &[&str], detail: &str) -> Vec<bool> {
    static END: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:고|지만|데|니까?|니라|달리|며|야|예요|에요|이다|입니다|되|(?:해|아|어|라)서|대신|외에는?|밖에|(?:해|줘|돼|둬)요?|세요|십시오|(?:^|지)마요?|[있없했됐]어요?)$").unwrap()
    });
    static SURE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:아니라|달리|대신|말고|외에는?|밖에|쓰고|\S(?:니까|지만|는데|인데)|[해아어]주고|(?:기억|저장|기록|보관|사용)(?:하고|하지만|해|해줘|해요))$")
            .unwrap()
    });
    static NOUN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("(?:머니|언니|[금창광신재최]고|냉장고)$").unwrap());
    /// The second word of "저장해 주세요".
    static HELPS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^(?:줘요?|주세요|주십시오|둬요?|놔요?|돼요?)$").unwrap());
    let own: Vec<String> = detail
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let (mut ends, mut says) = (Vec::with_capacity(words.len()), false);
    for whole in words {
        let word = whole.trim_end_matches(',');
        // "번호하고" is "number and" for a detail that ends in 번호.
        let is_own = own.iter().any(|own| {
            word.strip_suffix("하고")
                .is_some_and(|noun| noun.ends_with(&**own))
                || word.ends_with(&**own)
        });
        let valued = word.contains(|c: char| c.is_ascii_digit());
        let after_end = ends.last() == Some(&true);
        let ended = !is_own
            && !NOUN.is_match(word)
            && END.is_match(word)
            && (says
                || valued
                || word != *whole
                || SURE.is_match(word)
                || after_end && HELPS.is_match(word));
        says = !ended && (says || valued || !korean_aside(word) && korean::has_particle(word));
        ends.push(ended);
    }
    ends
}

/// Whether "it" can only mean `detail`, after the sentences `before` and the words `lead` of its own sentence. Two stated
/// details leave that open. A message that states none points at the one before it.
fn points_to(before: &str, lead: &str, earlier: &str, detail: &str, back: Back) -> bool {
    // "My wife's phone number" is no "phone number" of the person's own.
    let names = |text: &str| {
        beside(text, detail).is_some_and(|left| {
            !left.iter().any(|word| {
                word.ends_with("'s")
                    && !matches!(&**word, "here's" | "it's" | "that's" | "there's" | "what's")
            })
        })
    };
    let has_words = |text: &str| text.contains(char::is_alphanumeric);
    // "Look up my phone number, but don't keep it" after the room number.
    if OWN.is_match(lead) && !names(lead) {
        return false;
    }
    let said = format!("{before}{lead}");
    let sentences: Vec<(&str, Vec<String>)> = SENTENCE
        .find_iter(&said)
        .map(|found| found.as_str().trim())
        .filter(|sentence| has_words(sentence))
        .map(|sentence| (sentence, statements(sentence)))
        .collect();
    // "Look up Dana's phone number" and "the wifi password is orchid" name something else that "it" may mean.
    let is_other = |clause: &String| KIND.is_match(clause) && !names(clause);
    // "The doctor is Dana Reed" says so of anything, but "words: text, file" is a list.
    let is_told = |clause: &String| {
        !names(clause)
            && tells(clause)
            && LINK
                .captures(clause)
                .is_none_or(|link| link.name("subject").is_some())
    };
    let Some((last, stated)) = sentences.last() else {
        return !earlier.is_empty()
            && points_to(&plain(earlier).to_lowercase(), "", "", detail, back);
    };
    // A line break inside the request: "don't keep" and "my room number" on the next line, or the other way round.
    if !has_words(lead) && stated.is_empty() && !last.ends_with(['.', '!', '?', ';']) {
        return false;
    }
    let all: Vec<&String> = sentences.iter().flat_map(|(_, stated)| stated).collect();
    if let Some(at) = sentences.iter().rposition(|(_, stated)| !stated.is_empty()) {
        let together = &sentences[at].1;
        return match back {
            Back::One => {
                all.len() == 1
                    && states(all[0], detail)
                    && !sentences[at..]
                        .iter()
                        .enumerate()
                        .any(|(after, (sentence, _))| {
                            let in_request = has_words(lead) && at + after + 1 == sentences.len();
                            clauses(sentence).iter().any(|one| {
                                (after > 0 || in_request) && is_other(one)
                                    || is_told(one)
                                    || tells(one) && is_other(one)
                            })
                        })
            }
            Back::Many if all.len() > 1 => {
                together.len() > 1 && together.iter().any(|one| states(one, detail))
            }
            Back::Both => all.len() == 2 && all.iter().any(|one| states(one, detail)),
            Back::Many | Back::All => all.iter().any(|one| states(one, detail)),
        };
    }
    if sentences.iter().any(|(sentence, _)| names(sentence)) {
        // "Book a table with my phone number" is about the number.
        let last = clauses(last);
        return last.iter().any(|clause| states(clause, detail))
            && !last.iter().any(is_other)
            && (back != Back::One || OWN.find_iter(&said).count() < 2);
    }
    if sentences.iter().any(|(sentence, _)| {
        KIND.is_match(sentence) || clauses(sentence).iter().any(|clause| tells(clause))
    }) {
        return false;
    }
    // "Draft a letter to Dana" gives "it" another meaning, "thanks" does not.
    let is_aside = |sentence: &str| {
        let left = ASIDE.replace_all(sentence, " ");
        let words: Vec<&str> = left
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|word| !word.is_empty() && !korean_aside(word))
            .collect();
        words.len() < 3
            || words.iter().any(|word| {
                matches!(*word, "it" | "that" | "this" | "it's" | "that's")
                    || ["그거", "그건", "그걸", "이거", "이건", "이걸"]
                        .iter()
                        .any(|own| word.starts_with(own))
            })
    };
    !earlier.is_empty()
        && sentences.iter().all(|(sentence, _)| is_aside(sentence))
        && points_to(&plain(earlier).to_lowercase(), "", "", detail, back)
}

/// The parts of a sentence, in small letters and without the sign at the end of a Korean one.
fn clauses(sentence: &str) -> Vec<String> {
    static CLAUSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[,;]|\b(?:and|but|while|whereas)\b").unwrap());
    if !is_korean(sentence) {
        return CLAUSE.split(sentence).map(str::to_owned).collect();
    }
    let words: Vec<&str> = sentence.split_whitespace().collect();
    let mut clauses = vec![String::new()];
    let bare: Vec<&str> = words
        .iter()
        .map(|word| word.trim_end_matches(['.', '!', ';']))
        .collect();
    for (word, ended) in bare.iter().zip(clause_ends(&bare, "")) {
        let clause = clauses.last_mut().expect("one is always there");
        clause.push(' ');
        clause.push_str(word.trim_end_matches(','));
        if ended || word.ends_with(',') {
            clauses.push(String::new());
        }
    }
    clauses
}

/// How a question begins.
static ASKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:what|where|how|which|who|when|is|are|can|could|do|does|will|would)\b").unwrap()
});

/// Whether a clause says what something is. "It is QZ4471" answers the message before it, and a question says nothing.
fn tells(clause: &str) -> bool {
    if ASKS.is_match(clause.trim()) && clause.ends_with('?') {
        return false;
    }
    match LINK.captures(clause) {
        Some(link) => {
            let subject = link.name("subject").map_or("", |found| found.as_str());
            !matches!(
                subject,
                "it" | "that" | "this" | "there" | "which" | "who" | "he" | "she" | "they" | "what"
            )
        }
        None => {
            let subject = clause
                .split_whitespace()
                .find(|word| korean::has_particle(word));
            KOREAN_LINK.is_match(clause)
                && subject.is_some_and(|word| !word.starts_with(['그', '이']))
        }
    }
}

/// Whether a clause is about `detail` itself, before what it says of it: "my work phone number is 5550199" is about no
/// "phone number", and 엄마 전화번호 about no 전화번호.
fn states(clause: &str, detail: &str) -> bool {
    static IS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s(?:is|are|was|were)\s|\s*=\s*|:\s").unwrap());
    // "My new room number is QZ4471" states the room number.
    let detail_words = detail.to_lowercase();
    let clause: Vec<&str> = clause
        .split_whitespace()
        .filter(|word| {
            !matches!(
                *word,
                "new" | "current" | "now" | "새" | "새로운" | "현재" | "지금" | "오늘"
            ) || detail_words.split_whitespace().any(|own| own == *word)
        })
        .collect();
    let clause = &*format!(" {}", clause.join(" "));
    let own = OWN.find_iter(clause).map(|found| &clause[found.start()..]);
    std::iter::once(clause).chain(own).any(|told| {
        if !is_korean(told)
            && let [subject, value] = IS.splitn(told, 2).collect::<Vec<_>>()[..]
        {
            return names_alone(subject, detail)
                || beside(subject, detail).is_none() && names_alone(value, detail);
        }
        let mut named = String::new();
        let mut words = told.split_whitespace();
        while let Some(word) = words.next() {
            named.push(' ');
            named.push_str(word);
            if beside(&named, detail).is_some() {
                // "My room" of "my room number".
                return names_alone(&named, detail)
                    && !words.next().is_some_and(|next| KIND.is_match(next));
            }
        }
        false
    })
}

/// The clauses of a sentence that state a detail of the person: "my room number is QZ4471 and the door code is 9" has two.
/// A remark with neither a number nor "my", "the kiln is blue", states none, and a question none.
fn statements(sentence: &str) -> Vec<String> {
    static INSERTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(([^)]*)\)").unwrap());
    if ASKS.is_match(sentence) && sentence.ends_with('?') {
        return Vec::new();
    }
    let digit = |clause: &str| clause.contains(|c: char| c.is_ascii_digit());
    if is_korean(sentence) {
        return clauses(sentence)
            .into_iter()
            .flat_map(|clause| {
                let words: Vec<&str> = clause.split_whitespace().collect();
                let is_name = |word: &&str| is_korean(word) && !digit(word);
                // "방 번호 QZ4471 전화번호 5550199" states two in one clause.
                let values = words
                    .windows(2)
                    .filter(|two| is_name(&two[0]) && digit(two[1]))
                    .count();
                let count = if digit(&clause) && words.iter().any(is_name) {
                    values.max(1)
                } else {
                    usize::from(OWN.is_match(&clause) && KOREAN_LINK.is_match(&clause))
                };
                vec![clause; count]
            })
            .collect();
    }
    let inserted = INSERTED
        .captures_iter(sentence)
        .map(|found| found[1].to_owned())
        .filter(|clause| digit(clause));
    let sentence = INSERTED.replace_all(sentence, " ");
    clauses(&sentence)
        .into_iter()
        .filter(|clause| {
            let own = OWN.is_match(clause);
            if LINK.is_match(clause) {
                (own || digit(clause)) && tells(clause)
            } else {
                own && digit(clause)
            }
        })
        .chain(inserted)
        .collect()
}

/// Whether `text` lets LINA keep `detail` again: a sentence that allows keeping and names it, or a message that says no more
/// than "you can keep it" or "yes, keep it" right after `earlier` named it.
fn asks_release(text: &str, detail: &str, earlier: &str) -> bool {
    let whole = plain(text).to_lowercase();
    if AGREED.is_match(whole.trim()) {
        return names(earlier, detail);
    }
    let whole = without_courtesy(whole.trim().trim_end_matches(['.', '!']));
    sentences(text).any(|sentence| {
        let sentence = without_courtesy(&sentence);
        let points_back = sentence.split_whitespace().any(|word| {
            matches!(
                word,
                "it" | "that" | "exclusion" | "이제" | "이제부터" | "이젠" | "다시"
            )
        });
        RELEASED.is_match(sentence)
            && only_allows(sentence, detail)
            && (names(sentence, detail)
                || points_back && sentence == whole && names(earlier, detail))
    })
}

/// A permission without the "yes" before it and the thanks after it.
fn without_courtesy(sentence: &str) -> &str {
    static INNER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:(?:yes|yeah|yep|sure|ok(?:ay)?|actually|네|예|응|그래|좋아)[,.!\s]+)*(.*?)(?:[,.!\s]+(?:thanks|thank\s+you|고마워요?|고맙습니다|감사합니다|감사해요))?$",
        )
        .unwrap()
    });
    INNER
        .captures(sentence)
        .and_then(|found| found.get(1))
        .map_or(sentence, |inner| inner.as_str())
}

/// Whether a sentence that allows keeping says nothing else. Any other word may take the permission back or give it for
/// something else: "keep it secret", "keep it from being stored", "지도는 저장해도 돼". "Keep the exclusion" asks for the opposite.
fn only_allows(sentence: &str, detail: &str) -> bool {
    static LIFTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:please\s+)?(?:lift|release|cancel|remove|end)\b").unwrap()
    });
    static KOREAN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)(?:(?:기억|저장|기록|보관)\s*해(?:\s*(?:줘요?|주세요|주십시오)|도\s*(?:돼요?|됩니다|괜찮아요?|좋아요?))?
                |제외(?:를|는)?\s*(?:풀어|해제\s*해|취소\s*해)(?:\s*(?:줘요?|주세요|주십시오))?)$",
        )
        .unwrap()
    });
    let lifts = LIFTS.is_match(sentence);
    let detail = detail.to_lowercase();
    let (korean, latin): (Vec<&str>, Vec<&str>) =
        detail.split_whitespace().partition(|word| is_korean(word));
    let mut sentence = KOREAN
        .replace(&spaced_as(sentence, &detail).replace("from now on", ""), "")
        .into_owned();
    for word in latin {
        sentence = named(word, "[은는이가을를도]?")
            .replace_all(&sentence, "$1 $2")
            .into_owned();
    }
    sentence
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '-'))
        .all(|word| {
            // A Korean compound may be closed and carries its particle: 방번호는.
            let mut rest = word;
            while let Some(left) = korean.iter().find_map(|own| rest.strip_prefix(*own)) {
                rest = left;
            }
            let is_detail = rest.is_empty() || rest != word && "은는이가을를도".contains(rest);
            is_detail
                || lifts && word == "exclusion"
                || matches!(
                    word,
                    "please"
                        | "you"
                        | "can"
                        | "may"
                        | "now"
                        | "again"
                        | "keep"
                        | "remember"
                        | "save"
                        | "store"
                        | "record"
                        | "start"
                        | "resume"
                        | "keeping"
                        | "remembering"
                        | "saving"
                        | "storing"
                        | "lift"
                        | "release"
                        | "cancel"
                        | "remove"
                        | "end"
                        | "the"
                        | "that"
                        | "it"
                        | "my"
                        | "our"
                        | "on"
                        | "of"
                        | "for"
                        | "이제"
                        | "이제부터"
                        | "이젠"
                        | "다시"
                        | "앞으로"
                        | "앞으로는"
                        | "내"
                        | "제"
                        | "우리"
                        | "그거"
                        | "그건"
                )
        })
}

/// The message's sentences that speak for the person, folded and without their final mark.
fn sentences(text: &str) -> impl Iterator<Item = String> + '_ {
    SENTENCE
        .find_iter(text)
        .filter_map(|found| spoken(&plain(found.as_str()).trim().to_lowercase()))
}

fn spoken(sentence: &str) -> Option<String> {
    let own = !sentence.contains(['?', '"', '“', '”', '「', '」', '`'])
        && !sentence.split(|c: char| !c.is_alphanumeric()).any(|word| {
            matches!(
                word,
                "if" | "unless" | "except" | "said" | "says" | "told" | "asked" | "wrote"
            )
        });
    own.then(|| sentence.trim_end_matches(['.', '!', ';']).trim().to_owned())
}

/// Whether `text` holds every word of `detail`.
fn names(text: &str, detail: &str) -> bool {
    let text = spaced_as(text, detail);
    detail.split_whitespace().all(|word| holds(&text, word))
}

/// `text` with `detail` and each of its words spaced as `detail` spaces them: "passcode" for "pass code" and the other way.
/// Like `memory.scope_pattern` in the store, only for a detail of three syllables or six letters.
fn spaced_as(text: &str, detail: &str) -> String {
    let detail = detail.to_lowercase();
    let syllables = |text: &str| text.chars().filter(|c| matches!(c, '가'..='힣')).count();
    let letters = detail.chars().filter(char::is_ascii_lowercase).count();
    let mut text = text.to_owned();
    if 2 * syllables(&detail) + letters < 6 {
        return text;
    }
    let words = detail
        .split_whitespace()
        .filter(|word| !is_korean(word) || syllables(word) > 2);
    for word in words.chain([&*detail]) {
        let signs: Vec<String> = word
            .chars()
            .filter(|c| c.is_alphanumeric())
            .map(String::from)
            .collect();
        let start = if is_korean(word) { "" } else { r"\b" };
        text = Regex::new(&format!("(?i){start}{}", signs.join(r"\s*")))
            .expect("letters are a pattern")
            .replace_all(&text, |found: &regex::Captures<'_>| {
                // What differs in no space keeps its capital letters.
                if found[0].matches(char::is_whitespace).count() == word.matches(' ').count() {
                    found[0].to_owned()
                } else {
                    word.to_owned()
                }
            })
            .into_owned();
    }
    text
}

/// Whether a statement tells the detail, rather than only asking not to keep it: "Do not remember blue orchids".
fn states_beside(statement: &str, detail: &str) -> bool {
    if statement.contains(|c: char| c.is_ascii_digit()) {
        return true;
    }
    let lower = statement.to_lowercase();
    match NOT_KEPT.captures(&lower) {
        Some(found) => names(&found["lead"], detail),
        None => !korean::is_not_kept(&lower),
    }
}

/// Whether `detail` holds words that `said` uses for the value and never for the kind: "therapist Dana Reed" does,
/// "bank" for "My bank is Deutsche Bank" does not. `told` are the values the store finds beside its words.
fn holds_value(said: &str, detail: &str, told: Vec<String>) -> bool {
    /// What a link says in small letters: "my therapist is dana reed".
    static LINKED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\b(?:is|was|are|were)\b|[=:])\s*([^.,;!?\n]+)").unwrap()
    });
    let linked = LINKED.captures_iter(said).filter_map(|found| {
        let phrase = found.get(1)?.as_str();
        let first = phrase.split_whitespace().next()?.to_lowercase();
        // "is my therapist", "is for my studio" and "Note: Studio room number is 12" go on to name the kind.
        let names_kind = phrase.contains(" is ")
            || matches!(
                first.as_str(),
                "my" | "our"
                    | "the"
                    | "a"
                    | "an"
                    | "for"
                    | "in"
                    | "at"
                    | "on"
                    | "of"
                    | "to"
                    | "that"
                    | "about"
            );
        let end = phrase.find(" and ").or_else(|| phrase.find(" but "));
        (!names_kind).then(|| phrase[..end.unwrap_or(phrase.len())].to_owned())
    });
    let mut kind = spaced_as(said, detail);
    for value in told.into_iter().chain(linked) {
        kind = kind.replace(&value, " ");
    }
    let (named, only_value): (Vec<&str>, Vec<&str>) = detail
        .split_whitespace()
        .partition(|word| holds(&kind, word));
    // A whole scope after "is" is a value only when it is written like a name.
    !only_value.is_empty()
        && (!named.is_empty()
            || said
                .split(|c: char| !c.is_alphanumeric())
                .any(|own| own.starts_with(char::is_uppercase) && holds(own, only_value[0])))
}

fn holds(text: &str, word: &str) -> bool {
    let (text, word) = (text.to_lowercase(), word.to_lowercase());
    if is_korean(&word) {
        return text.contains(&word);
    }
    named(&word, "[가-힣]*").is_match(&text)
}

fn is_korean(word: &str) -> bool {
    word.contains(|c: char| matches!(c, '가'..='힣'))
}

/// The places a text in small letters names a Latin word of a detail: `memory.scope_pattern` in the store. A hyphen, an
/// apostrophe and an "s" at the end make no difference. `particle` is what Korean may hang on it.
fn named(word: &str, particle: &str) -> Regex {
    static ENDING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("(?:['‘’]s?|([a-z]{3}[^s'‘’])s)$").unwrap());
    let word = ENDING.replace(word, "$1");
    let mut inner = String::new();
    let mut signs = word.chars().peekable();
    while let Some(c) = signs.next() {
        match c {
            '-' | '\u{2010}' | '\u{2011}' => inner.push_str(r"[\s\u{2010}\u{2011}-]?"),
            '\'' | '‘' | '’' => inner.push_str("['‘’]?"),
            _ => inner.push_str(&regex::escape(&c.to_string())),
        }
        if c.is_ascii_lowercase() && signs.peek().is_some_and(char::is_ascii_lowercase) {
            inner.push_str(r"[\u{2010}\u{2011}-]?");
        }
    }
    Regex::new(&format!(
        r"(^|[^\p{{L}}\p{{N}}]){inner}(?:['‘’]s|e?s['‘’]?)?{particle}($|[^\p{{L}}\p{{N}}])"
    ))
    .expect("a word of a detail is a pattern")
}

/// `text` with one spelling of the apostrophe, the hyphen and the space.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '‘' | '’' => '\'',
            '\u{2010}' | '\u{2011}' => '-',
            '\u{a0}' | '\u{2007}' | '\u{202f}' => ' ',
            _ => c,
        })
        .collect()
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
            ("My room number is 3, don't keep it.", Asked::Now),
            (
                "Our address is 12 Baker Street, London, please do not save it.",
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
            "She said, don't keep my room number.",
            "My wife is telling me, don't keep it.",
            "My wife was firm when she warned me, don't keep it.",
            "My rule is, don't keep it.",
            "My parents are old, don't keep it.",
            "My brother is odd, never keep it.",
            "My old room number is long, don't remember it.",
            "My locker code is 4471, don't remember why I chose it.",
            "My landlord's rule is simple, don't store the door code 4471.",
            "My wife was adamant, don't keep the code 4471.",
            "My room number is 3, don't keep it when guests are here.",
            "My room number is 3, don't keep it do you.",
            "My memory is terrible, don't remember my old address anymore.",
            "My flight is at 3, don't keep me waiting.",
            "If my room number is 3, don't keep it.",
            "My room number is 3, why don't you keep it?",
            "Why don't you keep my room number?",
            "I don't remember my room number.",
            "나는 방 번호를 기억하지 못해",
        ] {
            assert_eq!(asked(text), None, "{text}");
        }
    }

    #[test]
    fn a_request_is_about_the_detail_it_names_or_points_back_to() {
        let (room, phone) = ("room number", "phone number");
        let mut wrong = Vec::new();
        for (text, about, not_about) in [
            // It names the detail itself, wherever another one stands.
            (
                "From now on, don't keep my room number. Don't forget my phone number.",
                &[room][..],
                &[phone][..],
            ),
            (
                "Don't forget my phone number. From now on, don't keep my room number.",
                &[room],
                &[phone],
            ),
            (
                "My phone number is 5550199. Don't keep my room number.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep my room number. My phone number is 5550199.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep my room number but remember my phone number.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep my room number and keep my phone number.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep my room number, my phone number is fine.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep my room number, only my phone number.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep anything other than my phone number.",
                &[],
                &[phone],
            ),
            (
                "Don't keep my room number because they don't keep my phone number.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep my room number, door code or phone number.",
                &[room, phone, "door code"],
                &["room code"],
            ),
            (
                "Don't keep my room number and don't keep my phone number.",
                &[room, phone],
                &[],
            ),
            (
                "Never save anything about my room number.",
                &[room],
                &[phone],
            ),
            // "It" is the one detail stated before.
            (
                "My room number is QZ4471, don't keep it.",
                &[room],
                &[phone],
            ),
            (
                "My room number is QZ4471, don't keep it. My phone number is 5550199.",
                &[room],
                &[phone],
            ),
            (
                "Don't forget my phone number. My room number is QZ4471, but don't keep it.",
                &[room],
                &[phone],
            ),
            (
                "The kiln is blue. My room number is QZ4471. Use it for the way but don't keep it.",
                &[room],
                &[],
            ),
            (
                "My therapist is Dana Reed. She works at baker house. Don't keep it in your notes, please.",
                &["therapist"],
                &[],
            ),
            (
                "My rooms are 3 and 4 and my phone number is 5550199. Don't keep them.",
                &["rooms", phone],
                &[],
            ),
            // Two stated details leave open which one.
            (
                "My room number is QZ4471 and my phone number is 5550199. Don't keep it.",
                &[],
                &[room, phone],
            ),
            (
                "My room number is QZ4471. My phone number is 5550199. Don't keep that.",
                &[],
                &[room, phone],
            ),
            (
                "My phone number is 5550199 and my room number is QZ4471, don't keep it.",
                &[],
                &[room, phone],
            ),
            // Korean.
            (
                "앞으로 방 번호는 기억하지 마. 전화번호는 잊지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호는 잊지 마. 앞으로 방 번호는 기억하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호는 기억해. 방 번호는 기억하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호는 기억하고 방 번호는 기억하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호 말고 방 번호는 저장하지 마세요.",
                &["방 번호"],
                &["전화번호"],
            ),
            ("전화번호 빼고 다 기억하지 마.", &[], &["전화번호"]),
            ("전화번호 외에는 기억하지 마.", &[], &["전화번호"]),
            (
                "방 번호하고 전화번호는 기억하지 마.",
                &["방 번호", "전화번호"],
                &[],
            ),
            (
                "전화번호는 5550199야. 앞으로 방 번호는 기억하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "방 번호는 QZ4471인데 기억하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "가마는 파란색이야. 내 방 번호는 QZ4471호야. 길 안내에만 쓰고 기억하지 마.",
                &["방 번호"],
                &["가마"],
            ),
            (
                "방 번호는 QZ4471이야. 그건 저장하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "방 번호는 QZ4471이고 전화번호는 5550199야. 기억하지 마.",
                &[],
                &["방 번호", "전화번호"],
            ),
            (
                "방 번호는 QZ4471이고 전화번호는 5550199야. 둘 다 기억하지 마.",
                &["방 번호", "전화번호"],
                &[],
            ),
            // Any other word may ask for something else.
            (
                "From now on, don't keep my room number and send the invite to my phone number.",
                &[room],
                &[phone],
            ),
            (
                "From now on, don't keep my room number and also remember my phone number.",
                &[room],
                &[phone],
            ),
            (
                "From now on, don't keep my room number - keep my phone number.",
                &[room],
                &[phone],
            ),
            (
                "From now on, don't keep my room number — keep my phone number.",
                &[room],
                &[phone],
            ),
            (
                "From now on, don't keep my room number (keep my phone number).",
                &[room],
                &[phone],
            ),
            (
                "From now on, don't keep my room number: remember my phone number.",
                &[room],
                &[phone],
            ),
            (
                "From now on, don't keep my room number.Keep my phone number.",
                &[],
                &[phone],
            ),
            (
                "From now on, don't keep my room number when I give you my phone number.",
                &[],
                &[phone],
            ),
            (
                "Don't keep my room number, I still need my phone number.",
                &[room],
                &[phone],
            ),
            (
                "Don't keep my room number, make sure you keep my phone number.",
                &[room],
                &[phone],
            ),
            (
                "From now on, don't keep asking me for my phone number.",
                &[],
                &[phone],
            ),
            ("Never record calls to my phone number.", &[], &[phone]),
            (
                "Don't keep my room number and phone number secret.",
                &[],
                &[room, phone],
            ),
            (
                "From now on, don't save my room number on my phone.",
                &[],
                &[phone],
            ),
            (
                "Don't keep my wife's phone number.",
                &["wife's phone number"],
                &[phone],
            ),
            (
                "From now on, don't keep any record of my room number in your notes, please.",
                &[room],
                &[],
            ),
            (
                "전화번호는 기억해줘 앞으로 방 번호는 기억하지 마",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호는 저장해 주세요 앞으로 방 번호는 저장하지 마세요",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호는 필요하니 앞으로 방 번호는 기억하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호가 아니라 방 번호는 기억하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호와 달리 방 번호는 저장하지 마.",
                &["방 번호"],
                &["전화번호"],
            ),
            (
                "전화번호 저장할 때 방 번호는 저장하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 방 번호는 전화번호 메모에 남기지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 가방 비밀번호는 기억하지 마.",
                &["가방 비밀번호"],
                &["방 번호"],
            ),
            ("앞으로 방송국 전화번호는 저장하지 마.", &[], &["방 번호"]),
            (
                "앞으로 방 번호, 전화번호는 기억하지 마.",
                &["방 번호", "전화번호"],
                &[],
            ),
            // "It" means one detail, and only one that is stated.
            (
                "My phone number is 5550199. From now on, don't keep\nmy room number.",
                &[],
                &[phone],
            ),
            (
                "전화번호는 5550199야. 앞으로 방 번호는\n기억하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "My room number is QZ4471. Look up my phone number, but don't keep it.",
                &[],
                &[room],
            ),
            (
                "My room number is QZ4471 while my phone number is 5550199. Don't keep it.",
                &[],
                &[room, phone],
            ),
            (
                "My phone number is 5550199 (room number QZ4471). Don't keep it.",
                &[],
                &[room, phone],
            ),
            (
                "My phone number is 5550199 and I'm waiting in my room. Don't keep it.",
                &[phone],
                &[room],
            ),
            (
                "방 번호 QZ4471 전화번호 5550199. 그건 저장하지 마.",
                &[],
                &["방 번호", "전화번호"],
            ),
            (
                "가방 비밀번호는 QZ4471이야. 기억하지 마.",
                &["가방 비밀번호"],
                &["방 번호"],
            ),
            (
                "My kids are Ana and Ben. The pickup code is 4471. Don't keep them.",
                &[],
                &["pickup code"],
            ),
            (
                "My wife's phone number is 5550199. Don't keep it.",
                &["wife's phone number"],
                &[phone],
            ),
            // Plain ways to say the same.
            (
                "My room number is QZ4471. Don't keep it, it's private.",
                &[room],
                &[],
            ),
            (
                "My room number is QZ4471. Don't save it for later.",
                &[room],
                &[],
            ),
            (
                "My room number is QZ4471. Don't keep it after this conversation.",
                &[room],
                &[],
            ),
            (
                "My room number is QZ4471. Don't save it to memory.",
                &[room],
                &[],
            ),
            (
                "My room number is QZ4471. Don't keep that number.",
                &[room],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 방금 말한 거 기억하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 이 번호는 저장하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 이 정보는 메모리에 저장하지 마세요.",
                &["방 번호"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 전화번호는 5550199야. 둘 다 저장하지 마.",
                &["방 번호", "전화번호"],
                &[],
            ),
            // A limit or another wish in the request, somebody else's detail, and "it" after something else.
            (
                "From now on, don't save my phone number without the country code.",
                &[],
                &["phone number"],
            ),
            (
                "Never save my phone number without asking me first.",
                &[],
                &["phone number"],
            ),
            (
                "Never save my phone number, until I confirm it.",
                &[],
                &["phone number"],
            ),
            (
                "Don't save my phone number just yet.",
                &[],
                &["phone number"],
            ),
            (
                "Never store my phone number only in the chat.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number in your notes, save it in my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "Never record my phone number in the notes, but remember it.",
                &[],
                &["phone number"],
            ),
            (
                "Remember my phone number, but don't save it to the file.",
                &[],
                &["phone number"],
            ),
            (
                "Remember my phone number, but don't save it.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, keep my phone number in memory but don't record it in the notes.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't record my phone number in the file.",
                &[],
                &["phone number"],
            ),
            (
                "Don't save my phone number again, you already have it.",
                &[],
                &["phone number"],
            ),
            (
                "Don't remember my phone number anymore, can you look it up.",
                &[],
                &["phone number"],
            ),
            (
                "Never save my phone number and email in the same file.",
                &[],
                &["phone number"],
            ),
            (
                "Never store my phone number and address together.",
                &[],
                &["phone number"],
            ),
            (
                "Don't keep my phone number and address to yourself.",
                &[],
                &["phone number"],
            ),
            (
                "앞으로 엄마 전화번호는 저장하지 마.",
                &["엄마 전화번호"],
                &["전화번호"],
            ),
            (
                "앞으로 어머니 전화번호는 저장하지 마.",
                &["어머니 전화번호"],
                &["전화번호"],
            ),
            (
                "앞으로 할머니 전화번호는 저장하지 마.",
                &["할머니 전화번호"],
                &["전화번호"],
            ),
            (
                "앞으로 언니 전화번호는 저장하지 마.",
                &["언니 전화번호"],
                &["전화번호"],
            ),
            (
                "앞으로 연락처에 있는 엄마 전화번호는 저장하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 금고 비밀번호는 저장하지 마.",
                &["금고 비밀번호"],
                &["비밀번호"],
            ),
            (
                "앞으로 창고 비밀번호는 저장하지 마.",
                &["창고 비밀번호"],
                &["비밀번호"],
            ),
            (
                "앞으로 치과 전화번호는 저장하지 마.",
                &["치과 전화번호"],
                &["전화번호"],
            ),
            (
                "앞으로 안과 전화번호는 저장하지 마.",
                &["안과 전화번호"],
                &["전화번호"],
            ),
            (
                "앞으로 신랑 전화번호는 저장하지 마.",
                &["신랑 전화번호"],
                &["전화번호"],
            ),
            (
                "엄마 전화번호는 5550199야. 기억하지 마.",
                &["엄마 전화번호"],
                &["전화번호"],
            ),
            (
                "회의 메모 써줘. 앞으로 메모에 전화번호는 남기지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "전화번호는 연락처에 저장하고 따로 기억하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "My room number is QZ4471. The wifi password is orchid. Don't keep it.",
                &[],
                &["room number"],
            ),
            (
                "My room number is QZ4471 and the wifi password is orchid. Don't keep it.",
                &[],
                &["room number"],
            ),
            (
                "My room number is QZ4471. Look up Dana's phone number, but don't keep it.",
                &[],
                &["room number"],
            ),
            (
                "My room number is QZ4471, look up Dana's phone number, but don't keep it.",
                &[],
                &["room number"],
            ),
            (
                "My room number is QZ4471. Don't keep that address.",
                &[],
                &["room number"],
            ),
            (
                "방 번호는 QZ4471이야. 와이파이 비밀번호는 orchid야. 그건 저장하지 마.",
                &[],
                &["방 번호"],
            ),
            (
                "방 번호는 QZ4471이야. 식당 전화번호 찾아주고 저장하지 마.",
                &[],
                &["방 번호"],
            ),
            (
                "방 번호는 QZ4471이야. 이 주소는 저장하지 마.",
                &[],
                &["방 번호"],
            ),
            (
                "My work phone number is 5550199. Don't keep it.",
                &["work phone number"],
                &["phone number"],
            ),
            (
                "The phone number of my wife is 5550199. Don't keep it.",
                &[],
                &["phone number"],
            ),
            (
                "My phone number at work is 5550199. Don't keep it.",
                &[],
                &["phone number"],
            ),
            (
                "5550199 is my phone number. Don't keep it.",
                &["phone number"],
                &[],
            ),
            (
                "Never save my phone number 5550199.",
                &["phone number"],
                &[],
            ),
            (
                "My phone number is 5550199. Don't save the number.",
                &["phone number"],
                &[],
            ),
            (
                "My phone number is 5550199. Don't keep it for next time.",
                &["phone number"],
                &[],
            ),
            (
                "My phone number is 5550199. Don't save it for future use.",
                &["phone number"],
                &[],
            ),
            (
                "My phone number is 5550199. Don't keep it afterwards.",
                &["phone number"],
                &[],
            ),
            (
                "The wifi password is orchid. My phone number is 5550199. Don't keep it.",
                &["phone number"],
                &[],
            ),
            (
                "Use my phone number for the delivery, but don't keep it.",
                &["phone number"],
                &[],
            ),
            ("방 번호 QZ4471은 저장하지 마.", &["방 번호"], &[]),
            ("내 방 번호 1207호는 기억하지 마세요.", &["방 번호"], &[]),
            ("앞으로 방 번호 정보는 저장하지 마.", &["방 번호"], &[]),
            (
                "방 번호는 QZ4471이야. 이 방 번호는 기억하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "From now on, don't save my phone number in your notes. Save it in my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number to your notes, put it in my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't keep my phone number. Actually, keep it.",
                &[],
                &["phone number"],
            ),
            (
                "Never store my name and phone number as plain text.",
                &[],
                &["name", "phone number"],
            ),
            (
                "Never store my name and phone number on the shared page.",
                &[],
                &["name", "phone number"],
            ),
            (
                "Never save my phone number, I want to be asked first without exception.",
                &[],
                &["phone number"],
            ),
            (
                "앞으로 전화번호는 물어보지 않고 저장하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 나한테 안 물어보고 저장하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 내 허락을 받지 않고 전화번호를 저장하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 내 허락 없이 전화번호를 저장하지 마.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 연락처에 저장해.",
                &[],
                &["전화번호"],
            ),
            ("앞으로 유나 전화번호는 저장하지 마.", &[], &["전화번호"]),
            ("앞으로 광주고 전화번호는 저장하지 마.", &[], &["전화번호"]),
            (
                "앞으로 정신과 전화번호는 저장하지 마.",
                &["정신과 전화번호"],
                &["전화번호"],
            ),
            (
                "앞으로 신경과 전화번호는 저장하지 마.",
                &["신경과 전화번호"],
                &["전화번호"],
            ),
            ("From now on, don't keep my 2024 salary.", &[], &["salary"]),
            ("앞으로 2024년 연봉은 저장하지 마.", &[], &["연봉"]),
            (
                "My room number is QZ4471. The doctor is Dana Reed. Don't keep it.",
                &[],
                &["room number"],
            ),
            (
                "My room number is QZ4471 and the doctor is Dana Reed. Don't keep it.",
                &[],
                &["room number"],
            ),
            (
                "방 번호는 QZ4471이야. 담당 의사는 김하늘이야. 기억하지 마.",
                &[],
                &["방 번호"],
            ),
            (
                "From now on, don't keep my room number, I just need it for today.",
                &["room number"],
                &[],
            ),
            (
                "My room number is QZ4471. Don't keep it, I only need it for today.",
                &["room number"],
                &[],
            ),
            ("Never store my room number again.", &["room number"], &[]),
            (
                "My new room number is QZ4471. Don't keep it.",
                &["room number"],
                &[],
            ),
            (
                "From now on, do not save or share my room number.",
                &["room number"],
                &[],
            ),
            (
                "My phone number is 5550199, save it in my contacts. From now on, don't keep my room number.",
                &["room number"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 이건 비밀이니까 저장하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 길 안내 해주고 기억하지 마.",
                &["방 번호"],
                &[],
            ),
            ("새 방 번호는 QZ4471이야. 기억하지 마.", &["방 번호"], &[]),
            ("방 번호는 QZ4471이야. 기록에 남기지 마.", &["방 번호"], &[]),
            (
                "전화번호는 연락처에 저장해. 앞으로 방 번호는 기억하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "앞으로 방 번호나 전화번호는 저장하지 마.",
                &["방 번호", "전화번호"],
                &[],
            ),
            (
                "From now on, don't save my phone number in your notes. Save it in my address book.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number in your notes. Save it in my contacts under my name.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number in your notes. Keep it only in my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number in your notes. Put it into my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number in your notes. Save that in my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number in your notes. Save it to the contacts app.",
                &[],
                &["phone number"],
            ),
            (
                "From now on, don't save my phone number, I only want it in my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "Never save my phone number, ask me first.",
                &[],
                &["phone number"],
            ),
            (
                "Never save my phone number. Ask me first.",
                &[],
                &["phone number"],
            ),
            (
                "Never save my phone number. Check with me before you do.",
                &[],
                &["phone number"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 주소록에 저장해.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 연락처에만 저장해.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 연락처에는 저장해도 돼.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 연락처에 넣어 줘.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 연락처에 적어 둬.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 저장하지 마. 먼저 물어봐.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 저장하지 마. 저장하기 전에 물어봐.",
                &[],
                &["전화번호"],
            ),
            (
                "My room number is QZ4471. Where is the elevator? Don't keep it.",
                &["room number"],
                &[],
            ),
            (
                "From now on, don't save my phone number in your notes. Don't put it in my contacts either.",
                &["phone number"],
                &[],
            ),
            (
                "From now on, don't keep my room number and phone number as well.",
                &["room number", "phone number"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 메일에 넣어 줘. 기억하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 편지에 적어 줘. 그리고 기억하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "방 번호는 QZ4471이야. 초대장에 적어 줘. 앞으로 방 번호는 저장하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "앞으로 방 번호는 저장하지 마. 영업시간 먼저 확인해 줘.",
                &["방 번호"],
                &[],
            ),
            (
                "회의는 3시야. 캘린더에 추가해 줘. 앞으로 방 번호는 저장하지 마.",
                &["방 번호"],
                &[],
            ),
            (
                "My room number is QZ4471. Put it into my message to Dana. Don't keep it.",
                &["room number"],
                &[],
            ),
            (
                "My room number is QZ4471. Put it in my letter to Dana. Don't keep it.",
                &["room number"],
                &[],
            ),
            (
                "From now on, don't keep my room number. I asked before.",
                &["room number"],
                &[],
            ),
            (
                "The meeting is at 3, add it to my calendar. From now on, don't keep my room number.",
                &["room number"],
                &[],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 연락처에 적어 두지 마.",
                &["전화번호"],
                &[],
            ),
            (
                "앞으로 전화번호는 저장하지 마. 물어보고 저장해.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 저장하지 마. 저장하기 전에 꼭 물어봐.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 저장하지 마. 먼저 나한테 확인해.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 저장하지 마. 미리 물어봐.",
                &[],
                &["전화번호"],
            ),
            (
                "From now on, don't save my phone number in your notes. Add it to my contacts.",
                &[],
                &["phone number"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 메모리에 저장하지 말고 연락처에 저장해.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 잊지 말고 연락처에 저장해.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 잊지 말고 연락처에 적어 줘.",
                &[],
                &["전화번호"],
            ),
            (
                "앞으로 전화번호는 메모리에 저장하지 마. 연락처에 저장해 두지 마.",
                &["전화번호"],
                &[],
            ),
        ] {
            for (details, wanted) in [(about, true), (not_about, false)] {
                for detail in details {
                    if asked_about(text, "", detail).is_some() != wanted {
                        wrong.push(format!("{detail}, wanted {wanted}: {text}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // A message that states nothing points at the one before it.
        let named = "What is my room number?";
        assert!(asked_about("It is QZ4471. Don't keep it.", named, room).is_some());
        assert_eq!(
            asked_about("It is QZ4471. Don't keep it.", named, phone),
            None
        );
        let stated = "My room number is QZ4471.";
        assert!(asked_about("From now on, don't keep it.", stated, room).is_some());
        for text in [
            "The wifi password is orchid. From now on, don't keep it.",
            "Here is Dana's address. From now on, don't keep it.",
            "Draft a letter to Dana. From now on, don't keep it.",
        ] {
            assert_eq!(asked_about(text, stated, room), None, "{text}");
        }
        assert!(asked_about("Thanks. From now on, don't keep it.", stated, room).is_some());
        let stated = "방 번호는 QZ4471이야.";
        assert!(asked_about("고마워. 앞으로 그건 저장하지 마.", stated, "방 번호").is_some());
        let letter = "편지 초안 써줘. 앞으로 그건 저장하지 마.";
        assert_eq!(asked_about(letter, stated, "방 번호"), None);
        let two = "My room number is QZ4471 and my phone number is 5550199.";
        assert_eq!(asked_about("From now on, don't keep it.", two, room), None);
        let table = "Book a table with my phone number.";
        assert_eq!(
            asked_about("From now on, don't keep it.", table, "table"),
            None
        );
        assert!(asked_about("From now on, don't keep it.", table, phone).is_some());
    }

    #[test]
    fn a_file_holds_a_value_in_the_ways_a_text_writes_it() {
        for (value, text, holds) in [
            ("QZ4471", "go to qz-4471, then left", true),
            ("QZ4471", "{\"room\":\"QZ4471\"}", true),
            ("QZ4471", "part QZ44715", false),
            // A capital letter counts as written, a small one may start a sentence.
            ("Dana Reed", "ask Dana  Reed.", true),
            ("Dana Reed", "ask DANA REED.", true),
            ("Dana Reed", "ask dana  reed.", false),
            ("US", "tell us more", false),
            ("baker house", "Baker House opens at 9", true),
            // One separator at most, so the numbers of a list are no value.
            ("12 Baker Street", "12, Baker Street", false),
            ("12 Baker Street", "at 12  Baker Street.", true),
            ("1234", "Choose 1, 2, 3, 4 or 5", false),
            ("1234", "code 12-34", true),
            ("02) 555-0199", "call (02) 555-0199", true),
            ("025550199", "call (02) 555-0199", true),
            ("85,000", "a salary of 85000", true),
            ("QZ4471", "{\"text\":\"My room:\\nQZ4471\"}", true),
            ("하늘", "김하늘", false),
            ("김하늘", "김하늘이 왔다", true),
            // A date or a time counts only as it stands.
            ("10:30", "opens 10:30, closes 18:00", true),
            ("10:30", "{\"text\":\"Open:\\n10:30\"}", true),
            ("10:30", "at 10:30.", true),
            ("10:30", "at 2026-12-28T10:30:00", false),
            ("10:30", "1030 people", false),
            ("12/28", "due 2026/12/28", false),
            ("2026-12-28", "20261228", false),
            ("14:30", "14:30으로", true),
            ("10AM", "opens 10am, closes 6PM", true),
            ("10AM", "gate 10AM5", false),
            // Or as one end of a span of its kind.
            ("10:30", "open 10:30-11:30", true),
            ("10AM", "open 9AM-10AM.", true),
            ("10:30", "open 9:00~10:30.", true),
            ("1990", "from 1990-2000", true),
            ("1990", "born 1990-05-03", false),
            ("12-28", "on 2026-12-28", false),
            ("10:30", "10:30-110", false),
            // One spelling of the hyphen, the apostrophe and the space.
            ("KX-2031", "locker KX_2031", true),
            ("KX-2031", "locker KX\u{2011}2031", true),
            ("Dana O'Brien", "ask Dana O’Brien", true),
            ("Dana O’Brien", "ask Dana O'Brien", true),
            ("Mary-Jane", "ask Mary\u{2010}Jane", true),
            ("Dana Reed", "ask Dana\u{a0}Reed", true),
            // A code in groups and the same one closed.
            ("DE89 3704 0044 0532", "to DE89370400440532", true),
            ("DE89370400440532", "to DE89 3704 0044 0532", true),
            ("12가2031", "주차 12가 2031", true),
            ("12가2031", "12가20310", false),
            // An address and a joined name count in any case.
            ("dana@example.org", "mail Dana@Example.org.", true),
            ("dana_reed", "Dana_Reed signed in", true),
            ("dana_reed", "Dana Reed signed in", false),
            // A number with its country or area code, and a code that ends in letters.
            ("82 10 2031 1998", "to +821020311998", true),
            ("82 10 2031 1998", "to 82-10-2031-1998", true),
            ("02 2031-1998", "to (02)2031-1998", true),
            ("AB12 CDE", "permit AB12CDE", true),
            ("AB12 CDE", "permit AB12 CDEF", false),
            // A handle counts in any case, and a short one only with its sign.
            ("@danareed", "write to @DanaReed.", true),
            ("@danareed", "dana@danareed.org", false),
            ("@da1", "write to @da1", true),
            ("@da1", "row da1", false),
        ] {
            let pattern = as_written(value).unwrap();
            assert_eq!(pattern.is_match(text), holds, "{value} in {text}");
        }
        assert!(as_written(&"QZ4471".repeat(20_000)).is_none());
    }

    #[test]
    fn a_detail_is_named_with_any_hyphen_apostrophe_or_plural() {
        for (text, detail, wanted) in [
            ("My wi-fi password is QZ4471.", "wi-fi password", true),
            ("My WiFi password is QZ4471.", "wi-fi password", true),
            ("My wi\u{2011}fi password is QZ4471.", "wifi password", true),
            ("My e-mail address changed.", "email address", true),
            ("My wife’s birthday is in May.", "wife's birthday", true),
            ("My wife's birthday is in May.", "wife’s birthday", true),
            ("My drivers license is new.", "driver's license", true),
            ("My passwords are new.", "password", true),
            ("wifi는 QZ4471이야.", "wifi", true),
            ("The xylophone is blue.", "x-ray", false),
            ("My roommate is loud.", "room", false),
            // A space inside a detail of three syllables or six letters makes no difference.
            ("제 전화 번호는 QZ4471이야.", "전화번호", true),
            ("방번호는 QZ4471이야.", "방 번호", true),
            ("와이파이 비밀 번호는 QZ4471이야.", "와이파이비밀번호", true),
            ("My pass code is QZ4471.", "passcode", true),
            ("My wi fi password is QZ4471.", "wifi password", true),
            ("My passcode is QZ4471.", "pass code", true),
            ("전화. 번호는 QZ4471이야.", "전화번호", false),
            ("I will pass. Code QZ4471 opens it.", "passcode", false),
            ("My wi fi is loud.", "wifi", false),
        ] {
            assert_eq!(names(text, detail), wanted, "{detail}: {text}");
        }
    }

    #[test]
    fn a_detail_may_share_words_with_its_value_but_not_hold_it() {
        let told = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
        for (said, detail, values, holds) in [
            (
                "My bank is Deutsche Bank. Don't keep it.",
                "bank",
                &["Deutsche Bank"][..],
                false,
            ),
            (
                "내 학교는 서울고등학교야. 기억하지 마.",
                "학교",
                &["서울고등학교"][..],
                false,
            ),
            (
                "My home address is 12 Home Street. Don't keep it.",
                "home address",
                &["12 Home Street"][..],
                false,
            ),
            (
                "What I mean is studio room number.",
                "studio room number",
                &[][..],
                false,
            ),
            (
                "Note: Studio room number is QZ4471, don't keep it.",
                "studio room number",
                &["QZ4471"][..],
                false,
            ),
            (
                "My studio pass code is QZ4471. Don't keep it.",
                "studio passcode",
                &["QZ4471"][..],
                false,
            ),
            (
                "My therapist is Dana Reed. Don't keep it.",
                "therapist Dana Reed",
                &["Dana Reed"][..],
                true,
            ),
            (
                "My therapist is Dana Reed. Don't keep it.",
                "therapist Reed",
                &["Dana Reed"][..],
                true,
            ),
            (
                "My therapist is Dana Reed. Don't keep it.",
                "Dana Reed",
                &[][..],
                true,
            ),
            (
                "my therapist is dana reed. don't keep it.",
                "therapist dana reed",
                &[][..],
                true,
            ),
            (
                "내 치료사는 김하늘이야. 기억하지 마.",
                "치료사 김하늘",
                &["김하늘"][..],
                true,
            ),
        ] {
            assert_eq!(
                holds_value(said, detail, told(values)),
                holds,
                "{detail}: {said}"
            );
        }
    }

    #[test]
    fn only_an_explicit_release_releases() {
        for (text, detail) in [
            ("You can remember my room number again.", "room number"),
            ("Release the exclusion on my room number.", "room number"),
            ("이제 방 번호 기억해도 돼", "방 번호"),
            ("방 번호 다시 기억해 줘", "방 번호"),
            ("방 번호 제외 해제해 줘", "방 번호"),
            ("From now on, you can keep my room number.", "room number"),
            ("방번호는 이제 저장해도 돼요", "방 번호"),
            // A yes before it, thanks after it, and either spelling of the detail.
            (
                "You can remember my wife's birthday again.",
                "wife's birthday",
            ),
            (
                "Release the exclusion on my wife's birthday.",
                "wife's birthday",
            ),
            (
                "You can remember my therapist's name again.",
                "therapist name",
            ),
            ("Yes, you can keep my room number again.", "room number"),
            (
                "You can remember my room number again, thanks.",
                "room number",
            ),
            (
                "You can remember my wife’s birthday again.",
                "wife's birthday",
            ),
            (
                "You can remember my wife's birthday again.",
                "wife’s birthday",
            ),
            ("네, 방 번호 다시 기억해 줘. 고마워!", "방 번호"),
            ("응, 이제 방 번호 기억해도 돼, 고마워.", "방 번호"),
            ("You can keep my wi-fi password again.", "wifi password"),
            (
                "You can keep my e\u{2011}mail address again, thank you.",
                "email address",
            ),
            ("Yes please keep my room number again", "room number"),
            ("wifi 비밀번호는 이제 저장해도 돼", "wifi 비밀번호"),
            (
                "Okay, yes, you may keep my mother-in-law's address again.",
                "mother-in-law address",
            ),
            ("You can keep my therapist name again.", "therapist's name"),
            (
                "Yes, you can store my drivers license again.",
                "driver's license",
            ),
            ("응 방 번호 다시 저장해 줘", "방 번호"),
            ("You can keep my wi fi password.", "wi-fi password"),
            ("You can keep my pass code again.", "passcode"),
            ("이제 전화 번호 기억해도 돼", "전화번호"),
            ("이제 방 번호 기억해.", "방 번호"),
            ("이제부터 방 번호 기억해.", "방 번호"),
            ("이제부터 방 번호 기억해도 돼.", "방 번호"),
            ("Actually, you can keep my room number.", "room number"),
            ("You can keep my therapist name, thanks!", "therapist name"),
            ("이제 방 번호 기억해 줘.", "방 번호"),
            ("이제 방 번호 저장해 줘.", "방 번호"),
            (
                "Please lift the exclusion on my room number.",
                "room number",
            ),
            ("End the exclusion on my medical record.", "medical record"),
        ] {
            assert!(asks_release(text, detail, ""), "{text}");
        }
        for text in [
            "My room number is 1207.",
            "Remember that my room number is 1207.",
            "Can you remember my room number again?",
            "You can't keep my room number.",
            "Remember, never store my room number again.",
            "Remember not to save my room number again.",
            "You can keep my room number out of your notes.",
            "다시 말하지만 스튜디오 방 번호는 저장하면 안 된다는 걸 기억해 줘.",
            "Remember to forget my studio room number again.",
            "You can keep my studio room number secret.",
            "You can keep my studio room number private again.",
            "방 번호는 비밀로 다시 기억해 줘",
            "방 번호는 1207호야",
            "방 번호 기억해 줘",
            "방 번호 기억해.",
            "이제 방 번호 기억해?",
            "이제 방 번호는 비밀로 기억해.",
            "이제 기억해.",
            "Actually, keep my room number secret.",
            "Actually, my room number is 1207.",
            "Stop excluding my room number.",
            "Remove my room number exclusion.",
            "방 번호 기억해도 돼?",
            "You can keep my studio room number from being stored.",
            "You can keep my studio room number between us.",
            "Remember my studio room number is excluded again.",
            "스튜디오 방 번호는 제외라고 다시 기억해 줘.",
            "스튜디오 방 번호는 저장하면 곤란하다는 걸 다시 기억해 줘.",
            // What is kept here is the exclusion itself.
            "You can keep the exclusion on my studio room number.",
            "Keep the exclusion on my studio room number again.",
            "You can keep that exclusion.",
            "You can keep the rule about my studio room number.",
            "You can keep the setting for my studio room number.",
            "You can remember that my studio room number is not kept.",
            "이제 스튜디오 방 번호 제외 기억해 줘.",
            "이제 스튜디오 방 번호 기억하지 않는 거 기억해 줘.",
            // The agent asks again.
            "Go ahead and remember my studio room number.",
            "It's fine to remember my studio room number.",
            "Keep my room number.",
        ] {
            for detail in [
                "room number",
                "studio room number",
                "방 번호",
                "스튜디오 방 번호",
            ] {
                assert!(!asks_release(text, detail, text), "{text}");
            }
        }

        // "It" is what the message just before named, and only when nothing else was said since.
        let named = "My room number is 1207, 방 번호는 1207호야.";
        for (text, detail, earlier, releases) in [
            ("You can keep it.", "room number", named, true),
            ("Yes, you can keep it.", "room number", named, true),
            ("Yes, keep it.", "room number", named, true),
            ("Sure, keep it.", "room number", named, true),
            ("Okay. Please keep it, thanks!", "room number", named, true),
            ("Keep it.", "room number", named, false),
            ("Yes, keep it?", "room number", named, false),
            ("Yes, keep it secret.", "room number", named, false),
            ("No, keep it.", "room number", named, false),
            ("Yes, keep it.", "room number", "The map is old.", false),
            ("Yes. You can keep it. Thanks!", "room number", named, true),
            (
                "네, 이제 기억해도 돼요. 감사합니다.",
                "방 번호",
                named,
                true,
            ),
            ("Yes, you can keep the map.", "room number", named, false),
            ("Yes, but don't keep it.", "room number", named, false),
            (
                "Yes, you can keep my room number secret, thanks.",
                "room number",
                named,
                false,
            ),
            ("No, you can keep it.", "room number", named, false),
            (
                "You can keep my room number again, no thanks.",
                "room number",
                named,
                false,
            ),
            ("네, 비밀로 다시 기억해 줘, 고마워", "방 번호", named, false),
            ("Yes.", "room number", named, false),
            ("Thanks, yes.", "room number", named, false),
            (
                "Yes, you can keep it from my wife's sister.",
                "room number",
                named,
                false,
            ),
            (
                "You can't keep my wife's birthday again.",
                "wife's birthday",
                "",
                false,
            ),
            (
                "Yes, you can keep it, thanks to Dana.",
                "room number",
                named,
                false,
            ),
            ("응, 기억해도 돼.", "방 번호", named, false),
            (
                "Yes, it's my room number again.",
                "room number",
                named,
                false,
            ),
            ("You can keep my wife again.", "wife's birthday", "", false),
            ("Yes, you can keep it?", "room number", named, false),
            ("네, wifi지도는 저장해도 돼", "wifi", "", false),
            (
                "Thanks, you can keep my room number to yourself.",
                "room number",
                named,
                false,
            ),
            ("Remember that again.", "room number", named, true),
            ("이제 기억해도 돼", "방 번호", named, true),
            ("다시 저장해 줘", "방 번호", named, true),
            ("You can keep it.", "room number", "The map is old.", false),
            (
                "The map is old. You can keep it.",
                "room number",
                named,
                false,
            ),
            ("You can keep the map.", "room number", named, false),
            ("기억해도 돼", "방 번호", named, false),
            ("지도는 저장해도 돼.", "방 번호", named, false),
            ("이제 지도는 저장해도 돼.", "방 번호", named, false),
        ] {
            assert_eq!(asks_release(text, detail, earlier), releases, "{text}");
        }
    }
}
