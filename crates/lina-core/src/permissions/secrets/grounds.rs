//! Whether a goal's task may take the vault items it names, decided before its run is queued (lina#572).
//!
//! The ground is the person's own words on that goal: their latest decision whose message names the item as a word
//! of its own, not inside another word like `email` for `mail`. Words that say not to use it (`don't use mail`,
//! `mail 쓰지 마`) hold the task, however it was allowed before. An earlier use of the item, by this goal or any
//! other, is not a ground. Archiving or deleting the item after those words withdraws them. Without a ground only
//! that task waits: nothing is read from the vault, no card opens, and the goal's other tasks go on. Each verdict is
//! a decision row of the goal that names the task, the item and a fixed reason.

use serde_json::{Value, json};
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::Entry;
use crate::goals::{self, Content, GoalId, Origin, TaskId};
use crate::store::{self, AgentId, StoreError, Transaction};

/// A task that would be queued now and names vault items.
const TASK: &str = "SELECT t.n, t.secrets, g.goal_id, g.agent FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1 AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND jsonb_array_length(t.secrets) > 0
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id
                      AND r.state IN ('queued', 'running', 'checking', 'unverified'))";
/// The person's words on the goal that hold the item's title, newest first, read in the goal agent's scope, and
/// whether the item was archived or deleted after each. [`named`] tells which of them name the item.
const WORDS: &str = "SELECT d.decision_id, m.content, EXISTS (SELECT FROM permissions.secret_uses u
        WHERE u.title = $2 AND u.action IN ('archive', 'delete') AND u.at > d.at)
    FROM goals.decisions d JOIN talk.messages m ON m.message_id = d.message_id
    WHERE d.goal_id = $1 AND d.origin = 'person' AND m.role = 'user' AND m.speaker = 'owner'
      AND strpos(lower(m.content), lower($2)) > 0
    ORDER BY d.decision_id DESC";
const LAST: &str = "SELECT data -> 'secret_grounds' FROM goals.decisions
    WHERE goal_id = $1 AND data #>> '{secret_grounds,task}' = $2::int::text AND data #>> '{secret_grounds,item}' = $3
    ORDER BY decision_id DESC LIMIT 1";

pub const ALLOWED: &str = "the person's words on this goal name this vault item";
pub const NO_WORDS: &str =
    "held before it runs: no words of the person on this goal name this vault item";
pub const WITHDRAWN: &str = "held before it runs: this vault item was archived or deleted after the person's words named it";
pub const REFUSED: &str = "held before it runs: the person's latest words on this goal that name this vault item say not to use it";

/// Whether the task's run may be queued now. A task with no vault item, or that would not be queued anyway, is clear.
pub(crate) async fn clear(tx: &Transaction<'_>, task: TaskId) -> Result<bool, StoreError> {
    let Some(row) = tx.query_opt(TASK, &[&task.0]).await? else {
        return Ok(true);
    };
    let (n, entries, goal, agent): (i32, Json<Vec<Entry>>, Uuid, String) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    let (goal, agent) = (GoalId(goal), AgentId::new(agent));
    let mut items: Vec<&str> = entries.0.iter().map(|e| e.item.as_str()).collect();
    items.sort_unstable();
    items.dedup();
    let mut clear = true;
    for item in items {
        let rows = store::within(tx, &agent, async || {
            Ok::<_, StoreError>(tx.query(WORDS, &[&goal.0, &item]).await?)
        })
        .await?;
        let latest = rows.iter().find_map(|r| {
            named(r.get(1), item).map(|said| (r.get::<_, i64>(0), said, r.get::<_, bool>(2)))
        });
        let held =
            |why, id| json!({"task": n, "item": item, "verdict": "held", "why": why, "words": id});
        let verdict = match latest {
            Some((id, Said::Use, false)) => {
                json!({"task": n, "item": item, "verdict": "allowed", "why": ALLOWED, "words": id})
            }
            Some((id, Said::Use, true)) => held(WITHDRAWN, id),
            Some((id, Said::Refuse, _)) => held(REFUSED, id),
            None => json!({"task": n, "item": item, "verdict": "held", "why": NO_WORDS}),
        };
        clear &= verdict["verdict"] == "allowed";
        record(tx, goal, n, item, verdict).await?;
    }
    Ok(clear)
}

/// Writes the verdict unless it is the one already standing for this task and item.
async fn record(
    tx: &Transaction<'_>,
    goal: GoalId,
    n: i32,
    item: &str,
    verdict: Value,
) -> Result<(), StoreError> {
    let last: Option<Value> = tx
        .query_opt(LAST, &[&goal.0, &n, &item])
        .await?
        .map(|r| r.get(0));
    if last.as_ref() == Some(&verdict) {
        return Ok(());
    }
    let data = json!({"secret_grounds": verdict});
    let row = crate::tools::decision(Content::Data(&data), Origin::Agent, None, None, None);
    goals::decision_add(tx, goal, row).await
}

/// What a message of the person says of an item it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Use,
    Refuse,
}

/// Stands for each mention of the item, so no word of its title is read as a word of the message.
const MARK: char = '\u{1}';
/// Words that start a clause of their own, so `use mail but not bank` refuses only `bank`.
const BEFORE: &[&str] = &[
    " but ",
    " however",
    " instead of ",
    " except ",
    " rather than ",
];
/// Korean words that end a clause and refuse what comes before them (`bank 말고`, `bank 빼고`), or join two clauses.
const AFTER: &[&str] = &[
    "말고",
    "빼고",
    "대신",
    "제외하고",
    "하지만",
    "그런데",
    "근데",
];
const ENDS: [char; 8] = ['.', '!', '?', ';', ',', '\n', '。', '，'];
const NOT_WORDS: &[&str] = &[
    "not",
    "no",
    "never",
    "nor",
    "neither",
    "don't",
    "dont",
    "doesn't",
    "didn't",
    "won't",
    "wont",
    "can't",
    "cant",
    "cannot",
    "shouldn't",
    "mustn't",
    "isn't",
    "aren't",
    "stop",
    "avoid",
    "without",
    "except",
    "instead",
    "rather",
    "forbid",
    "forbidden",
    "refuse",
];
const NOT_KO: &[&str] = &[
    "지 마", "지마", "지 말", "지말", "금지", "대신", "안 돼", "안돼", "안 되", "안되", "말고",
    "빼", "제외", "않", "못 ", "못쓰", "못하", "그만", "멈춰", "안 써", "안 쓰", "안 열",
];

/// Whether `text` names `item` and, if it does, whether a clause that names it says not to use it. A mention counts
/// only as a word of its own: the characters next to it are not ASCII letters or digits, `_` or `-`, so `email`,
/// `mailchimp` and `mail-2` do not name `mail`, while `mail을` and `"mail"` do. Case is ignored. A message that both
/// allows and refuses the item refuses it, and so does a clause that reads as a refusal only by chance (`no need to`):
/// a held task costs one question to the person, a wrong use costs a secret.
fn named(text: &str, item: &str) -> Option<Said> {
    let text = text.to_lowercase().replace('\u{2019}', "'");
    let item = item.to_lowercase();
    let word =
        |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let (mut marked, mut last, mut found) = (String::new(), 0, false);
    for (at, _) in text.match_indices(&item) {
        let end = at + item.len();
        if !word(text[..at].chars().next_back()) && !word(text[end..].chars().next()) {
            marked.push_str(&text[last..at]);
            marked.push(MARK);
            (last, found) = (end, true);
        }
    }
    if !found {
        return None;
    }
    marked.push_str(&text[last..]);
    for w in BEFORE {
        marked = marked.replace(w, &format!("\n{w}"));
    }
    for w in AFTER {
        marked = marked.replace(w, &format!("{w}\n"));
    }
    let refuses = |clause: &str| {
        let mut words = clause.split(|c: char| !(c.is_alphanumeric() || c == '\''));
        words.any(|w| NOT_WORDS.contains(&w)) || NOT_KO.iter().any(|k| clause.contains(k))
    };
    let mut clauses = marked.split(ENDS).filter(|c| c.contains(MARK));
    Some(if clauses.any(refuses) {
        Said::Refuse
    } else {
        Said::Use
    })
}

#[cfg(test)]
mod tests {
    use super::{Said, named};

    #[test]
    fn the_item_inside_another_word_is_not_named() {
        for text in [
            "Check my email.",
            "Forward it to gmail",
            "Play the voicemail",
            "Sync the mailchimp list",
            "Restore mail_backup",
            "Open mail-2 now",
            "Use bigmail2 instead",
        ] {
            assert_eq!(named(text, "mail"), None, "{text}");
        }
        assert_eq!(
            named("Use the vendor-portal-old login", "vendor-portal"),
            None
        );
    }

    #[test]
    fn the_item_as_its_own_word_is_named_in_any_case_and_before_korean_particles() {
        for (text, item) in [
            ("Sign in with mail.", "mail"),
            ("Use MAIL for this", "mail"),
            ("Sign in with \"mail\", then report.", "mail"),
            ("mail을 써", "mail"),
            ("mail로 로그인해", "mail"),
            ("메일은 mail에서 확인해", "mail"),
            ("vendor-portal에서 받아", "vendor-portal"),
            (
                "Log in to (vendor-portal) and download the bill",
                "vendor-portal",
            ),
        ] {
            assert_eq!(named(text, item), Some(Said::Use), "{text}");
        }
    }

    #[test]
    fn words_that_say_not_to_use_the_item_refuse_it() {
        for text in [
            "Don't use mail.",
            "Don\u{2019}t use mail.",
            "Do not touch mail",
            "Never read mail for this goal",
            "You can't access mail",
            "Stop using mail",
            "Sign in without mail",
            "Avoid mail",
            "Not mail, please",
            "mail 쓰지 마",
            "mail 쓰지마",
            "mail은 사용하지 말아줘",
            "mail 사용 금지",
            "mail은 안 돼",
            "mail 열지 마",
            "mail 읽지 마세요",
            "mail은 빼고 진행해",
            "mail은 제외해",
            "mail 말고 다른 걸로 해",
            "Use mail. Actually, don't use mail.",
        ] {
            assert_eq!(named(text, "mail"), Some(Said::Refuse), "{text}");
        }
    }

    #[test]
    fn a_refusal_of_another_item_in_the_same_sentence_leaves_this_one_allowed() {
        for (text, refused, allowed) in [
            ("Don't use bank, use mail", "bank", "mail"),
            ("Use mail but not bank", "bank", "mail"),
            ("Use mail instead of bank", "bank", "mail"),
            ("bank 말고 mail 써", "bank", "mail"),
            ("bank 빼고 mail로 해", "bank", "mail"),
            ("bank는 쓰지 마. mail은 써도 돼", "bank", "mail"),
        ] {
            assert_eq!(named(text, refused), Some(Said::Refuse), "{text}");
            assert_eq!(named(text, allowed), Some(Said::Use), "{text}");
        }
    }
}
