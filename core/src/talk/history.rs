//! What the history of a conversation shows: its stored messages in the order they were said, the questions its calls
//! put to the person, and the messages of its running turn that those do not show yet.

pub(crate) mod search;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::CONVERSATION;
use super::attempts;
use super::run::tool_call;
use crate::goals;
use crate::model::Call;
use crate::permissions::decision;
use crate::permissions::words::{self, Words};
use crate::services::Services;
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::frames::Found;
use crate::talk::point::{Pointer, PointerKind};
use crate::talk::references::Kind;
use crate::tools::Tools;

/// The history's rows of the conversation `$2`, whose rows the core writes with `session_id` = the conversation: the
/// user rows but the core's notes and digests, what complete and interrupted turns said with text, and every row of no
/// turn, which is a message that points. A turn's row sorts by its turn's `seq`, and so does the message a call of a
/// turn put in the chat (a question's card, a report, a view), by the turn it names (`native.asked_in`): the engine's
/// answer that carries the call is stored after it. Any other row of no turn sorts after the reply stored last before it: turns of a conversation run
/// one at a time and their replies are stored while they run, so replies are in `seq` order by `message_id`, while the
/// owner's message of a waiting turn is stored early and does not count. A turn's notes, its skills note
/// (crate::skills::note), its note of sorting corrections (crate::talk::kinds::note) and what the core's former hooks
/// told the model (a `hook` row), are for the model only and stay out, as does the material that opens the turn of a
/// goal's end (crate::goals::end) and the opener of the turn that follows messages no reply has followed
/// (crate::talk::awaiting).
/// The messages the history shows, and each question a call put to the person (`talk.tool_calls`), after the message that
/// carries its call: its words and options, and its answer, `open` while its turn runs and `unanswered` once the turn
/// ended without one. Only the person answers a question, in the app or in words on the talk route. The owner's message
/// carries the state of its turn, of a failed one its cause and when its usage limit resets, and the one of a to-do's
/// answer turn the item it answers.
macro_rules! visible_message {
    ($m:expr) => {
        concat!(
            "(",
            $m,
            ".native ?| array['skills', 'machines', 'hook', 'ended', 'kinds', 'awaiting']) IS NOT TRUE ",
            "AND NOT (coalesce(",
            $m,
            ".native ? 'pasted', false) AND NOT coalesce(",
            $m,
            ".native ? 'forwarded', false))"
        )
    };
}
macro_rules! shown_turn_message {
    ($m:expr, $t:expr) => {
        concat!(
            "(",
            $m,
            ".speaker = 'owner' OR talk.routine_hidden(",
            $t,
            ".turn_id, ",
            $t,
            ".state) IS NOT TRUE) ",
            "AND ",
            visible_message!($m),
            " AND ((",
            $m,
            ".role = 'user' AND NOT coalesce(",
            $m,
            ".native ? 'note', false)) ",
            "OR (",
            $m,
            ".role = 'assistant' AND ",
            $m,
            ".content <> '' ",
            "AND (CASE WHEN coalesce(",
            $m,
            ".native ? 'reset_stopped', false) THEN 'interrupted' ",
            "WHEN ",
            $m,
            ".native ? 'reset_turn' THEN coalesce((SELECT r.state FROM talk.turns r WHERE r.turn_id = (",
            $m,
            ".native ->> 'reset_turn')::uuid), ",
            $t,
            ".state) ",
            "ELSE ",
            $t,
            ".state END) IN ('complete', 'interrupted')))"
        )
    };
}

/// Bounded tail of [`HISTORY`] for goal digests (lina#1623): preserves exact `(place, message_id, asked_at NULLS FIRST)`
/// ordering and visibility while walking `talk.turns` backward and transferring only `(role, content)` for the last `$3` rows.
/// Unbound rows (`turn_id IS NULL`) keep their exact `place` monotonicity: at most the latest `$3` can ever enter the tail.
const RECENT_HISTORY: &str = concat!(
    "WITH RECURSIVE turn_walk(seq, turn_id, state, found) AS (
        (
            SELECT t.seq, t.turn_id, t.state, (
                SELECT count(*)
                FROM talk.messages m
                WHERE m.turn_id = t.turn_id
                    AND m.agent_id = $1 AND m.session_id = $2::text
                    AND ", shown_turn_message!("m", "t"), "
            )
            FROM talk.turns t
            WHERE t.agent_id = $1 AND t.conversation_id = $2::uuid
            ORDER BY t.seq DESC
            LIMIT 1
        )
        UNION ALL
        SELECT next_t.seq, next_t.turn_id, next_t.state, walk.found + next_t.cnt
        FROM turn_walk walk
        CROSS JOIN LATERAL (
            SELECT t.seq, t.turn_id, t.state, (
                SELECT count(*)
                FROM talk.messages m
                WHERE m.turn_id = t.turn_id
                    AND m.agent_id = $1 AND m.session_id = $2::text
                    AND ", shown_turn_message!("m", "t"), "
            ) AS cnt
            FROM talk.turns t
            WHERE t.agent_id = $1 AND t.conversation_id = $2::uuid AND t.seq < walk.seq
            ORDER BY t.seq DESC
            LIMIT 1
        ) next_t
        WHERE walk.found < $3
    ),
    turn_bound AS (
        SELECT coalesce(max(found), 0) >= $3 AS enough, min(seq) AS min_seq
        FROM turn_walk
    ),
    turn_msgs AS (
        -- OFFSET 0 keeps the planner probing messages_turn per walked turn instead of hash-joining all session rows.
        SELECT t.seq AS place, m.message_id, NULL::timestamptz AS asked_at, m.role, m.content
        FROM turn_walk t
        CROSS JOIN LATERAL (
            SELECT m.message_id, m.role, m.content
            FROM talk.messages m
            WHERE m.turn_id = t.turn_id
                AND m.agent_id = $1 AND m.session_id = $2::text
                AND ", shown_turn_message!("m", "t"), "
            OFFSET 0
        ) m
    ),
    question_rows AS (
        SELECT t.seq AS place, carrier.message_id, c.asked_at,
            c.question ->> 'kind' AS role, c.question ->> 'what' AS content
        FROM talk.tool_calls AS c
        JOIN talk.turns AS t ON t.turn_id = c.turn_id
        CROSS JOIN turn_bound b
        CROSS JOIN LATERAL (
            SELECT m.message_id
            FROM talk.messages m
            WHERE m.turn_id = c.turn_id AND m.role = 'assistant'
                AND m.tool_calls @> jsonb_build_array(jsonb_build_object('id', c.call_id))
            ORDER BY m.message_id
            LIMIT 1
        ) AS carrier
        WHERE c.agent_id = $1 AND c.conversation_id = $2::uuid AND c.question IS NOT NULL
            AND (NOT b.enough OR t.seq >= b.min_seq)
        ORDER BY t.seq DESC, carrier.message_id DESC, c.asked_at DESC NULLS LAST
        LIMIT $3
    ),
    unbound_base AS (
        SELECT m.message_id, m.role, m.content,
            CASE WHEN m.native ? 'asked_in' THEN (
                SELECT a.seq FROM talk.turns a WHERE a.turn_id = (m.native ->> 'asked_in')::uuid
            ) END AS asked_seq
        FROM talk.messages m
        WHERE m.agent_id = $1 AND m.session_id = $2::text
            AND m.turn_id IS NULL
            AND ", visible_message!("m"), "
    ),
    asked_in_rows AS (
        SELECT asked_seq AS place, message_id, NULL::timestamptz AS asked_at, role, content
        FROM unbound_base
        WHERE asked_seq IS NOT NULL
        ORDER BY asked_seq DESC, message_id DESC
        LIMIT $3
    ),
    plain_unbound_top AS (
        SELECT message_id, role, content
        FROM unbound_base
        WHERE asked_seq IS NULL
        ORDER BY message_id DESC
        LIMIT $3
    ),
    plain_unbound_rows AS (
        SELECT CASE WHEN b.enough THEN p.seq ELSE coalesce(p.seq, 0) END AS place,
            u.message_id, NULL::timestamptz AS asked_at, u.role, u.content
        FROM plain_unbound_top u
        CROSS JOIN turn_bound b
        LEFT JOIN LATERAL (
            SELECT t2.seq
            FROM talk.turns t2
            WHERE t2.agent_id = $1 AND t2.conversation_id = $2::uuid
                AND (NOT b.enough OR t2.seq >= b.min_seq)
                AND EXISTS (
                    SELECT 1
                    FROM talk.messages m2
                    WHERE m2.turn_id = t2.turn_id
                        AND m2.agent_id = $1 AND m2.session_id = $2::text
                        AND m2.message_id <= u.message_id
                        AND m2.role <> 'user'
                        AND (m2.speaker = 'owner' OR talk.routine_hidden(t2.turn_id, t2.state) IS NOT TRUE)
                        AND ", visible_message!("m2"), "
                )
            ORDER BY t2.seq DESC
            LIMIT 1
        ) p ON true
        WHERE NOT b.enough OR p.seq IS NOT NULL
    ),
    recent AS (
        SELECT place, message_id, asked_at, role, content
        FROM (
            SELECT * FROM turn_msgs
            UNION ALL
            SELECT * FROM question_rows
            UNION ALL
            SELECT * FROM asked_in_rows
            UNION ALL
            SELECT * FROM plain_unbound_rows
        ) AS candidates
        ORDER BY place DESC, message_id DESC, asked_at DESC NULLS LAST
        LIMIT $3
    )
    SELECT role, content, place, message_id
    FROM recent
    ORDER BY place, message_id, asked_at NULLS FIRST"
);
/// What the person sent from the chat to one of this agent's goals (lina#793): their own row in the goal's conversation,
/// read in the columns of [`HISTORY`] with no turn of the chat behind it. Nothing is copied into the chat.
const GOAL_LINES: &str = "SELECT m.message_id, NULL::uuid AS turn_id, m.uid, m.role, m.content,
        extract(epoch FROM m.ts)::float8 AS ts, m.native -> 'ref' AS pointer, NULL::jsonb AS question,
        NULL::text AS state, NULL::text AS target, NULL::text AS code, NULL::jsonb AS data, NULL::text AS answers,
        NULL::text AS cause, NULL::bigint AS resets_at, NULL::jsonb AS forwarded, m.native -> 'input' AS input,
        NULL::text AS kind_label, false AS awaiting_reset,
        m.native ->> 'reply_to' AS reply_to, NULL::text AS retry_of, false AS edit_held,
        NULL::bigint AS edit_version, (m.forgotten_at IS NOT NULL) AS forgotten, NULL::text AS steered_into,
        NULL::uuid AS reply_turn
    FROM talk.messages AS m JOIN talk.conversations AS c ON c.conversation_id::text = m.session_id
    WHERE m.agent_id = $1 AND c.agent_id = $1 AND c.kind = 'goal' AND m.role = 'user' AND m.speaker = 'owner'
        AND m.native -> 'ref' ->> 'kind' = 'item'
    ORDER BY m.message_id";
const HISTORY: &str = "SELECT message_id, turn_id, uid, role, content, ts, pointer, question, state, target, code, data, answers,
        cause, resets_at, forwarded, input, kind_label, awaiting_reset, reply_to, retry_of, edit_held, edit_version, forgotten,
        place, steered_into, reply_turn
    FROM (
        SELECT place, message_id, turn_id, NULL::timestamptz AS asked_at, uid, role, content, ts, pointer, NULL::jsonb AS question,
            CASE WHEN role = 'user' THEN state END AS state, NULL::text AS target, NULL::text AS code,
            NULL::jsonb AS data, answers,
            CASE WHEN role = 'user' THEN cause END AS cause, CASE WHEN role = 'user' THEN resets_at END AS resets_at,
            forwarded, input, kind_label, awaiting_reset, reply_to, retry_of, edit_held, edit_version, forgotten,
            CASE WHEN role = 'user' AND speaker = 'owner' AND NOT note THEN nullif(opener, uid) END AS steered_into,
            reply_turn
        FROM (
            SELECT messages.message_id, messages.uid, messages.role, messages.content, messages.turn_id,
                CASE WHEN messages.native ? 'reset_stopped' THEN 'interrupted' ELSE coalesce(reply.state, turns.state) END AS state,
                CASE WHEN messages.native ? 'reset_stopped' THEN NULL WHEN reply.turn_id IS NULL THEN turns.cause ELSE reply.cause END AS cause,
                floor(extract(epoch FROM CASE WHEN messages.native ? 'reset_stopped' THEN NULL
                    WHEN reply.turn_id IS NULL THEN turns.resets_at ELSE reply.resets_at END))::bigint AS resets_at,
                coalesce(messages.native ? 'await_reset' AND NOT messages.native ?| array['carried','reset_turn'], false) AS awaiting_reset,
                extract(epoch FROM messages.ts)::float8 AS ts, messages.native -> 'ref' AS pointer,
                messages.native ->> 'answers' AS answers, messages.native -> 'forwarded' AS forwarded,
                messages.native -> 'input' AS input, messages.native ->> 'kind_label' AS kind_label,
                coalesce(messages.native ? 'note', false) AS note,
                messages.native ->> 'reply_to' AS reply_to,
                retried.uid AS retry_of,
                (messages.role = 'user' AND messages.speaker = 'owner' AND qe.edit_id IS NOT NULL) AS edit_held,
                CASE WHEN messages.native ->> 'edit_version' ~ '^[0-9]+$'
                    THEN (messages.native ->> 'edit_version')::bigint END AS edit_version,
                (messages.forgotten_at IS NOT NULL) AS forgotten, messages.speaker,
                -- Named after its turn; a goal's turn stores the goal's state before it. Only an agent's note has another name.
                CASE WHEN messages.turn_id IS NOT NULL THEN first_value(messages.uid) OVER (PARTITION BY messages.turn_id
                    ORDER BY messages.uid = 'agent:' || messages.agent_id || ':' || replace(messages.turn_id::text, '-', '')
                        DESC NULLS LAST, messages.message_id) END AS opener,
                coalesce(reply.turn_id, messages.turn_id, asked.turn_id) AS reply_turn,
                coalesce(turns.seq, asked.seq,
                         max(turns.seq) FILTER (WHERE messages.role <> 'user') OVER (ORDER BY messages.message_id),
                         0) AS place
            FROM talk.messages LEFT JOIN talk.turns ON turns.turn_id = messages.turn_id
                LEFT JOIN talk.turns AS reply ON reply.turn_id = (messages.native ->> 'reset_turn')::uuid
                LEFT JOIN talk.turns AS asked ON asked.turn_id = (messages.native ->> 'asked_in')::uuid
                LEFT JOIN talk.messages AS retried
                    ON retried.agent_id = messages.agent_id
                    AND retried.message_id = CASE WHEN messages.native ->> 'retry_of' ~ '^[0-9]+$'
                        THEN (messages.native ->> 'retry_of')::bigint END
                    AND retried.forgotten_at IS NULL
                LEFT JOIN talk.queued_edits AS qe
                    ON qe.turn_id = messages.turn_id AND qe.state = 'held'
            WHERE messages.agent_id = $1 AND messages.session_id = $2
                AND (messages.speaker = 'owner' OR talk.routine_hidden(turns.turn_id, turns.state) IS NOT TRUE)
                AND (messages.native ?| array['skills', 'machines', 'hook', 'ended', 'kinds', 'awaiting']) IS NOT TRUE
                AND NOT (coalesce(messages.native ? 'pasted', false) AND NOT coalesce(messages.native ? 'forwarded', false))) AS said
        WHERE (role = 'user' AND NOT note) OR turn_id IS NULL
            OR (role = 'assistant' AND state IN ('complete', 'interrupted') AND content <> '')
        UNION ALL
        SELECT turns.seq, carrier.message_id, calls.turn_id, calls.asked_at, calls.call_id, calls.question ->> 'kind',
            calls.question ->> 'what', extract(epoch FROM calls.asked_at)::float8, NULL,
            jsonb_build_object(
                'options', calls.question -> 'options',
                'recommend', calls.question -> 'recommend',
                'state', CASE WHEN calls.answered_at IS NOT NULL THEN 'answered'
                              WHEN turns.state IN ('queued', 'running') THEN 'open'
                              ELSE 'unanswered' END,
                'answer', calls.answer,
                'answered_by', CASE WHEN calls.answered_at IS NOT NULL THEN 'person' END,
                'answered_at', extract(epoch FROM calls.answered_at)::float8),
            NULL, calls.question ->> 'target', calls.question ->> 'code', calls.question -> 'data', NULL,
            NULL, NULL, NULL, NULL, NULL, false, NULL::text, NULL::text, false, NULL::bigint, false, NULL::text,
            calls.turn_id
        FROM talk.tool_calls AS calls JOIN talk.turns ON turns.turn_id = calls.turn_id
            CROSS JOIN LATERAL (SELECT message_id FROM talk.messages
                WHERE messages.turn_id = calls.turn_id AND messages.role = 'assistant'
                    AND messages.tool_calls @> jsonb_build_array(jsonb_build_object('id', calls.call_id))
                ORDER BY message_id LIMIT 1) AS carrier
        WHERE calls.agent_id = $1 AND calls.conversation_id = $2::uuid AND calls.question IS NOT NULL) AS history
    ORDER BY place, message_id, asked_at NULLS FIRST";

/// The calls the conversation's ended turns made, each in the assistant row that made it, and their results, in the
/// order they were stored: a call row is stored when the engine makes the call and its result row when the result
/// comes back, so the two times give how long the call took.
const USED: &str = "SELECT messages.message_id, messages.turn_id, messages.role, messages.tool_calls, messages.tool_call_id,
        coalesce((messages.native ->> 'failed')::boolean, false) AS failed, messages.native -> 'found' AS found,
        extract(epoch FROM messages.ts)::float8 AS ts
    FROM talk.messages JOIN talk.turns ON turns.turn_id = messages.turn_id
    WHERE messages.agent_id = $1 AND messages.session_id = $2 AND turns.state IN ('complete', 'interrupted')
        AND talk.routine_hidden(turns.turn_id, turns.state) IS NOT TRUE
        AND ((messages.role = 'assistant' AND messages.tool_calls IS NOT NULL) OR messages.role = 'tool')
    ORDER BY messages.message_id";

/// Assistant text of the conversation's running turn. [`HISTORY`] hides it until the turn ends.
const RUNNING_REPLY: &str = "SELECT messages.uid, messages.content
    FROM talk.messages
    JOIN talk.turns ON turns.turn_id = messages.turn_id
    WHERE messages.session_id = $1
        AND messages.role = 'assistant'
        AND messages.content <> ''
        AND turns.state = 'running'
        AND talk.routine_hidden(turns.turn_id, turns.state) IS NOT TRUE
        AND (messages.native ?| array['skills', 'hook', 'note']) IS NOT TRUE
    ORDER BY messages.message_id";

/// Whether that conversation's turn is still running. The history reads again when the messages say it is and this
/// finds none.
const STILL_RUNNING: &str =
    "SELECT 1 FROM talk.turns WHERE conversation_id = $1 AND state = 'running' LIMIT 1";

/// One assistant message a running turn has said that [`History`]'s `messages` do not show yet.
#[derive(Serialize)]
struct Draft {
    id: String,
    content: String,
}

#[derive(Default)]
pub struct Window {
    pub limit: Option<usize>,
    pub before: Option<String>,
}

#[derive(Serialize)]
pub struct History {
    agent: String,
    session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    awaiting_reset: Option<String>,
    messages: Vec<Entry>,
    /// Live referenced messages/cards outside the returned page (lina#679).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) references: BTreeMap<String, Entry>,
    /// Oldest message id in this page when older messages exist beyond `limit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_before: Option<String>,
    /// Absent when the running turn has said nothing `messages` does not already show.
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<Vec<Draft>>,
}

/// A tool call an ended turn made before a message, as the live `tool.started` frame named it, and how it ended.
#[derive(Serialize)]
struct Used {
    call_id: String,
    tool_name: String,
    step: &'static str,
    preview: String,
    /// `done`, or `failed` when the call failed or its turn ended before its result came back.
    state: &'static str,
    /// How long the call took, when its result came back.
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<u64>,
    /// What a web search or a page read found, untrusted (lina#686).
    #[serde(skip_serializing_if = "Option::is_none")]
    found: Option<Found>,
    /// The decision that says why the call ran or did not, whose label is read when the owner opens the call (lina#586).
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<i64>,
}

/// A part of the owner's message as its row keeps it (`input::Input::native`) and as the history shows it: a picture
/// is fetched by its position among the pictures (`talk::picture`), and a file is never handed out.
#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part {
    Text {
        text: Option<String>,
    },
    Forwarded,
    Image,
    ScreenCapture,
    File {
        name: String,
        media_type: String,
        size: u64,
    },
    Reference {
        kind: Kind,
        target: String,
    },
    Pasted {
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
    },
}

/// What the history shows of the input a row kept.
struct Sent {
    text: String,
    parts: Vec<Part>,
}

impl Sent {
    /// None for a row stored before its text parts kept their text, whose words cannot be told from what the core added.
    fn of(input: Value) -> Option<Self> {
        #[derive(Deserialize)]
        struct Kept {
            parts: Vec<Part>,
        }
        let Kept { parts } = serde_json::from_value(input).ok()?;
        let mut typed = Vec::new();
        let mut shown = Vec::new();
        for part in parts {
            match part {
                Part::Text { text: Some(text) } => typed.push(text),
                Part::Text { text: None } => return None,
                Part::Forwarded => {}
                part => shown.push(part),
            }
        }
        Some(Self {
            text: typed.join("\n\n"),
            parts: shown,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct Entry {
    #[serde(skip)]
    awaiting_reset: bool,
    #[serde(skip)]
    message_id: i64,
    #[serde(skip)]
    turn_id: Option<Uuid>,
    /// The turn whose reply the entry is part of, or on the owner's message the turn that replies to it: after a model
    /// limit that is the turn the reset woke, not the one the message opened. A client that lost the stream finds the
    /// message's reply by it.
    #[serde(rename = "turn_id", skip_serializing_if = "Option::is_none")]
    reply_turn: Option<Uuid>,
    id: String,
    pub(crate) role: String,
    pub(crate) content: String,
    timestamp: f64,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pointer: Option<Pointer>,
    /// On a question or approval only: its options and its answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    /// On an approval only: what it asks, in the owner's words (lina#323).
    #[serde(skip_serializing_if = "Option::is_none")]
    words: Option<Words>,
    /// On the owner's message only: the state of the turn it opened or steered.
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    /// On the message of a to-do's answer turn only: the to-do's item id.
    #[serde(skip_serializing_if = "Option::is_none")]
    answers: Option<String>,
    /// On the owner's message of a failed turn only: why it failed, as [`Cause::name`] names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<String>,
    /// With a usage limit whose end is known: that time, in Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at: Option<i64>,
    /// On the row of a message's forwarded text only: where each piece came from. Its `content` is the quoted block the
    /// model reads, which a client shows from these instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    forwarded: Option<Value>,
    /// On the owner's message only, and not on one stored before the core kept its text: what the person typed, masked,
    /// without the first line and what the core added.
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    /// With `text`: the pictures, files and references of the message in the order sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    parts: Option<Vec<Part>>,
    /// On the reply or card of a commitment only: the phrase of the request's kind, shown above it (lina#522).
    #[serde(skip_serializing_if = "Option::is_none")]
    kind_label: Option<String>,
    /// On an assistant message only: the tool calls its turn made before it, which the history shows as steps.
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Used>>,
    /// On the person's message to one of the agent's goals only (lina#793): it is stored in that goal's conversation,
    /// so it opens no turn of the chat and ends no reply of one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    to_goal: bool,
    /// On the owner's message a goal's turn read: what came of it in that goal (crate::talk::attempts::outcome).
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<Value>,
    /// Message id this row replies to (`TalkRequest.reply_to`).
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
    /// Earlier owner message id this row retries (`TalkRequest.retry_of`).
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_of: Option<String>,
    /// True while a queued owner message is held for editing (`talk.queued_edits`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    edit_held: bool,
    /// Monotonic version incremented on each saved edit to a queued message.
    #[serde(skip_serializing_if = "Option::is_none")]
    edit_version: Option<i64>,
    /// On an owner message that joined a running turn only: the id of the message that opened it. The reply is that one's.
    #[serde(skip_serializing_if = "Option::is_none")]
    steered_into: Option<String>,
    #[serde(skip)]
    forgotten: bool,
}

/// The app conversation's messages in the order they were said, or None when the core serves no such agent: the
/// owner's, what complete and interrupted turns said, the messages that point, and each question a call put to the
/// person in its place; a call row with no text and the tool rows stay out. `reply` is what the running turn has said
/// that this list does not show yet.
pub async fn history_windowed(
    services: &Services,
    agent: &AgentId,
    window: Window,
) -> Result<Option<History>, StoreError> {
    let tools = Tools::described(services, agent);
    services
        .store
        .scoped(agent, async |transaction| {
            if super::agent(transaction, agent).await?.is_none() {
                return Ok(None);
            }
            let conversation: Option<Uuid> = transaction
                .query_opt(CONVERSATION, &[&agent.as_str()])
                .await?
                .map(|row| row.get(0));
            let (session_id, all_messages, reply) = match conversation {
                Some(id) => {
                    let (mut messages, reply) =
                        shown(transaction, agent, id, &tools, services).await?;
                    with_goal_lines(transaction, agent, &mut messages, services.forge.is_some())
                        .await?;
                    (Some(id.to_string()), messages, reply)
                }
                None => {
                    let mut messages = entries(transaction, agent, None).await?;
                    with_goal_lines(transaction, agent, &mut messages, services.forge.is_some())
                        .await?;
                    (None, messages, None)
                }
            };
            let awaiting_reset = all_messages
                .iter()
                .rev()
                .find(|m| m.role == "user" && m.turn_id.is_some())
                .filter(|m| m.awaiting_reset)
                .map(|m| m.id.clone());
            let include_reply = window.before.is_none();
            let (messages, references, next_before) = window_and_references(all_messages, &window);
            Ok(Some(History {
                agent: agent.as_str().to_owned(),
                session_id,
                awaiting_reset,
                messages,
                references,
                next_before,
                reply: include_reply.then_some(reply).flatten(),
            }))
        })
        .await
}

pub async fn history_of_windowed(
    services: &Services,
    agent: &AgentId,
    conversation: Uuid,
    window: Window,
) -> Result<History, StoreError> {
    let tools = Tools::described(services, agent);
    services
        .store
        .scoped(agent, async |transaction| {
            let (all_messages, reply) =
                shown(transaction, agent, conversation, &tools, services).await?;
            let include_reply = window.before.is_none();
            let (messages, references, next_before) = window_and_references(all_messages, &window);
            Ok(History {
                agent: agent.as_str().to_owned(),
                session_id: Some(conversation.to_string()),
                awaiting_reset: None,
                messages,
                references,
                next_before,
                reply: include_reply.then_some(reply).flatten(),
            })
        })
        .await
}

fn direct_targets(entry: &Entry) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(target) = &entry.reply_to {
        out.push(target.clone());
    }
    if let Some(target) = &entry.retry_of {
        out.push(target.clone());
    }
    out
}

fn window_and_references(
    all: Vec<Entry>,
    window: &Window,
) -> (Vec<Entry>, BTreeMap<String, Entry>, Option<String>) {
    let end = match window.before.as_deref() {
        Some(cursor) => all.iter().position(|e| e.id == cursor).unwrap_or(0),
        None => all.len(),
    };
    let start = match window.limit {
        Some(limit) => end.saturating_sub(limit),
        None => 0,
    };
    let next_before =
        (window.limit.is_some() && start > 0 && start < end).then(|| all[start].id.clone());
    if start == 0 && end == all.len() {
        return (all, BTreeMap::new(), next_before);
    }

    let by_uid: HashMap<&str, usize> = all
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.as_str(), i))
        .collect();
    let mut item_cards: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in all.iter().enumerate() {
        if !e.forgotten
            && e.role == "assistant"
            && let Some(ptr) = &e.pointer
            && ptr.kind == PointerKind::Item
        {
            item_cards.entry(ptr.id.as_str()).or_default().push(i);
        }
    }

    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut ref_indices: HashSet<usize> = HashSet::new();
    let enqueue_entry = |idx: usize, queue: &mut VecDeque<usize>, seen: &mut HashSet<usize>| {
        let e = &all[idx];
        for uid in direct_targets(e) {
            if let Some(&target) = by_uid.get(uid.as_str())
                && !(start..end).contains(&target)
                && !all[target].forgotten
                && seen.insert(target)
            {
                queue.push_back(target);
            }
        }
        if let Some(item_id) = e.answers.as_deref().or_else(|| {
            (e.role == "user")
                .then_some(e.pointer.as_ref())
                .flatten()
                .filter(|p| p.kind == PointerKind::Item)
                .map(|p| p.id.as_str())
        }) && let Some(cards) = item_cards.get(item_id)
        {
            for &card_idx in cards {
                if !(start..end).contains(&card_idx) && seen.insert(card_idx) {
                    queue.push_back(card_idx);
                }
            }
        }
    };

    for idx in start..end {
        enqueue_entry(idx, &mut queue, &mut ref_indices);
    }
    while let Some(idx) = queue.pop_front() {
        enqueue_entry(idx, &mut queue, &mut ref_indices);
    }

    let mut slots: Vec<Option<Entry>> = all.into_iter().map(Some).collect();
    let mut page = Vec::with_capacity(end - start);
    for slot in &mut slots[start..end] {
        if let Some(entry) = slot.take() {
            page.push(entry);
        }
    }
    let mut references = BTreeMap::new();
    for idx in ref_indices {
        if let Some(entry) = slots[idx].take() {
            references.insert(entry.id.clone(), entry);
        }
    }
    (page, references, next_before)
}

/// The messages, with the steps of their turns, and `reply` of one conversation. When the messages say the turn is
/// running and it has ended before `reply` was read, the read is done once more and that read sees the stored rows.
/// What the turn streamed and has not stored is read before the store, so a bubble whose rows are stored in between is
/// in both and [`draft`] shows it once.
async fn shown(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    tools: &Tools,
    services: &Services,
) -> Result<(Vec<Entry>, Option<Vec<Draft>>), StoreError> {
    let running = &services.running;
    let session = conversation.to_string();
    let mut streamed = running.said(conversation);
    let mut messages = entries(transaction, agent, Some(&session)).await?;
    let mut reply = draft(transaction, &session, &messages, streamed).await?;
    if says_running(&messages)
        && transaction
            .query_opt(STILL_RUNNING, &[&conversation])
            .await?
            .is_none()
    {
        streamed = running.said(conversation);
        messages = entries(transaction, agent, Some(&session)).await?;
        reply = draft(transaction, &session, &messages, streamed).await?;
    }
    with_tools(transaction, agent, conversation, tools, &mut messages).await?;
    with_outcomes(
        transaction,
        agent,
        conversation,
        &mut messages,
        services.forge.is_some(),
    )
    .await?;
    Ok((messages, reply))
}

/// Puts on each of the owner's messages a goal's turn may have read what came of it (lina#827): every one in a goal's
/// conversation, and those of the chat that point at a goal.
async fn with_outcomes(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    messages: &mut [Entry],
    desk: bool,
) -> Result<(), StoreError> {
    let of_goal = goals::session::of_conversation(transaction, conversation)
        .await?
        .is_some();
    for entry in messages
        .iter_mut()
        .filter(|e| e.role == "user" && e.text.is_some())
    {
        let points = entry
            .pointer
            .as_ref()
            .is_some_and(|p| p.kind == PointerKind::Item);
        if of_goal || points {
            entry.outcome = attempts::outcome(transaction, agent, entry.message_id, desk).await?;
        }
    }
    Ok(())
}

fn says_running(messages: &[Entry]) -> bool {
    messages
        .iter()
        .any(|entry| entry.state.as_deref() == Some("running"))
}

/// The stored text of the running turn, then what it has streamed since, which is shown only while `messages` say the
/// turn runs: a failed turn shows no text, and a turn that has ended has stored what it kept.
async fn draft(
    transaction: &Transaction<'_>,
    session: &str,
    messages: &[Entry],
    streamed: Vec<(String, String)>,
) -> Result<Option<Vec<Draft>>, StoreError> {
    let mut reply: Vec<Draft> = transaction
        .query(RUNNING_REPLY, &[&session])
        .await?
        .iter()
        .map(|row| Draft {
            id: row.get("uid"),
            content: row.get("content"),
        })
        .collect();
    if says_running(messages) {
        let shown: HashSet<String> = reply
            .iter()
            .map(|draft| draft.id.clone())
            .chain(messages.iter().map(|entry| entry.id.clone()))
            .collect();
        reply.extend(
            streamed
                .into_iter()
                .filter(|(id, _)| !shown.contains(id))
                .map(|(id, content)| Draft { id, content }),
        );
    }
    Ok((!reply.is_empty()).then_some(reply))
}

/// One entry of [`recent_entries`] or [`entries_before`], carrying only what the goal digest renders, the message it
/// comes from (of a question, the one that carries its call) and the `seq` of the turn the entry is placed at.
pub(crate) struct RecentEntry {
    pub(crate) message: i64,
    pub(crate) role: String,
    pub(crate) content: String,
    pub(crate) place: i64,
}

fn recent_entry(row: &Row) -> RecentEntry {
    RecentEntry {
        message: row.get("message_id"),
        role: row.get("role"),
        content: row.get("content"),
        place: row.get("place"),
    }
}

/// The final `limit` entries of `conversation` in the exact order and visibility of [`HISTORY`].
/// Ordinary history reads stay on [`entries`].
pub(crate) async fn recent_entries(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    limit: usize,
) -> Result<Vec<RecentEntry>, StoreError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let session = conversation.to_string();
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    Ok(transaction
        .query(RECENT_HISTORY, &[&agent.as_str(), &session, &limit])
        .await?
        .iter()
        .map(recent_entry)
        .collect())
}

#[cfg(feature = "test-tools")]
pub const RECENT_HISTORY_SQL: &str = RECENT_HISTORY;

#[cfg(feature = "test-tools")]
pub const HISTORY_SQL: &str = HISTORY;

#[cfg(feature = "test-tools")]
pub async fn recent_pairs(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    limit: usize,
) -> Result<Vec<(String, String)>, StoreError> {
    Ok(recent_entries(transaction, agent, conversation, limit)
        .await?
        .into_iter()
        .map(|e| (e.role, e.content))
        .collect())
}

#[cfg(feature = "test-tools")]
pub async fn history_pairs(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
) -> Result<Vec<(String, String)>, StoreError> {
    Ok(entries(transaction, agent, Some(&conversation.to_string()))
        .await?
        .into_iter()
        .map(|e| (e.role, e.content))
        .collect())
}

pub(crate) async fn entries(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    session_id: Option<&str>,
) -> Result<Vec<Entry>, StoreError> {
    Ok(transaction
        .query(HISTORY, &[&agent.as_str(), &session_id])
        .await?
        .iter()
        .map(entry)
        .collect())
}

/// Returns conversation entries strictly preceding `before_turn` (preserving turn-less item cards).
pub(crate) async fn entries_before(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    session_id: &str,
    before_turn: Uuid,
) -> Result<Vec<RecentEntry>, StoreError> {
    let earlier_turns: std::collections::HashSet<Uuid> = transaction
        .query(
            "SELECT t.turn_id FROM talk.turns AS t
             WHERE t.agent_id = $1 AND t.conversation_id = $2::text::uuid
               AND t.seq < (SELECT seq FROM talk.turns WHERE turn_id = $3)",
            &[&agent.as_str(), &session_id, &before_turn],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    Ok(transaction
        .query(HISTORY, &[&agent.as_str(), &Some(session_id)])
        .await?
        .iter()
        .filter(|r| {
            r.get::<_, Option<Uuid>>("turn_id")
                .is_none_or(|tid| earlier_turns.contains(&tid))
        })
        .map(recent_entry)
        .collect())
}

fn entry(row: &Row) -> Entry {
    let sent = row
        .get::<_, Option<Json<Value>>>("input")
        .and_then(|Json(input)| Sent::of(input));
    let (role, target, code): (String, Option<String>, Option<String>) =
        (row.get("role"), row.get("target"), row.get("code"));
    let data = row
        .get::<_, Option<Json<Value>>>("data")
        .map(|Json(data)| data);
    let words = target
        .as_deref()
        .filter(|_| role == "approval")
        .map(|target| {
            words::words(
                code.as_deref(),
                target,
                data.as_ref().unwrap_or(&Value::Null),
            )
        });
    Entry {
        awaiting_reset: row.get("awaiting_reset"),
        message_id: row.get("message_id"),
        turn_id: row.get("turn_id"),
        reply_turn: row.get("reply_turn"),
        id: row.get("uid"),
        role,
        content: row.get("content"),
        timestamp: row.get("ts"),
        pointer: row
            .get::<_, Option<Json<Pointer>>>("pointer")
            .map(|Json(pointer)| pointer),
        question: row
            .get::<_, Option<Json<Value>>>("question")
            .map(|Json(question)| question),
        target,
        code,
        data,
        words,
        state: row.get("state"),
        answers: row.get("answers"),
        cause: row.get("cause"),
        resets_at: row.get("resets_at"),
        forwarded: row
            .get::<_, Option<Json<Value>>>("forwarded")
            .map(|Json(forwarded)| forwarded),
        text: sent.as_ref().map(|sent| sent.text.clone()),
        parts: sent.map(|sent| sent.parts),
        kind_label: row.get("kind_label"),
        tools: None,
        to_goal: false,
        outcome: None,
        reply_to: row.get("reply_to"),
        retry_of: row.get("retry_of"),
        edit_held: row.get("edit_held"),
        edit_version: row.get("edit_version"),
        steered_into: row.get("steered_into"),
        forgotten: row.get("forgotten"),
    }
}

/// Puts each line the person sent to one of the agent's goals after what the chat had shown by then.
async fn with_goal_lines(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    messages: &mut Vec<Entry>,
    desk: bool,
) -> Result<(), StoreError> {
    for row in transaction.query(GOAL_LINES, &[&agent.as_str()]).await? {
        let line = Entry {
            to_goal: true,
            outcome: attempts::outcome(transaction, agent, row.get("message_id"), desk).await?,
            ..entry(&row)
        };
        let at = messages
            .iter()
            .rposition(|shown| shown.timestamp <= line.timestamp)
            .map_or(0, |before| before + 1);
        messages.insert(at, line);
    }
    Ok(())
}

/// Puts each call an ended turn made on the first message of that turn after it, else on the turn's last message
/// up to it, which may be the message that made the call. A call that asked the person is left out: its question is shown in its place.
async fn with_tools(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    tools: &Tools,
    messages: &mut [Entry],
) -> Result<(), StoreError> {
    let asked: HashSet<&str> = messages
        .iter()
        .filter(|m| m.role != "user" && m.role != "assistant")
        .map(|m| m.id.as_str())
        .collect();
    let mut made: Vec<(i64, Uuid, f64, Used)> = Vec::new();
    for row in transaction
        .query(USED, &[&agent.as_str(), &conversation.to_string()])
        .await?
    {
        let (message_id, turn_id, at): (i64, Uuid, f64) =
            (row.get("message_id"), row.get("turn_id"), row.get("ts"));
        if row.get::<_, String>("role") == "tool" {
            let call: Option<String> = row.get("tool_call_id");
            if let Some((.., started, used)) = made
                .iter_mut()
                .find(|(.., used)| Some(&used.call_id) == call.as_ref() && used.ms.is_none())
            {
                used.state = if row.get("failed") { "failed" } else { "done" };
                used.ms = Some(((at - *started).max(0.0) * 1000.0).round() as u64);
                used.found = row
                    .get::<_, Option<Json<Found>>>("found")
                    .map(|Json(found)| found);
            }
            continue;
        }
        let Some(Json(calls)) = row.get::<_, Option<Json<Vec<Call>>>>("tool_calls") else {
            continue;
        };
        for call in calls
            .iter()
            .filter(|call| !asked.contains(call.id.as_str()))
        {
            let named = tool_call(tools, call);
            made.push((
                message_id,
                turn_id,
                at,
                Used {
                    call_id: named.call_id,
                    tool_name: named.tool_name,
                    step: named.step.as_str(),
                    preview: named.preview,
                    state: "failed",
                    ms: None,
                    found: None,
                    decision: None,
                },
            ));
        }
    }
    let mut turns: Vec<Uuid> = made.iter().map(|(_, turn, ..)| *turn).collect();
    turns.dedup();
    let mut verdicts = decision::of_turns(transaction, agent, conversation, &turns).await?;
    for (message_id, turn_id, _, mut used) in made {
        used.decision = verdicts
            .get_mut(&(turn_id, used.call_id.clone()))
            .and_then(VecDeque::pop_front);
        let said = |m: &Entry| m.role == "assistant" && m.turn_id == Some(turn_id);
        let at = messages
            .iter()
            .position(|m| said(m) && m.message_id > message_id)
            .or_else(|| {
                messages
                    .iter()
                    .rposition(|m| said(m) && m.message_id <= message_id)
            });
        if let Some(at) = at {
            messages[at].tools.get_or_insert_with(Vec::new).push(used);
        }
    }
    Ok(())
}
