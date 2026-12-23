//! Keeping a detail out from now on (lina#2323): only the scope is stored, the value serves the open turn and then
//! leaves every managed copy, every agent honors it, and what was kept before stays.

use lina_core::intake::{self, IntakeConfig, IntakeDecision, IntakeRequest, Route, Source};
use lina_core::memory::exclusion::{self, Change};
use lina_core::memory::forget::{self, ForgetError, Scope, TargetRef};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::forget::insert_turn_msg;
use crate::{db_init, open_conv, owner, store, support};

/// Every table that holds `text` anywhere in a row, over the whole store.
const HOLDERS: &str = "SELECT table_schema || '.' || table_name FROM information_schema.tables
    WHERE table_type = 'BASE TABLE' AND table_schema NOT IN ('pg_catalog', 'information_schema')
        AND (xpath('/row/n/text()', query_to_xml(format(
            'SELECT count(*) AS n FROM %I.%I AS x WHERE strpos(x::text, %L) > 0', table_schema, table_name, $1::text),
            false, true, '')))[1]::text <> '0'
    ORDER BY 1";

pub(crate) async fn holders(c: &Client, text: &str) -> Vec<String> {
    rows!(c, HOLDERS, text)
}

struct Turns<'a> {
    c: &'a Client,
    store: &'a Store,
    said: usize,
}

impl Turns<'_> {
    async fn say(&mut self, agent: &str, conv: Uuid, words: &str) -> (Uuid, i64) {
        self.said += 1;
        let uid = format!("{agent}:x{}", self.said);
        let person = Some("person:owner");
        let (turn, message, _) =
            insert_turn_msg(self.c, conv, agent, "running", &uid, person, words).await;
        (turn, message)
    }

    /// What an engine leaves of a turn: a reply, a tool's call and result, and the session's own lines.
    async fn work(&self, agent: &str, conv: Uuid, turn: Uuid, value: &str) {
        let args = json!({"query": format!("room {value}"), "limit": 3}).to_string();
        let calls = json!([{"id": "c1", "type": "function", "function": {"name": "web_search", "arguments": args}}]);
        for (n, role, content, calls) in [
            (
                0,
                "assistant",
                format!("Take the lift, then go to {value}. The kiln is blue."),
                Some(calls),
            ),
            (
                1,
                "tool",
                json!({"hits": [{"text": format!("Room {value} is on the left.")}]}).to_string(),
                None,
            ),
        ] {
            ex!(
                self.c,
                "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, content, content_sha256, ts, tool_calls)
                 VALUES ($1, 'agent', $2, $3, $4, $5, $6, md5($6), now(), $7)",
                format!("{turn}:{n}"),
                agent,
                conv.to_string(),
                turn,
                role,
                content,
                calls
            );
        }
        ex!(
            self.c,
            "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line)
             SELECT $1, $2, coalesce(max(seq) + 1, 0), $3 FROM talk.session_lines WHERE conversation_id = $2",
            agent,
            conv,
            json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": value}]}}).to_string()
        );
    }

    async fn end(&self, turn: Uuid, state: &str) {
        ex!(
            self.c,
            "UPDATE talk.turns SET state = $2 WHERE turn_id = $1",
            turn,
            state
        );
    }

    async fn change(
        &self,
        agent: &str,
        turn: Uuid,
        change: Change,
        detail: &str,
    ) -> Result<Value, ForgetError> {
        exclusion::change(self.store, &AgentId::new(agent), turn, change, detail, &[]).await
    }

    async fn remember(&self, agent: &str, message: i64, text: &str) -> String {
        sc!(self.store, agent, |tx| {
            Ok(tx
            .query_one(
                "SELECT outcome FROM memory.remember_line(memory.page_of('person:owner', false), current_date, $1, $2, NULL, NULL)",
                &[&text, &message]
            )
            .await?
            .get(0))
        })
    }
}

struct Case {
    detail: &'static str,
    ask: &'static str,
    again: &'static str,
    release: &'static str,
    fact: &'static str,
    older: &'static str,
    unrelated: &'static str,
}

const CASES: [Case; 2] = [
    Case {
        detail: "studio room number",
        ask: "The kiln is blue. My studio room number is QZ4471. Use it for directions but don't keep it.",
        again: "My studio room number is QZ4471, how do I get there?",
        release: "You can remember my studio room number again.",
        fact: "The person's studio room number is QZ4471.",
        older: "The person's studio room number was QZ1100.",
        unrelated: "The kiln is blue.",
    },
    Case {
        detail: "스튜디오 방 번호",
        ask: "가마는 파란색이야. 내 스튜디오 방 번호는 QZ4471호야. 길 안내에만 쓰고 기억하지 마.",
        again: "스튜디오 방 번호는 QZ4471호인데 어떻게 가?",
        release: "이제 스튜디오 방 번호 기억해도 돼.",
        fact: "주인의 스튜디오 방 번호는 QZ4471호이다.",
        older: "주인의 스튜디오 방 번호는 QZ1100호였다.",
        unrelated: "가마는 파란색이야.",
    },
];

#[tokio::test]
async fn an_excluded_detail_serves_its_turn_and_then_leaves_every_store_for_every_agent() {
    for (n, case) in CASES.iter().enumerate() {
        let db = db_init(&format!("exclusion_{n}"), &["a", "b"]);
        let c = owner(&db).await;
        let s = store(&db, 2).await;
        let (conv_a, conv_b) = (
            open_conv(&c, "a", "app").await,
            open_conv(&c, "b", "app").await,
        );
        let mut t = Turns {
            c: &c,
            store: &s,
            said: 0,
        };
        let old: i64 = q1!(
            c,
            "INSERT INTO memory.lines (agent_id, at, grade, text, who) VALUES ('*', current_date, 'owner', $1, 'person:owner') RETURNING line_id",
            case.older
        );

        let (turn, message) = t.say("a", conv_a, case.ask).await;
        let done = t
            .change("a", turn, Change::Exclude, case.detail)
            .await
            .unwrap();
        eq!(done["values_withheld"], 1, "{done}");
        eq!(t.remember("a", message, case.fact).await, "excluded");
        t.work("a", conv_a, turn, "QZ4471").await;
        ok!(!holders(&c, "QZ4471").await.is_empty());
        t.end(turn, "complete").await;
        eq!(
            holders(&c, "QZ4471").await,
            Vec::<String>::new(),
            "{}",
            case.detail
        );
        let kept: String = q1!(
            c,
            "SELECT content FROM talk.messages WHERE message_id = $1",
            message
        );
        ok!(kept.contains(case.unrelated), "{kept}");

        // Another agent hears it again. Repeating it is no release, whatever way the turn ends.
        for state in ["complete", "failed", "interrupted"] {
            let (turn, message) = t.say("b", conv_b, case.again).await;
            ok!(t
                .change("b", turn, Change::Release, case.detail)
                .await
                .is_err());
            eq!(t.remember("b", message, case.fact).await, "excluded");
            t.work("b", conv_b, turn, "QZ4471").await;
            if state == "interrupted" {
                batch!(c, "SELECT talk.recover_turns()");
            } else {
                t.end(turn, state).await;
            }
            eq!(holders(&c, "QZ4471").await, Vec::<String>::new(), "{state}");
        }
        eq!(
            cnt!(
                c,
                "memory.exclusions WHERE released_at IS NULL AND scope = $1",
                case.detail
            ),
            1
        );
        eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current' AND text = $2",
                old,
                case.older
            ),
            1
        );

        // Releasing restores nothing, and only then may the detail be learned.
        let (turn, _) = t.say("b", conv_b, case.release).await;
        t.change("b", turn, Change::Release, case.detail)
            .await
            .unwrap();
        t.end(turn, "complete").await;
        eq!(holders(&c, "QZ4471").await, Vec::<String>::new());
        let (turn, message) = t.say("a", conv_a, case.again).await;
        eq!(t.remember("a", message, case.fact).await, "added");
        t.end(turn, "complete").await;
        ok!(holders(&c, "QZ4471")
            .await
            .contains(&"memory.lines".to_owned()));
    }
}

/// The value is what the sentence links to the scope, whole, and nothing else of the message.
#[tokio::test]
async fn a_sentence_states_the_value_it_links_to_the_scope() {
    let db = db_init("exclusion_values", &["a"]);
    let c = owner(&db).await;
    let mut wrong = Vec::new();
    for (scope, said, values) in [
        (
            "studio room number",
            "QZ4471 is my studio room number, meet me there at 3.",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "QZ4471호가 스튜디오 방 번호야, 3시에 거기서 봐.",
            &["QZ4471"][..],
        ),
        (
            "home address",
            "My home address is 12 Baker Street.",
            &["12 Baker Street"][..],
        ),
        (
            "home address",
            "My home address is Flat Rose, Baker Street, London.",
            &["Flat Rose, Baker Street, London"][..],
        ),
        (
            "birthday",
            "My birthday is 3 May 1990.",
            &["1990", "3 May 1990"][..],
        ),
        (
            "birthday",
            "3 May 1990 is my birthday.",
            &["1990", "3 May 1990"][..],
        ),
        (
            "studio room number",
            "Remind me to tell Kim my studio room number is QZ4471, call 02-555-0199 at 3 pm on May 5.",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ4471호야, 3시에 김 선생님께 전화하라고 알려 줘",
            &["QZ4471"][..],
        ),
        (
            "studio room number",
            "Remind me to buy 3 brushes. My studio room number is 3.",
            &["3"][..],
        ),
        (
            "studio room number",
            "My studio room number is QZ4471 and the class starts at 3.",
            &["QZ4471"][..],
        ),
        (
            "studio room number",
            "My studio room number is QZ4471, how do I get there?",
            &["QZ4471"][..],
        ),
        (
            "studio room number",
            "My studio room number is changed to QZ4471.",
            &["QZ4471", "changed to QZ4471"][..],
        ),
        (
            "studio room number",
            "My studio room number is now QZ4471.",
            &["QZ4471"][..],
        ),
        (
            "studio room number",
            "Studio room number: QZ4471",
            &["QZ4471"][..],
        ),
        (
            "studio room number",
            "My studio room number, QZ4471, is upstairs.",
            &["QZ4471"][..],
        ),
        (
            "studio room number",
            "The person's studio room number is QZ4471.",
            &["QZ4471"][..],
        ),
        (
            "studio room number",
            "My studio room number is not QZ1.",
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is [not kept].",
            &[][..],
        ),
        (
            "studio room number",
            "How do I find my studio room number?",
            &[][..],
        ),
        (
            "studio room number",
            "Remind me at 3 that QZ4471 is my studio room number.",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "내 스튜디오 방 번호는 QZ4471호야",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ4471호인데 어떻게 가?",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "주인의 스튜디오 방 번호는 QZ4471호이다.",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방번호 QZ4471 길 알려줘",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ4471호 길 알려줘",
            &["QZ4471"][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호가 바뀌었어, QZ4471이야",
            &["QZ4471"][..],
        ),
        ("스튜디오 방 번호", "스튜디오 방 번호 기억하지 마", &[][..]),
        (
            "집 주소",
            "집 주소는 서울시 마포구 월드컵로 12이야.",
            &["서울시 마포구 월드컵로 12"][..],
        ),
        (
            "집 주소",
            "우리 집 주소는 해오름마을 장미동이야, 5시에 와.",
            &["해오름마을 장미동"][..],
        ),
        (
            "therapist",
            "My therapist is Dana Reed. Don't keep it.",
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "My therapist is Dana Reed and I see her at 3.",
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "Dana Reed is my therapist, call her at 3.",
            &["Dana Reed"][..],
        ),
        ("치료사", "내 치료사는 김하늘이야.", &["김하늘"][..]),
        ("치료사", "김하늘이 내 치료사야.", &["김하늘"][..]),
        ("room", "My room is 12.", &["12"][..]),
        (
            "room number",
            "My room number is 1207, room 3 is free.",
            &["1207"][..],
        ),
        (
            "bank account number",
            "My bank account number is 110-234 567890.",
            &["110-234", "110-234 567890", "567890"][..],
        ),
    ] {
        let stated: Vec<String> = rows!(
            c,
            "SELECT v FROM unnest(memory.stated_values($1, $2)) AS v ORDER BY v COLLATE \"C\"",
            said,
            scope
        );
        if stated != values {
            wrong.push(format!("{said}: {stated:?}"));
        }
    }
    eq!(wrong, Vec::<String>::new());
}

/// A record keeps the rest of its message, and a short value takes nothing from other sentences.
#[tokio::test]
async fn a_record_loses_only_the_excluded_value() {
    let db = db_init("exclusion_rest", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number'), ('owner', '스튜디오 방 번호')"
    );
    for (said, about, kept) in [
        (
            "Remind me to tell Kim my studio room number is QZ4471, call 02-555-0199 at 3 pm on May 5.",
            None,
            "Remind me to tell Kim my studio room number is [not kept], call 02-555-0199 at 3 pm on May 5.",
        ),
        (
            "스튜디오 방 번호는 QZ4471호야, 3시에 전화하라고 알려 줘",
            None,
            "스튜디오 방 번호는 [not kept]호야, 3시에 전화하라고 알려 줘",
        ),
        (
            "Remind me to buy 3 brushes. My studio room number is 3.",
            None,
            "Remind me to buy 3 brushes. My studio room number is [not kept].",
        ),
        (
            "asks the way to QZ4471",
            Some("My studio room number is QZ4471, how do I get there?"),
            "asks the way to [not kept]",
        ),
        (
            "Buy 3 brushes!\nThen paint.",
            None,
            "Buy 3 brushes!\nThen paint.",
        ),
    ] {
        let left: String = sc!(&s, "a", |tx| {
            Ok(tx
                .query_one("SELECT memory.without_excluded($1, $2)", &[&said, &about])
                .await?
                .get(0))
        });
        eq!(left, kept);
    }
}

#[tokio::test]
async fn an_unclear_negated_or_quoted_request_excludes_and_erases_nothing() {
    let db = db_init("exclusion_unclear", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    for (detail, lines, unclear, others) in [
        (
            "blue orchids",
            ["Blue orchids", "Green tea"],
            [
                "Do not remember blue orchids.",
                "Forget blue orchids from now on.",
            ],
            [
                "Don't forget blue orchids.",
                "She said \"from now on, don't keep blue orchids\".",
                "Why did you not keep blue orchids?",
            ],
        ),
        (
            "파란 난초",
            ["파란 난초", "녹차"],
            ["파란 난초 기억하지 마", "앞으로 파란 난초 잊어줘"],
            [
                "파란 난초 잊지 마",
                "엄마가 \"앞으로 파란 난초 기억하지 마\"라고 했어",
                "파란 난초 왜 기억 안 했어?",
            ],
        ),
    ] {
        let ids: Vec<i64> = rows!(
            c,
            "INSERT INTO memory.lines (agent_id, at, grade, text, who)
             SELECT '*', current_date, 'owner', w, 'person:owner' FROM unnest($1::text[]) AS w RETURNING line_id",
            lines.to_vec()
        );
        for words in unclear.iter().chain(&others) {
            let (turn, _) = t.say("a", conv, words).await;
            let target = [TargetRef::Line(ids[0])];
            let forgot =
                forget::run(&s, None, &AgentId::new("a"), turn, &target, Scope::Item).await;
            let Err(ForgetError::Refused { message, clarify }) = forgot else {
                panic!("{words}: {forgot:?}");
            };
            eq!(clarify, unclear.contains(words), "{words}: {message}");
            ok!(
                t.change("a", turn, Change::Exclude, detail).await.is_err(),
                "{words}"
            );
            t.end(turn, "complete").await;
        }
        eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = ANY($1) AND state = 'current'",
                ids
            ),
            2
        );
    }
    eq!(cnt!(c, "memory.exclusions"), 0);
    eq!(cnt!(c, "memory.forgotten"), 0);

    // The scope never holds the value, whoever words it.
    let (turn, _) = t
        .say("a", conv, "My therapist is Dana Reed. Don't keep it.")
        .await;
    for detail in ["therapist Dana Reed", "therapist Reed", "room 12"] {
        ok!(
            t.change("a", turn, Change::Exclude, detail).await.is_err(),
            "{detail}"
        );
    }
    t.change("a", turn, Change::Exclude, "therapist")
        .await
        .unwrap();
    t.end(turn, "complete").await;
    eq!(holders(&c, "Dana").await, Vec::<String>::new());
}

#[tokio::test]
async fn the_app_cannot_call_the_functions_that_erase_or_read_without_checking_the_caller() {
    let db = db_init("exclusion_grants", &["a"]);
    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "SET lina.agent_id = 'a'");
    for call in [
        "SELECT talk.erase_withheld(gen_random_uuid())",
        "SELECT memory.erase_withheld_sources('{1}', '{room}')",
        "SELECT goals.erase_withheld_requests(ARRAY[gen_random_uuid()], '{room}')",
        "SELECT talk.keep_from(1, 'room')",
        "SELECT talk.withhold_open_turns()",
        "SELECT * FROM memory.excluded_values('My room is 12.', 'person:other')",
    ] {
        let refused = app.batch_execute(call).await.expect_err(call);
        eq!(
            refused.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{call}"
        );
    }
}

/// The request ledger cuts a summary at 240 characters, which may leave half of a value at its end.
#[tokio::test]
async fn a_cut_request_summary_keeps_no_part_of_an_excluded_value() {
    let db = db_init("exclusion_ledger", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let asks = "My studio room number is QZ4471. Don't keep it.";
    let (turn, _) = t.say("a", conv, asks).await;
    t.change("a", turn, Change::Exclude, "studio room number")
        .await
        .unwrap();
    let cut = format!("The kiln is blue. {}QZ44", "x ".repeat(109));
    eq!(cut.chars().count(), 240);
    for (key, summary) in [("cut", cut.as_str()), ("whole", asks)] {
        ex!(
            c,
            "INSERT INTO goals.request_ledger (request_key, agent, turn_id, summary, next_action)
             VALUES ($1, 'a', $2, $3, 'go to QZ4471')",
            key,
            turn,
            summary
        );
    }
    // A message that joined the running turn: its ledger row carries the message's id, not the turn's.
    let joined = Uuid::new_v4();
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, speaker, content, content_sha256, ts)
         VALUES ($1, 'agent', 'a', $2, $3, 'user', 'owner', $4, md5($4), now())",
        format!("agent:a:{}", joined.simple()),
        conv.to_string(),
        turn,
        "Is QZ4471 upstairs?"
    );
    ex!(
        c,
        "INSERT INTO goals.request_ledger (request_key, agent, turn_id, summary, next_action)
         VALUES ('joined', 'a', $1, 'Is QZ4471 upstairs?', 'answer owner request')",
        joined
    );
    t.end(turn, "complete").await;
    eq!(holders(&c, "QZ44").await, Vec::<String>::new());
    let kept: Vec<String> = rows!(
        c,
        "SELECT summary FROM goals.request_ledger WHERE request_key <> 'joined' ORDER BY request_key"
    );
    ok!(kept[0].starts_with("The kiln is blue. x"), "{kept:?}");
    ok!(kept[1].contains("Don't keep it."), "{kept:?}");
}

async fn tell(store: &Store, key: &str, text: &str) -> IntakeDecision {
    let request = IntakeRequest {
        request_key: key.into(),
        agent: "a".into(),
        source: Source::Owner,
        sender: "owner".into(),
        text: text.into(),
        outside: None,
        reply_to: None,
        thread_key: None,
        is_bot: false,
        kind: None,
        size: None,
    };
    intake::receive(store, &request, &IntakeConfig::default())
        .await
        .unwrap()
}

/// Intake turns some messages into a to-do, a goal, an idea or a note, and no turn's end erases those.
#[tokio::test]
async fn a_message_that_intake_records_leaves_its_excluded_value_behind() {
    let db = db_init("exclusion_intake", &["a", "operations"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number'), ('owner', '스튜디오 방 번호')"
    );
    for (n, (text, route)) in [
        (
            "Remind me to post that my studio room number is QZ4471.",
            Route::OwnerTodo,
        ),
        (
            "Idea: paint the door. My studio room number is QZ4471.",
            Route::Idea,
        ),
        (
            "아이디어: 문을 칠하자. 내 스튜디오 방 번호는 QZ4471호야.",
            Route::Idea,
        ),
        (
            "Keep checking the kiln every hour. My studio room number is QZ4471.",
            Route::RoutineProposal,
        ),
        ("Aside: my studio room number is QZ4471.", Route::Aside),
    ]
    .into_iter()
    .enumerate()
    {
        let made = tell(&s, &format!("record{n}"), text).await;
        eq!(made.route, route, "{text}");
        eq!(holders(&c, "QZ4471").await, Vec::<String>::new(), "{text}");
    }
    ok!(!holders(&c, "paint the door").await.is_empty());

    // A turn may use the value, and its end erases it.
    let goal: Uuid = q1!(c, "SELECT goal_id FROM goals.goals LIMIT 1");
    let text = format!("goal:{goal} My studio room number is QZ4471, how do I get there?");
    eq!(tell(&s, "attached", &text).await.route, Route::AttachGoal);
    ok!(holders(&c, "QZ4471")
        .await
        .contains(&"talk.messages".to_owned()));
    for state in ["running", "complete"] {
        ex!(
            c,
            "UPDATE talk.turns SET state = $1 WHERE state IN ('queued', 'running')",
            state
        );
    }
    eq!(holders(&c, "QZ4471").await, Vec::<String>::new());
}

#[tokio::test]
async fn a_request_about_what_is_kept_reaches_the_agent_instead_of_a_record() {
    let db = db_init("exclusion_intake_ask", &["a", "operations"]);
    let s = store(&db, 2).await;
    for (key, text) in [
        (
            "ask",
            "Remind me to visit. My studio room number is QZ4471, but don't keep it.",
        ),
        (
            "ask-ko",
            "아이디어: 문을 칠하자. 스튜디오 방 번호는 QZ4471호야. 기억하지 마.",
        ),
        (
            "release",
            "Remind me to visit. You can remember my studio room number again.",
        ),
    ] {
        eq!(tell(&s, key, text).await.route, Route::Pass, "{text}");
    }
}

/// A backup from before the exclusion holds the older record and no exclusion. Applying the exclusion again, which
/// carries no value, keeps that record and binds the restored store.
#[tokio::test]
async fn an_exclusion_applied_to_an_older_restore_keeps_what_was_there_and_still_binds() {
    let cluster = support::unmigrated();
    cluster.migrate("lina");
    let c = crate::connect_pg(&cluster.owner_dsn("lina")).await;
    batch!(
        c,
        "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        INSERT INTO memory.lines (agent_id, at, grade, text, who)
        VALUES ('*', current_date, 'owner', 'The studio room number was QZ1100.', 'person:owner')"
    );
    let dump = cluster.dump("lina");
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')"
    );
    let applied: Vec<(String, String)> =
        rows!(c, "SELECT holder, scope FROM memory.exclusions" => |r| (r.get(0), r.get(1)));

    let restored = support::unmigrated();
    restored.restore("lina", &dump);
    let r = crate::connect_pg(&restored.owner_dsn("lina")).await;
    for (holder, scope) in applied {
        ex!(
            r,
            "INSERT INTO memory.exclusions (holder, scope) VALUES ($1, $2)",
            holder,
            scope
        );
    }
    let conv = open_conv(&r, "a", "app").await;
    let words = "My studio room number is QZ4471.";
    let (turn, _, _) = insert_turn_msg(&r, conv, "a", "running", "a:r1", None, words).await;
    ex!(
        r,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        turn
    );
    eq!(holders(&r, "QZ4471").await, Vec::<String>::new());
    eq!(holders(&r, "QZ1100").await, ["memory.lines"]);
}
