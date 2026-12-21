//! Old long tool results, shortened all at once and only once the provider's cache has gone cold (lina#632).
//!
//! While the cached start of a conversation is alive, every request begins with the bytes of the one before, so an
//! earlier result goes out as it went the first time. Once more than the cache life of the conversation's provider has
//! passed since its last model request, the next turn writes the whole start again anyway: the lines it opens on then
//! carry every long result as its head, its tail and the `msg:` ref of the message row that keeps the whole text.

use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::services::Services;
use crate::store::StoreError;
use crate::talk::Turn;
use crate::talk::lines;

/// A result of more characters than this goes out shortened.
const LONG: usize = 3_000;
const HEAD: usize = 1_500;
const TAIL: usize = 1_000;

/// When the conversation's last request of its own session ended (`turn` rows only: a subagent's, a summary's or a
/// refiner's request carries another prefix), the running turn's earlier tries included; and whether a turn may have
/// sent one with no row after it: one still open, one that ended without completing (a crash or a restart ends a
/// request unreported), or one that completed with no row. Such a turn holds the cut back until a later request is
/// recorded. A request's end, not its start, so a slow answer counts from when it was last read.
///
/// A row's write can fail while its turn goes on, so a turn's last row need not be its last request. Another turn's
/// end bounds every request it sent: a turn completes only after its engine has stopped and drained, so the later of
/// the last row and the last end is the time the life runs from. With no row at all nothing is proven.
const LAST_REQUEST: &str = "WITH own AS (SELECT turn_id, state, ended_at FROM talk.turns WHERE conversation_id = $1),
    calls AS (SELECT c.turn_id, c.started_at + c.duration_ms * interval '1 millisecond' AS done
              FROM public.model_calls AS c WHERE c.purpose = 'turn' AND c.turn_id IN (SELECT turn_id FROM own)),
    last AS (SELECT (SELECT max(done) FROM calls) AS call_at,
                    (SELECT max(ended_at) FROM own WHERE turn_id <> $2) AS ended_at)
    SELECT CASE WHEN last.call_at IS NOT NULL THEN GREATEST(last.call_at, last.ended_at) END, now(),
        EXISTS (SELECT FROM own WHERE own.turn_id <> $2
                AND (own.ended_at IS NULL AND own.state <> 'queued'
                     OR own.ended_at > last.call_at
                        AND (own.state <> 'complete'
                             OR NOT EXISTS (SELECT FROM calls WHERE calls.turn_id = own.turn_id))))
    FROM last";
const LOCK: &str = "SELECT FROM talk.conversations WHERE conversation_id = $1 FOR UPDATE";
/// The message row that keeps a result's whole text: the one row of the conversation the agent reads with the same call
/// and the same text, not forgotten. Two such rows, or a forgotten one, name no row, so the line stays whole.
const KEPT: &str =
    "SELECT (SELECT CASE WHEN count(*) = 1 AND bool_and(m.forgotten_at IS NULL) THEN min(m.uid) END
        FROM talk.messages AS m
        WHERE m.conversation_id = $1 AND m.role = 'tool' AND m.tool_call_id = t.call
            AND m.content_sha256 = encode(sha256(convert_to(t.text, 'UTF8')), 'hex'))
    FROM unnest($2::text[], $3::text[]) WITH ORDINALITY AS t(call, text, n) ORDER BY t.n";

/// What the record says of the conversation's last model request.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Last {
    /// When it ended, with every request after it recorded.
    Ended(SystemTime),
    /// No record, or a request after the last record may have gone unrecorded.
    Unknown,
}

/// Whether the cached start is gone: the provider's cache life is known, and more of it has passed since the end of
/// the last model request the record proves.
pub(crate) fn cold(last: Last, now: SystemTime, life: Option<Duration>) -> bool {
    match (last, life) {
        (Last::Ended(at), Some(life)) => now.duration_since(at).is_ok_and(|idle| idle > life),
        _ => false,
    }
}

/// `text` as its head and tail around a note naming the whole of it by `msg:<uid>`; `None` when it is not long. A
/// shortened text is not long, so a result is shortened once.
pub(crate) fn shorten(text: &str, uid: &str) -> Option<String> {
    let chars = text.chars().count();
    if chars <= LONG {
        return None;
    }
    let at = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    Some(format!(
        "{}\n[{} characters of this result are left out here. `open` with ref msg:{uid} reads all of it.]\n{}",
        &text[..at(HEAD)],
        chars - HEAD - TAIL,
        &text[at(chars - TAIL)..]
    ))
}

/// A long tool result of the stored lines: where it is, its line, its call and its text as its message row keeps it.
struct Long {
    at: usize,
    entry: Value,
    call: String,
    text: String,
}

fn long(at: usize, line: &str, limit: usize) -> Option<Long> {
    let entry: Value = serde_json::from_str(line).ok()?;
    let message = &entry["message"];
    if entry["type"] != "message" || message["role"] != "toolResult" {
        return None;
    }
    let call = message["toolCallId"].as_str()?.to_owned();
    let text: Vec<&str> = message["content"]
        .as_array()?
        .iter()
        .filter(|p| p["type"] == "text")
        .filter_map(|p| p["text"].as_str())
        .collect();
    // As `lines::derive` keeps it in the message row.
    let text = text.join("\n").replace('\0', "");
    (text.chars().count() > limit).then_some(Long {
        at,
        entry,
        call,
        text,
    })
}

/// Shortens every long tool result of the stored lines in one rewrite, when the conversation's cache is cold. A result
/// whose whole text no message row of the conversation keeps stays whole.
pub(super) async fn trim(services: &Services, turn: &Turn, model: &str) -> Result<(), StoreError> {
    let Some(life) = services.model.cache_life(model) else {
        return Ok(());
    };
    let session = turn.session();
    turn.scoped(&services.store, async |tx| {
        tx.execute(LOCK, &[&turn.conversation]).await?;
        let row = tx
            .query_one(LAST_REQUEST, &[&turn.conversation, &turn.id])
            .await?;
        let last = match (row.get::<_, Option<SystemTime>>(0), row.get::<_, bool>(2)) {
            (Some(at), false) => Last::Ended(at),
            _ => Last::Unknown,
        };
        if !cold(last, row.get(1), Some(life)) {
            return Ok(());
        }
        let mut stored = lines::read(tx, &session).await?;
        if reduce(tx, turn, &mut stored, LONG, shorten).await? {
            lines::replace(tx, &session, &stored).await?;
        }
        Ok(())
    })
    .await
}

/// Keep call/result pairs and the original rows. A goal may need space even after many small pages.
pub(super) async fn goal(
    services: &Services,
    turn: &Turn,
    stored: &mut [String],
) -> Result<bool, StoreError> {
    turn.scoped(&services.store, async |tx| {
        reduce(tx, turn, stored, 384, |text, uid| {
            let head: String = text.chars().take(128).collect();
            let tail = &text[text.char_indices().rev().nth(95)?.0..];
            Some(format!(
                "{head}\n[open msg:{uid} for the full result]\n{tail}"
            ))
        })
        .await
    })
    .await
}

async fn reduce(
    tx: &crate::store::Transaction<'_>,
    turn: &Turn,
    stored: &mut [String],
    limit: usize,
    cut: impl Fn(&str, &str) -> Option<String>,
) -> Result<bool, StoreError> {
    let found: Vec<Long> = stored
        .iter()
        .enumerate()
        .filter_map(|(at, line)| long(at, line, limit))
        .collect();
    if found.is_empty() {
        return Ok(false);
    }
    let calls: Vec<&str> = found.iter().map(|l| l.call.as_str()).collect();
    let texts: Vec<&str> = found.iter().map(|l| l.text.as_str()).collect();
    let conversation = turn.conversation.to_string();
    let uids = tx.query(KEPT, &[&conversation, &calls, &texts]).await?;
    let mut changed = false;
    for (mut l, row) in found.into_iter().zip(uids) {
        let Some(uid) = row.get::<_, Option<String>>(0) else {
            continue;
        };
        let Some(short) = cut(&l.text, &uid) else {
            continue;
        };
        let content = &mut l.entry["message"]["content"];
        let others: Vec<Value> = content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["type"] != "text")
            .cloned()
            .collect();
        *content = std::iter::once(json!({"type": "text", "text": short}))
            .chain(others)
            .collect();
        let line = l.entry.to_string();
        if line.len() < stored[l.at].len() {
            stored[l.at] = line;
            changed = true;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIFE: Duration = Duration::from_secs(3_600);

    #[test]
    fn the_cache_goes_cold_only_past_a_known_life_after_a_proven_last_request() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let ms = Duration::from_millis(1);
        for (idle, life, expected) in [
            (LIFE - ms, Some(LIFE), false),
            (LIFE, Some(LIFE), false),
            (LIFE + ms, Some(LIFE), true),
            (LIFE * 24 * 30, None, false),
        ] {
            assert_eq!(
                cold(Last::Ended(now - idle), now, life),
                expected,
                "{idle:?} {life:?}"
            );
        }
        assert!(!cold(Last::Unknown, now, Some(LIFE)));
        assert!(
            !cold(Last::Ended(now + LIFE * 2), now, Some(LIFE)),
            "a record ahead of the clock"
        );
    }

    #[test]
    fn a_long_result_keeps_its_head_and_tail_and_names_the_whole() {
        let text: String = (0..4_000)
            .map(|n| char::from_u32(0xAC00 + n).unwrap())
            .collect();
        let short = shorten(&text, "agent:a:c:x:0").unwrap();
        let chars: Vec<char> = text.chars().collect();
        let head: String = chars[..HEAD].iter().collect();
        let tail: String = chars[chars.len() - TAIL..].iter().collect();
        assert_eq!(
            short,
            format!(
                "{head}\n[1500 characters of this result are left out here. `open` with ref msg:agent:a:c:x:0 reads all of it.]\n{tail}"
            )
        );
        assert!(shorten(&short, "agent:a:c:x:0").is_none());
        let at_most: String = chars[..LONG].iter().collect();
        assert!(shorten(&at_most, "u").is_none());
    }
}
