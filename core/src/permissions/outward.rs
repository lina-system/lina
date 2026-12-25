//! What Permissions says of a run's outward act (lina#572). An act on the approval floor runs only after the person
//! approves it on its own card, and each approval lets it run once, under the claim and the act key it was asked for.
//! A brief, a summary, an answer to another question and a kind off the list never stand for that approval. The card
//! itself is a to-do of the goal, which Goals opens and closes (crate::goals::outward_begin).

use serde_json::{Value, json};
use uuid::Uuid;

use crate::permissions::ask::grant;
use crate::permissions::ask::todo::content_version;
use crate::permissions::policy::AllowRule;
use crate::permissions::{decision, floor, redact};
use crate::store::{AgentId, StoreError, Transaction};

/// An outward act a run may ask about: one of [`KINDS`], so a kind off the list cannot be named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    code: &'static str,
    does: &'static str,
}

/// Every kind is a code of the approval floor (crate::permissions::floor::FLOOR), which classifies it.
pub const KINDS: &[Kind] = &[
    Kind {
        code: "mail_send",
        does: "send a mail",
    },
    Kind {
        code: "message_send",
        does: "send a message",
    },
    Kind {
        code: "post_publish",
        does: "publish a post",
    },
    Kind {
        code: "comment_post",
        does: "post a comment",
    },
    Kind {
        code: "order_place",
        does: "place an order",
    },
    Kind {
        code: "payment",
        does: "make a payment",
    },
    Kind {
        code: "git_force_push",
        does: "force-push a branch",
    },
    Kind {
        code: "git_remote_delete",
        does: "delete a remote branch",
    },
    Kind {
        code: "repo_delete",
        does: "delete a repository",
    },
    Kind {
        code: "delete_for_good",
        does: "delete something for good",
    },
];

impl Kind {
    pub fn parse(code: &str) -> Option<Kind> {
        KINDS.iter().copied().find(|k| k.code == code)
    }

    pub fn as_str(self) -> &'static str {
        self.code
    }

    pub fn code(self) -> floor::Code {
        floor::Code::listed(self.code)
    }
}

/// The card of one act under one claim: what it asks, the draft it shows, and what the person's approval is held to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub kind: Kind,
    /// The to-do's once key: the run, the claim and the act key, so an approval holds for nothing else.
    pub once: String,
    pub what: String,
    /// The act's content as it will go out, with every secret it holds masked.
    pub draft: Value,
    /// The draft's digest, which the approval and the open card are held to.
    pub digest: String,
}

/// What a refused run's cause says, in the goal session's next digest.
pub const REFUSED: &str = "refused by the person on its card";
pub const WHY: &str = "The run waits for this answer before it acts.";
/// What the card of a new attempt says when the person asked for it while the earlier attempt's outcome was unknown.
pub const MAY_BE_TWICE: &str = "An earlier attempt of this act may have gone out: nobody knows how it ended, and the \
    person asked to do it again. If it did go out, approving this sends it a second time.";
/// What a card says when something its work had read was withdrawn. It never says what was withdrawn or by whom.
pub const WITHDRAWN: &str =
    "Something this work had read was withdrawn. Check that this should still go out.";
const PREFIX: &str = "outward:";

/// The to-do key of the card that asks about the act `key` of `run` under `claim`.
pub fn once_key(run: Uuid, claim: Uuid, key: &str) -> String {
    format!("{PREFIX}{run}:{claim}:{key}")
}

impl Card {
    /// `key` is the act's key as the record of outward acts makes it from the whole content (lina#165), so a content
    /// that changes or loses a field is another act with another card. The words name the task by its number and the
    /// kind alone: a title or a summary is text the run or the session wrote.
    pub fn new(run: Uuid, claim: Uuid, n: i32, kind: Kind, key: &str, content: &Value) -> Card {
        let draft = draft(content);
        Card {
            kind,
            once: once_key(run, claim, key),
            what: format!("Task {n} asks to {}.", kind.does),
            digest: content_version(kind.code, &draft),
            draft,
        }
    }

    /// The draft as the card's detail shows it, one `name: value` line for each field.
    pub fn material(&self) -> String {
        let lines = shown(&self.draft).into_iter();
        lines
            .map(|(name, value)| format!("{name}: {value}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What the card carries for the person: the act's kind and the draft it would send.
    pub fn approval(&self, run: Uuid, n: i32) -> Value {
        let data = json!({"run": run, "task": n, "draft": self.draft, "digest": self.digest});
        let code = self.kind.code;
        json!({"action": code, "target": code, "revision": self.digest, "code": code, "data": data})
    }

    /// Spends the person's approval of this card, once. `Some(floor)` when it was there: whether the act is on the
    /// approval floor, apart from who answered. The act then has an `allowed` row that names the grant it spent.
    pub async fn spend(
        &self,
        tx: &Transaction<'_>,
        agent: &AgentId,
        conversation: Uuid,
    ) -> Result<Option<bool>, StoreError> {
        let summary = granted(&self.what, &self.digest);
        if !grant::take(tx, conversation, &self.once, &summary, None).await? {
            return Ok(None);
        }
        decision::allowed(
            tx,
            agent,
            Some(conversation),
            &self.what,
            AllowRule::ApprovalGrant,
            json!({"action": self.kind.code, "grant_key": self.once, "revision": self.digest}),
            None,
        )
        .await?;
        Ok(Some(floor::ground(self.kind.code).is_some()))
    }
}

/// How many withdrawn grounds the card of `approval` was written with: none unless [`with_withdrawn`] says so.
pub fn withdrawn_on(approval: &Value) -> i64 {
    approval
        .pointer("/data/withdrawn")
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// `approval` as a card written with `count` withdrawn grounds carries it. Its revision changes too, so an answer that
/// names the revision of the card as it was before finds another one.
pub fn with_withdrawn(mut approval: Value, count: i64) -> Value {
    let code = approval["code"].as_str().unwrap_or_default();
    let revision = content_version(code, &json!([approval["revision"], count]));
    approval["revision"] = json!(revision);
    approval["data"]["withdrawn"] = json!(count);
    approval
}

/// The act's content with each string masked as a stored record is, keys included, so the card shows no secret the
/// run would send. A content that masking leaves as no JSON is shown as its masked text.
pub fn draft(content: &Value) -> Value {
    redact::stored_json(content)
}

/// The fields of a draft the person reads, in its order: each text or number by its name, with the name of a nested
/// field joined by `.` (`body.subject`). A list of texts reads as one line; any other list names each element by its
/// place (`items[0].quantity`), so an order shows every line of it. The draft is already masked.
pub fn shown(draft: &Value) -> Vec<(String, String)> {
    fn walk(at: &str, value: &Value, out: &mut Vec<(String, String)>) {
        match value {
            Value::String(text) if !text.is_empty() => out.push((at.to_owned(), text.clone())),
            Value::Number(n) => out.push((at.to_owned(), n.to_string())),
            Value::Bool(b) => out.push((at.to_owned(), b.to_string())),
            Value::Array(items) => {
                let texts: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
                match texts {
                    Some(texts) if texts.iter().any(|t| !t.is_empty()) => {
                        out.push((at.to_owned(), texts.join(", ")));
                    }
                    Some(_) => {}
                    None => {
                        for (i, item) in items.iter().enumerate() {
                            walk(&format!("{at}[{i}]"), item, out);
                        }
                    }
                }
            }
            Value::Object(map) => {
                for (key, v) in map {
                    let name = if at.is_empty() {
                        key.clone()
                    } else {
                        format!("{at}.{key}")
                    };
                    walk(&name, v, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk("", draft, &mut out);
    out
}

/// What a grant holds the approval to: the card's words and the draft it showed, by digest, so a changed draft finds
/// no grant.
fn granted(what: &str, digest: &str) -> String {
    format!("{what} {digest}")
}

/// The person approved an act's card: the act may run once under the claim the card was asked for. `what` and `digest`
/// are the closed card's.
pub async fn approve(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    once: &str,
    what: &str,
    digest: &str,
) -> Result<(), StoreError> {
    grant::grant(tx, agent, conversation, once, &granted(what, digest), None).await
}

/// The run and the claim an act's card was asked under, from its once key; `None` for any other to-do.
pub fn asked_under(once_key: &str) -> Option<(Uuid, Uuid)> {
    let mut parts = once_key.strip_prefix(PREFIX)?.split(':');
    let run = parts.next()?.parse().ok()?;
    let claim = parts.next()?.parse().ok()?;
    Some((run, claim))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_draft_shows_no_secret_the_act_would_send() {
        let content = json!({"to": "a@example.com", "body": {"text": "Hi", "password": "hunter2"},
            "auth": {"accessToken": "abc123xyz"}});
        let shown = draft(&content).to_string();
        assert!(
            !shown.contains("hunter2") && !shown.contains("abc123xyz"),
            "{shown}"
        );
        assert!(
            shown.contains("a@example.com") && shown.contains("Hi"),
            "{shown}"
        );
    }

    #[test]
    fn a_card_is_held_to_its_run_claim_and_whole_content() {
        let (run, claim, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let kind = Kind::parse("mail_send").unwrap();
        let a = Card::new(run, claim, 1, kind, "k1", &json!({"to": "a@example.com"}));
        assert_eq!(asked_under(&a.once), Some((run, claim)));
        assert_ne!(
            a.once,
            Card::new(run, other, 1, kind, "k1", &json!({"to": "a@example.com"})).once
        );
        assert_ne!(
            a.once,
            Card::new(run, claim, 1, kind, "k2", &json!({"to": "a@example.com"})).once
        );
        assert_ne!(
            a.digest,
            Card::new(run, claim, 1, kind, "k1", &json!({"to": "b@example.com"})).digest
        );
        assert_eq!(
            asked_under("act:00000000-0000-0000-0000-000000000000"),
            None
        );
    }

    #[test]
    fn every_kind_is_on_the_floor_and_a_kind_off_the_list_is_none() {
        for kind in KINDS {
            assert!(floor::ground(kind.code).is_some(), "{}", kind.code);
            assert_eq!(Kind::parse(kind.code), Some(*kind));
        }
        for code in ["push", "pull_request", "MAIL_SEND", "", "chmod_world"] {
            assert_eq!(Kind::parse(code), None, "{code}");
        }
    }
}
