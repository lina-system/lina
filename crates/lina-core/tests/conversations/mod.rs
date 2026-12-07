//! Conversations as the core wrote them before the engine, for the tests of `lina-core data lines` and `data read-back`.
//! The rows have the shape the core gives its own: a turn row per turn, and message rows named `agent:<agent>:<uuid>`
//! with `session_id` and `conversation_id` the conversation's text, as `turn.rs` and `round.rs` insert them.

use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use super::support::Database;

/// The summary block of the long conversation, as `compress.rs` renders one.
pub const BLOCK: &str = "## Earlier in this conversation\n\nThe older turns of this conversation are summarised below, \
oldest first.\n\n[sum:1] depth 0, 2026-01-01 to 2026-01-01\nThe person planned the spring release and asked for the \
deploy checklist.";

/// The agents: `ko` has a short conversation in Korean and a goal's; `long` the long one, with a summary block;
/// `stale` one whose block holds what the store lost; `none` has no conversation.
pub const AGENTS: [&str; 4] = ["ko", "long", "none", "stale"];

pub struct Seeded {
    pub owner: Client,
    pub long: Uuid,
    pub stale: Uuid,
    pub short: Uuid,
    pub goal: Uuid,
    /// The message ids of the long conversation's rows the next request carries after the cut, in order.
    pub after_cut: Vec<i64>,
    /// The texts of the long conversation's first message after the cut and of its newest message.
    pub first_after_cut: &'static str,
    pub newest: &'static str,
}

struct Writer<'a> {
    owner: &'a Client,
    agent: &'static str,
    conversation: Uuid,
    /// Minutes after the start of 2026 of the next row, so every row has its own time.
    minute: i64,
}

impl Writer<'_> {
    async fn new<'a>(owner: &'a Client, agent: &'static str, kind: &str) -> Writer<'a> {
        let conversation = Uuid::new_v4();
        owner
            .execute(
                "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt, created_at)
                 VALUES ($1, $2, $3, 'You are the helper.', '2026-01-01T00:00:00Z')",
                &[&conversation, &agent, &kind],
            )
            .await
            .unwrap();
        Writer {
            owner,
            agent,
            conversation,
            minute: 1,
        }
    }

    /// A turn row in `state`; returns its id and its seq.
    async fn turn(&mut self, state: &str) -> (Uuid, i64) {
        let id = Uuid::new_v4();
        let row = self
            .owner
            .query_one(
                "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, ended_at)
                 VALUES ($1, $2, $3, $4, 'model-a', 'medium', now()) RETURNING seq",
                &[&id, &self.agent, &self.conversation, &state],
            )
            .await
            .unwrap();
        (id, row.get(0))
    }

    async fn message(
        &mut self,
        turn: Uuid,
        role: &str,
        content: &str,
        calls: Option<Value>,
        result: Option<(&str, &str)>,
    ) -> i64 {
        let uid = format!("agent:{}:{}", self.agent, Uuid::new_v4().simple());
        let speaker = (role == "user").then_some("owner");
        let (call_id, tool) = result.unzip();
        let minute = self.minute;
        self.minute += 1;
        self.owner
            .query_one(
                "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,
                                              scope, content, content_sha256, ts, tool_calls, tool_call_id, tool_name)
                 VALUES ($1, 'agent', $2, $3, $3, $4, $5, $6, 'agent', $7, encode(sha256(convert_to($7, 'UTF8')), 'hex'),
                         '2026-01-01T00:00:00Z'::timestamptz + make_interval(mins => $8::int), $9, $10, $11)
                 RETURNING message_id",
                &[
                    &uid,
                    &self.agent,
                    &self.conversation.to_string(),
                    &turn,
                    &role,
                    &speaker,
                    &content,
                    &(minute as i32),
                    &calls,
                    &call_id,
                    &tool,
                ],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn user(&mut self, turn: Uuid, text: &str) -> i64 {
        self.message(turn, "user", text, None, None).await
    }

    async fn answer(&mut self, turn: Uuid, text: &str) -> i64 {
        self.message(turn, "assistant", text, None, None).await
    }

    /// An assistant row that asks for tools: `(id, name, arguments text)`, in the OpenAI shape the core stores.
    async fn asks(&mut self, turn: Uuid, text: &str, calls: &[(&str, &str, &str)]) -> i64 {
        let calls: Vec<Value> = calls
            .iter()
            .map(|(id, name, arguments)| {
                json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
            })
            .collect();
        self.message(turn, "assistant", text, Some(Value::Array(calls)), None)
            .await
    }

    async fn result(&mut self, turn: Uuid, call: &str, name: &str, text: &str) -> i64 {
        self.message(turn, "tool", text, None, Some((call, name)))
            .await
    }
}

/// Seeds `database` with the agents and their conversations.
pub async fn seed(database: &Database) -> Seeded {
    for agent in AGENTS {
        database.lina_core(&["agent", "set", agent, "--model", "model-a"]);
    }
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);

    let mut short = Writer::new(&owner, "ko", "app").await;
    let (turn, _) = short.turn("complete").await;
    short.user(turn, "내일 회의 자료를 정리해 줄래?").await;
    short
        .answer(turn, "네, 회의 자료를 세 가지 항목으로 정리했습니다.")
        .await;
    let (turn, _) = short.turn("complete").await;
    short.user(turn, "고마워 그럼 발표 순서도 알려줘").await;
    short
        .answer(turn, "발표 순서는 기획, 개발, 디자인입니다.")
        .await;
    let short = short.conversation;

    let mut goal = Writer::new(&owner, "ko", "goal").await;
    let (turn, _) = goal.turn("complete").await;
    goal.user(turn, "Find the cheapest flight to Jeju.").await;
    goal.answer(turn, "The cheapest flight leaves at 7:10.")
        .await;
    let goal = goal.conversation;

    let mut long = Writer::new(&owner, "long", "app").await;
    let mut cut = 0;
    for round in 1..=6 {
        let (turn, seq) = long.turn("complete").await;
        long.user(
            turn,
            &format!("Release planning note {round}: what is still open?"),
        )
        .await;
        if round == 3 {
            long.asks(
                turn,
                "",
                &[("call_old", "search", r#"{"query":"checklist"}"#)],
            )
            .await;
            long.result(turn, "call_old", "search", "The checklist has nine items.")
                .await;
        }
        long.answer(turn, &format!("Open item {round} is the changelog."))
            .await;
        cut = seq;
    }
    owner
        .execute(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, grade, text, made_at)
             VALUES ('long', $1, 0, 1, $2, 'agent', 'The person planned the spring release.', '2026-01-02T00:00:00Z')",
            &[&long.conversation, &cut],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE memory.conversations SET summary = $2, after_turn = $3 WHERE conversation_id = $1",
            &[&long.conversation, &BLOCK, &cut],
        )
        .await
        .unwrap();
    let mut after_cut = Vec::new();
    let first_after_cut = "Check the deploy log for the spring release.";
    let (turn, _) = long.turn("complete").await;
    after_cut.push(long.user(turn, first_after_cut).await);
    after_cut.push(
        long.asks(
            turn,
            "Reading the log.",
            &[(
                "call_7",
                "read_file",
                r#"{"path":"deploy.log","2":"x","lines":1.0}"#,
            )],
        )
        .await,
    );
    after_cut.push(
        long.result(turn, "call_7", "read_file", "deploy ok\nall green")
            .await,
    );
    after_cut.push(long.answer(turn, "The deploy log is all green.").await);
    // Interrupted with one of two calls answered: the request drops the other.
    let (turn, _) = long.turn("interrupted").await;
    after_cut.push(long.user(turn, "Run both checks").await);
    after_cut.push(
        long.asks(
            turn,
            "",
            &[
                ("call_8a", "bash", r#"{"command":"make check"}"#),
                ("call_8b", "bash", r#"{"command":"make lint"}"#),
            ],
        )
        .await,
    );
    after_cut.push(long.result(turn, "call_8a", "bash", "check passed").await);
    // Failed: its words stay, what it answered does not.
    let (turn, _) = long.turn("failed").await;
    after_cut.push(long.user(turn, "And the release notes?").await);
    long.answer(turn, "The release notes are").await;
    let newest = "릴리스 노트는 금요일까지 완성됩니다.";
    let (turn, _) = long.turn("complete").await;
    after_cut.push(long.user(turn, "릴리스 노트는 언제 끝나?").await);
    // A call whose arguments were cut off by the model: every call of that reply was skipped.
    after_cut.push(
        long.asks(turn, "", &[("call_10", "search", r#"{"query":"notes"#)])
            .await,
    );
    after_cut.push(
        long.result(
            turn,
            "call_10",
            "search",
            r#"{"error":"Skipped: other tool call in this response had invalid JSON."}"#,
        )
        .await,
    );
    after_cut.push(long.answer(turn, newest).await);
    let long = long.conversation;

    // A deleted message under the cut cleared the block and left it stale (migration 0071).
    let mut stale = Writer::new(&owner, "stale", "app").await;
    let (turn, seq) = stale.turn("complete").await;
    stale.user(turn, "Remember the parking spot B2-14.").await;
    stale.answer(turn, "Noted: B2-14.").await;
    let (turn, _) = stale.turn("complete").await;
    stale.user(turn, "Where did I park?").await;
    stale.answer(turn, "You parked at B2-14.").await;
    owner
        .execute(
            "UPDATE memory.conversations SET summary = NULL, after_turn = $2, stale = true WHERE conversation_id = $1",
            &[&stale.conversation, &seq],
        )
        .await
        .unwrap();
    let stale = stale.conversation;

    Seeded {
        owner,
        long,
        stale,
        short,
        goal,
        after_cut,
        first_after_cut,
        newest,
    }
}

/// The lines stored for `conversation`, in order.
pub async fn lines(owner: &Client, conversation: Uuid) -> Vec<String> {
    owner
        .query(
            "SELECT line FROM memory.session_lines WHERE conversation_id = $1 ORDER BY seq",
            &[&conversation],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}
