//! Keeping a detail out from now on (lina#2323): only the scope is stored, the value serves the open turn and then
//! leaves every managed copy, every agent honors it, and what was kept before stays.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use lina_core::intake::{self, IntakeConfig, IntakeDecision, IntakeRequest, Route, Source};
use lina_core::memory::briefing;
use lina_core::memory::exclusion::Change;
use lina_core::memory::forget::{self, ForgetError, Scope, TargetRef};
use lina_core::memory::habits;
use lina_core::store::{AgentId, CoreLock, Store};
use lina_core::talk::{
    Turn, change_exclusion, finish_withheld_at_start, remove_saved_at_start, test_begin,
};
use serde_json::{Value, json};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::forget::insert_turn_msg;
use crate::{db_init, open_conv, owner, store, support};

/// The columns of the whole store that hold `text`. No column is left out.
pub(crate) async fn holders(c: &Client, text: &str) -> Vec<String> {
    rows!(c, support::HOLDERS, text)
}

/// A home without files.
fn no_files() -> &'static Path {
    Path::new("/nonexistent")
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
        change_exclusion(
            self.store,
            no_files(),
            &AgentId::new(agent),
            turn,
            change,
            detail,
            &[],
        )
        .await
    }

    /// A row the core writes into the turn after the person's message. It names the person, so only its speaker tells it apart.
    async fn add(&self, conv: Uuid, turn: Uuid, speaker: &str, words: &str) {
        ex!(
            self.c,
            "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, speaker, speaker_ref, content, content_sha256, ts)
             VALUES ($1, 'agent', 'a', $2, $3, 'user', $4, 'person:owner', $5, md5($5), now())",
            format!("{turn}:added"),
            conv.to_string(),
            turn,
            speaker,
            words
        );
    }

    /// A turn whose only message is not the person's.
    async fn say_as(&mut self, conv: Uuid, speaker: &str, words: &str) -> Uuid {
        let (turn, message) = self.say("a", conv, words).await;
        ex!(
            self.c,
            "UPDATE talk.messages SET speaker = $2 WHERE message_id = $1",
            message,
            speaker
        );
        turn
    }

    async fn line(&self) -> i64 {
        q1!(
            self.c,
            "INSERT INTO memory.lines (agent_id, at, grade, text, who)
             VALUES ('*', current_date, 'owner', $1, 'person:owner') RETURNING line_id",
            "Green tea"
        )
    }

    async fn forget(&self, turn: Uuid, line: i64) -> Result<(), ForgetError> {
        let target = [TargetRef::Line(line)];
        forget::run(
            self.store,
            None,
            &AgentId::new("a"),
            turn,
            &target,
            Scope::Item,
        )
        .await?;
        Ok(())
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
            .contains(&"memory.lines.text".to_owned()));
    }
}

/// What a sentence that names the scope takes out of the other rows of its turn, and of everything the turn read or caused.
#[tokio::test]
async fn a_sentence_states_the_value_it_links_to_the_scope() {
    let db = db_init("exclusion_values", &["a"]);
    let c = owner(&db).await;
    let mut wrong = Vec::new();
    for (scope, said, wide, turn) in [
        (
            "studio room number",
            "QZ4471 is my studio room number, meet me there at 3.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "QZ4471호가 스튜디오 방 번호야, 3시에 거기서 봐.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "home address",
            "My home address is 12 Baker Street.",
            &[][..],
            &["12 Baker Street"][..],
        ),
        (
            "home address",
            "My home address is Flat Rose, Baker Street, London.",
            &[][..],
            &["Baker Street", "Flat Rose", "London"][..],
        ),
        (
            "birthday",
            "My birthday is 3 May 1990.",
            &[][..],
            &["1990", "3 May 1990"][..],
        ),
        (
            "birthday",
            "My birthday is 1990-05-03.",
            &[][..],
            &["1990-05-03"][..],
        ),
        (
            "door code",
            "My door code is 2099, not 2100 or 1899.",
            &["1899", "2100"][..],
            &["2099"][..],
        ),
        (
            "birthday",
            "3 May 1990 is my birthday.",
            &[][..],
            &["1990", "3 May 1990"][..],
        ),
        (
            "studio room number",
            "Remind me to tell Kim my studio room number is QZ4471, call 02-555-0199 at 3 pm on May 5.",
            &["02-555-0199", "QZ4471"][..],
            &["May 5"][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ4471호야, 3시에 김 선생님께 전화하라고 알려 줘",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "Remind me to buy 3 brushes. My studio room number is 3.",
            &[][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is QZ4471 and the class starts at 3.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is QZ4471, how do I get there?",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is changed to QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is now QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "Studio room number: QZ4471",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number, QZ4471, is upstairs.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "The person's studio room number is QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is not QZ1.",
            &[][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is [not kept].",
            &[][..],
            &[][..],
        ),
        (
            "studio room number",
            "How do I find my studio room number?",
            &[][..],
            &[][..],
        ),
        (
            "studio room number",
            "Remind me at 3 that QZ4471 is my studio room number.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "내 스튜디오 방 번호는 QZ4471호야",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ4471호인데 어떻게 가?",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "주인의 스튜디오 방 번호는 QZ4471호이다.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방번호 QZ4471 길 알려줘",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ4471호 길 알려줘",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호가 바뀌었어, QZ4471이야",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호 기억하지 마",
            &[][..],
            &[][..],
        ),
        (
            "집 주소",
            "집 주소는 서울시 마포구 월드컵로 12이야.",
            &[][..],
            &["서울시 마포구 월드컵로 12"][..],
        ),
        (
            "집 주소",
            "우리 집 주소는 해오름마을 장미동이야, 5시에 와.",
            &[][..],
            &["해오름마을 장미동"][..],
        ),
        (
            "therapist",
            "My therapist is Dana Reed. Don't keep it.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "My therapist is Dana Reed and I see her at 3.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "Dana Reed is my therapist, call her at 3.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "치료사",
            "내 치료사는 김하늘이야.",
            &[][..],
            &["김하늘"][..],
        ),
        ("치료사", "김하늘이 내 치료사야.", &[][..], &["김하늘"][..]),
        ("room", "My room is 12.", &[][..], &[][..]),
        (
            "room number",
            "My room number is 1207, room 3 is free.",
            &["1207"][..],
            &[][..],
        ),
        (
            "bank account number",
            "My bank account number is 110-234 567890.",
            &["110-234", "110-234 567890", "567890"][..],
            &[][..],
        ),
        // No ordinary word is a value.
        (
            "studio room number",
            "What is my studio room number?",
            &[][..],
            &[][..],
        ),
        (
            "studio room number",
            "What was my studio room number again? What time does it open?",
            &[][..],
            &[][..],
        ),
        (
            "home address",
            "This is my home address, 12 Baker Street.",
            &[][..],
            &["12 Baker Street"][..],
        ),
        (
            "스튜디오 방 번호",
            "나는 스튜디오 방 번호를 몰라. 나중에 나한테 하나만 알려 줘.",
            &[][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "민수는 스튜디오 방 번호를 몰라.",
            &[][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "오늘은 스튜디오 방 번호 QZ4471로 와 줘.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "What I need on Monday is my studio room number, 312.",
            &[][..],
            &[][..],
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 잊어버렸고 내일 다시 볼게.",
            &[][..],
            &[][..],
        ),
        // Values in sentences that put them elsewhere, cut them in two or hold none.
        (
            "therapist",
            "My therapist is Dr. Dana Reed.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "home address",
            "My home address is 12 St. James Street, London.",
            &[][..],
            &["12 St", "James Street", "London"][..],
        ),
        (
            "therapist",
            "My therapist's name is Dana Reed.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "My therapist at the clinic is Dana Reed.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "치료사",
            "내 치료사 이름은 김하늘이야.",
            &[][..],
            &["김하늘"][..],
        ),
        (
            "치료사",
            "내 치료사는 김하늘 선생님이셔.",
            &[][..],
            &["김하늘", "김하늘 선생님"][..],
        ),
        (
            "집 주소",
            "집 주소는 서울시 마포구 월드컵로 12로 바뀌었어.",
            &[][..],
            &["서울시 마포구 월드컵로 12"][..],
        ),
        (
            "home address",
            "My home address has changed to 12 Baker Street.",
            &[][..],
            &["12 Baker Street"][..],
        ),
        (
            "home address",
            "Send it to my home address, 12 Baker Street, London.",
            &[][..],
            &["12 Baker Street", "London"][..],
        ),
        (
            "home address",
            "My home address is Flat 3 at 12 Baker Street.",
            &[][..],
            &["12 Baker Street", "Flat 3"][..],
        ),
        (
            "employer",
            "My employer is Marks and Spencer.",
            &[][..],
            &["Marks", "Spencer"][..],
        ),
        (
            "employer",
            "My employer is Nottingham Trent University.",
            &[][..],
            &["Nottingham Trent University"][..],
        ),
        (
            "studio room number",
            "My studio room number is not QZ1100 but QZ4471.",
            &["QZ1100", "QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is not QZ1100. It is QZ4471.",
            &["QZ1100", "QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "Remind me: my studio room number is QZ4471, Friday 3 PM.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "studio room number",
            "My studio room number is hard to remember.",
            &[][..],
            &[][..],
        ),
        (
            "therapist",
            "My therapist is great. Remind me to call her.",
            &[][..],
            &[][..],
        ),
        (
            "bank",
            "My bank is Deutsche Bank. Don't keep it.",
            &[][..],
            &["Deutsche Bank"][..],
        ),
        (
            "학교",
            "내 학교는 서울고등학교야. 기억하지 마.",
            &[][..],
            &["서울고등학교"][..],
        ),
        (
            "home address",
            "My home address is 12 Home Street. Don't keep it.",
            &[][..],
            &["12 Home Street"][..],
        ),
        (
            "studio room number",
            "[not kept] is my studio room number, meet me there at 3.",
            &[][..],
            &[][..],
        ),
        (
            "phone number",
            "My phone number is (02) 555-0199.",
            &["(02) 555-0199", "02 555-0199", "02) 555-0199", "555-0199"][..],
            &[][..],
        ),
        (
            "salary",
            "My salary is 85,000 euros.",
            &["85,000"][..],
            &[][..],
        ),
        // A date or a time is of the turn alone, a code beside it is not.
        (
            "therapist",
            "Remind me to call my therapist at 10:30 on 2026-12-28.",
            &[][..],
            &["10:30", "2026-12-28"][..],
        ),
        (
            "therapist",
            "Move my therapist visit to 12/28.",
            &[][..],
            &["12/28"][..],
        ),
        (
            "치료사",
            "치료사 예약 2026-12-28 14:30으로 옮겨 줘.",
            &[][..],
            &["14:30", "2026-12-28"][..],
        ),
        (
            "therapist",
            "My therapist is in on 28.12.2026 from 10:30-11:15, code 12-34.",
            &["12-34"][..],
            &["10:30-11:15", "28.12.2026"][..],
        ),
        (
            "생일",
            "내 생일은 1990. 5. 3.이야.",
            &[][..],
            &["1990. 5. 3"][..],
        ),
        // Each line of an address is a value.
        (
            "home address",
            "My home address is:\nDana Reed\n12 Baker Street\nLondon NW1 6XE\n\nBuy milk.",
            &["NW1 6XE"][..],
            &["12 Baker Street", "Dana Reed", "London NW1 6XE"][..],
        ),
        (
            "집 주소",
            "집 주소:\n서울시 마포구 월드컵로 12\n한빛아파트 302동 1207호\n\n우유 사 줘.",
            &["1207"][..],
            &["서울시 마포구 월드컵로 12", "한빛아파트 302동 1207호"][..],
        ),
        (
            "therapist",
            "My therapist is Dana Reed, how do I reach her?",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "치료사",
            "내 치료사는 김하늘인데 어떻게 연락해?",
            &[][..],
            &["김하늘"][..],
        ),
        (
            "therapist",
            "My therapist is Capt. Dana Reed.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "My therapist? Dana Reed. Buy milk.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "What is my therapist's name? Don't keep it.",
            &[][..],
            &[][..],
        ),
        // A date joined to a letter is part of a code.
        (
            "locker code",
            "My locker code is KX-2031.",
            &["KX-2031"][..],
            &["2031"][..],
        ),
        (
            "locker code",
            "My locker code is KX-2024-07.",
            &["KX-2024-07"][..],
            &["2024-07"][..],
        ),
        (
            "license plate",
            "My license plate is AB-10-11.",
            &["AB-10-11"][..],
            &["10-11"][..],
        ),
        (
            "locker code",
            "My locker code is 2031/B7.",
            &["2031/B7"][..],
            &["2031"][..],
        ),
        (
            "locker code",
            "My locker code is KX_2031_B.",
            &["KX_2031_B"][..],
            &["2031"][..],
        ),
        (
            "locker code",
            "The locker code is A7-10:30.",
            &["A7-10:30"][..],
            &[][..],
        ),
        (
            "locker code",
            "My locker code is 가-2031이야.",
            &["가-2031"][..],
            &["2031"][..],
        ),
        (
            "locker code",
            "My locker code is KX-2024.07",
            &["2024.07", "KX-2024.07"][..],
            &[][..],
        ),
        (
            "therapist",
            "See my therapist (10:30), 2026-12-28T10:30Z or 2026-12-28에.",
            &[][..],
            &["10:30", "2026-12-28", "2026-12-28T10:30Z"][..],
        ),
        (
            "locker code",
            "My locker code is KX*2031.",
            &["KX*2031"][..],
            &["2031"][..],
        ),
        (
            "치료사",
            "내 치료사가 누구지? 아 맞다, 김하늘이야.",
            &[][..],
            &["김하늘"][..],
        ),
        // Each item of a list is a value.
        (
            "medication",
            "My medication:\n1. Zolmira\n2. Fenquil",
            &[][..],
            &["Fenquil", "Zolmira"][..],
        ),
        (
            "medication",
            "My medication: 1. Zolmira 2. Fenquil",
            &[][..],
            &["Fenquil", "Zolmira"][..],
        ),
        (
            "home address",
            "My home address is:\n1. Flat Rose\n2. 12 Baker Street\n3. London",
            &[][..],
            &["12 Baker Street", "Flat Rose", "London"][..],
        ),
        (
            "집 주소",
            "집 주소:\n1. 서울시 마포구 월드컵로 12\n2. 부산시 해오름로 7",
            &[][..],
            &["부산시 해오름로 7", "서울시 마포구 월드컵로 12"][..],
        ),
        // A pronoun, a contraction and the first word of a sentence taken along are none.
        (
            "room number",
            "My room number changed. It's QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "room number",
            "My room number is not QZ1100. It’s QZ4471.",
            &["QZ1100", "QZ4471"][..],
            &[][..],
        ),
        (
            "room number",
            "My room number changed. Sorry. The new one is QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "room number",
            "My room number changed. Thanks.",
            &[][..],
            &[][..],
        ),
        (
            "room number",
            "My room number changed. Ready?",
            &[][..],
            &[][..],
        ),
        (
            "room number",
            "My room number changed. Book 3 tickets.",
            &[][..],
            &[][..],
        ),
        (
            "room number",
            "My room number changed. We'll see Dana Reed.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "therapist",
            "I have a new therapist. Can't wait.",
            &[][..],
            &[][..],
        ),
        (
            "therapist",
            "My therapist? Dana Reed. Buy milk.",
            &[][..],
            &["Dana Reed"][..],
        ),
        // Koreans hang the value or an ending on the scope.
        (
            "여권 번호",
            "내 여권 번호인 M12345678로 예약해 줘.",
            &["M12345678"][..],
            &[][..],
        ),
        ("비밀번호", "비밀번호는QZ4471이야", &["QZ4471"][..], &[][..]),
        (
            "치료사",
            "제 치료사께서는 김하늘이세요.",
            &[][..],
            &["김하늘"][..],
        ),
        // A space inside a scope of three syllables or six letters makes no difference.
        (
            "전화번호",
            "제 전화 번호는 010-1234-5678입니다.",
            &["010-1234-5678"][..],
            &[][..],
        ),
        (
            "비밀번호",
            "비밀 번호는 QZ4471이야.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "계좌번호",
            "계좌 번호는 110-234-567890이야.",
            &["110-234-567890"][..],
            &[][..],
        ),
        (
            "여권번호",
            "여권 번호는 M12345678이야.",
            &["M12345678"][..],
            &[][..],
        ),
        (
            "집주소",
            "집 주소는 해오름로 12야.",
            &[][..],
            &["해오름로 12"][..],
        ),
        (
            "와이파이비밀번호",
            "와이파이 비밀번호는 QZ4471이야.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "passcode",
            "My pass code is QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        ("zipcode", "My zip code is 04471.", &["04471"][..], &[][..]),
        (
            "wifi password",
            "My wi fi password is QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "wifi password",
            "The password for my wi fi is QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "wi fi password",
            "My wifi password is QZ4471.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "와이파이 비밀번호",
            "와이파이 비밀 번호는 QZ4471이야.",
            &["QZ4471"][..],
            &[][..],
        ),
        ("전화번호", "전화 번호: 김하늘", &[][..], &["김하늘"][..]),
        ("방 번호", "방번 호는 QZ4471이야", &["QZ4471"][..], &[][..]),
        (
            "비밀번호",
            "비밀\u{a0}번호는 QZ4471이야.",
            &["QZ4471"][..],
            &[][..],
        ),
        // An address and a joined name are codes also without a digit. A word in small letters after a link is of the turn.
        (
            "email address",
            "My email address is dana.reed@example.org.",
            &["dana.reed@example.org"][..],
            &[][..],
        ),
        (
            "이메일 주소",
            "제 이메일 주소는 dana.reed@example.org예요.",
            &["dana.reed@example.org"][..],
            &[][..],
        ),
        (
            "username",
            "My username is dana_reed.",
            &["dana_reed"][..],
            &[][..],
        ),
        (
            "website",
            "My website is https://dana.example.org/x.",
            &["dana.example.org/x", "https://dana.example.org/x"][..],
            &[][..],
        ),
        (
            "wifi password",
            "My wifi password is sunflower.",
            &[][..],
            &["sunflower"][..],
        ),
        (
            "비밀번호",
            "비밀번호는 sunflower야.",
            &[][..],
            &["sunflower"][..],
        ),
        (
            "비밀번호",
            "비밀번호는 Sunflower예요.",
            &[][..],
            &["Sunflower"][..],
        ),
        (
            "치료사",
            "치료사는 Dana Reed예요.",
            &[][..],
            &["Dana Reed"][..],
        ),
        (
            "website",
            "My website is x.ai, e.g. for fun and/or work.",
            &["x.ai"][..],
            &[][..],
        ),
        (
            "running speed",
            "My running speed is 10 km/h.",
            &[][..],
            &[][..],
        ),
        (
            "wifi password",
            "My wifi password changed. It's sunflower.",
            &[][..],
            &["sunflower"][..],
        ),
        (
            "wifi password",
            "My wifi password: sunflower",
            &[][..],
            &["sunflower"][..],
        ),
        (
            "wifi password",
            "My wifi password is changed to sunflower, please don't keep it.",
            &[][..],
            &["sunflower"][..],
        ),
        (
            "therapist",
            "My therapist is great at this and the kiln is blue.",
            &[][..],
            &[][..],
        ),
        ("email", "My email/phone changed.", &[][..], &[][..]),
        (
            "therapist",
            "My therapist is dana reed.",
            &[][..],
            &["dana"][..],
        ),
        (
            "wifi password",
            "My wifi password was set to sunflower.",
            &[][..],
            &["sunflower"][..],
        ),
        (
            "비밀번호",
            "비밀번호는 sunflower로 바꿨어.",
            &[][..],
            &["sunflower"][..],
        ),
        (
            "room number",
            "My room number changed. It is upstairs. It has a kiln.",
            &[][..],
            &[][..],
        ),
        // A plate and a code in groups are one code, a date, a time or an amount is none.
        (
            "차 번호",
            "차 번호는 12가2031이야.",
            &["12가2031"][..],
            &["2031"][..],
        ),
        (
            "차 번호",
            "차 번호는 12가1998이야.",
            &["12가1998"][..],
            &["1998"][..],
        ),
        (
            "차 번호",
            "차 번호는 12가3456이야.",
            &["12가3456", "3456"][..],
            &[][..],
        ),
        (
            "차 번호",
            "차 번호는 서울 123가 1234예요.",
            &["1234", "123가 1234"][..],
            &["서울 123가 1234"][..],
        ),
        (
            "bank account",
            "My bank account is DE89 3704 0044 0532 0130 00.",
            &[
                "0044",
                "0130",
                "0532",
                "3704",
                "3704 0044 0532 0130 00",
                "DE89",
                "DE89 3704 0044 0532 0130 00",
            ][..],
            &["DE89 3704 0044 0532 0130 00"][..],
        ),
        (
            "bank account",
            "My bank account is GB29 NWBK 6016 1331 9268 19.",
            &[
                "1331",
                "6016",
                "6016 1331 9268 19",
                "9268",
                "GB29",
                "GB29 NWBK 6016 1331 9268 19",
                "NWBK 6016 1331 9268 19",
            ][..],
            &["GB29 NWBK 6016 1331 9268 19"][..],
        ),
        (
            "bank account",
            "my bank account is de89 3704 0044 0532 0130 is mine",
            &[
                "0044",
                "0130",
                "0532",
                "3704",
                "3704 0044 0532 0130",
                "de89",
                "de89 3704 0044 0532 0130",
            ][..],
            &[][..],
        ),
        (
            "bank account",
            "My bank account is DE89370400440532013000.",
            &["DE89370400440532013000"][..],
            &[][..],
        ),
        (
            "locker code",
            "My locker code is QZ 4471.",
            &["4471", "QZ 4471"][..],
            &["QZ 4471"][..],
        ),
        (
            "locker code",
            "My locker code is KX 2031.",
            &[][..],
            &["2031", "KX 2031"][..],
        ),
        (
            "치료사",
            "치료사 예약은 12월28일 10시30분이야.",
            &[][..],
            &["12월28일 10시30분"][..],
        ),
        (
            "치료사",
            "치료사 예약은 10시 3000원이야.",
            &["3000"][..],
            &["10시 3000원"][..],
        ),
        (
            "birthday",
            "MY BIRTHDAY IS MAY 1990.",
            &[][..],
            &["1990", "MAY 1990"][..],
        ),
        // A group may look like a year, and a plate may be spaced on both sides.
        (
            "차 번호",
            "차 번호는 12 가 2031이야.",
            &["12 가 2031"][..],
            &["2031"][..],
        ),
        (
            "card number",
            "My card number is 4471 2031 1998 0044.",
            &["0044", "4471", "4471 2031 1998 0044"][..],
            &["1998", "2031"][..],
        ),
        (
            "전화번호",
            "전화번호는 010 2031 1998이야.",
            &["010 2031 1998"][..],
            &["1998", "2031"][..],
        ),
        (
            "passport number",
            "My passport number is M 1234 5678.",
            &["1234", "1234 5678", "5678", "M 1234 5678"][..],
            &[][..],
        ),
        (
            "치료사",
            "치료사 예약은 10시에 2000원이야.",
            &[][..],
            &["10시에 2000원", "2000"][..],
        ),
        (
            "birthday",
            "My birthday is 3 May 2031 or 2032.",
            &[][..],
            &["2031", "2032", "3 May 2031"][..],
        ),
        // A country or area code belongs to the number, a code may end in letters, and a word after @ is a handle. Dates,
        // spans, prices, addresses and the words beside a code stay what they were.
        (
            "phone number",
            "My phone number is +1 415 555 2010.",
            &["1 415 555", "1 415 555 2010", "415 555 2010"][..],
            &["2010"][..],
        ),
        (
            "전화번호",
            "전화번호는 +82 10 2031 1998이야.",
            &["10 2031 1998", "82 10", "82 10 2031 1998"][..],
            &["1998", "2031"][..],
        ),
        (
            "전화번호",
            "전화번호는 (02) 2031-1998이야.",
            &["(02) 2031-1998", "02 2031-1998"][..],
            &["2031-1998"][..],
        ),
        (
            "phone number",
            "My phone number is +44 20 7946 2010.",
            &["20 7946 2010", "44 20 7946", "44 20 7946 2010", "7946"][..],
            &["2010"][..],
        ),
        (
            "전화번호",
            "전화번호는 +82 10 2031 4567이야.",
            &["10 2031 4567", "4567", "82 10", "82 10 2031 4567"][..],
            &["2031"][..],
        ),
        (
            "phone number",
            "My phone number is 1 415 555 2010.",
            &["1 415 555", "1 415 555 2010", "415 555 2010"][..],
            &["2010"][..],
        ),
        (
            "phone number",
            "My phone number is +44 (0)20 7946 2010.",
            &[
                "20 7946",
                "20 7946 2010",
                "44 (0)20 7946 2010",
                "44 0 20 7946 2010",
                "44 20 7946 2010",
                "7946",
            ][..],
            &["2010"][..],
        ),
        (
            "phone number",
            "My phone number is (415) 555-2010, call at 10:30.",
            &[
                "(415) 555-2010",
                "415 555-2010",
                "415) 555-2010",
                "555-2010",
            ][..],
            &["10:30"][..],
        ),
        (
            "phone number",
            "My phone number is +1 (415) 555-2010.",
            &[
                "1 (415) 555-2010",
                "1 415 555-2010",
                "415) 555-2010",
                "555-2010",
            ][..],
            &[][..],
        ),
        (
            "전화번호",
            "전화번호는 82 10 2031 1998이야.",
            &["10 2031 1998", "82 10", "82 10 2031 1998"][..],
            &["1998", "2031"][..],
        ),
        (
            "전화번호",
            "전화번호는 02 2031-1998이야.",
            &["02 2031-1998"][..],
            &["2031-1998"][..],
        ),
        (
            "license plate",
            "My license plate is AB12 CDE.",
            &["AB12", "AB12 CDE"][..],
            &["AB12 CDE"][..],
        ),
        (
            "license plate",
            "My license plate is XK7 PQR.",
            &["XK7 PQR"][..],
            &["XK7 PQR"][..],
        ),
        (
            "locker code",
            "My locker code is QZ4471 today.",
            &["QZ4471"][..],
            &[][..],
        ),
        (
            "locker code",
            "MY LOCKER CODE IS QZ4471 NOW.",
            &["CODE IS QZ4471", "QZ4471"][..],
            &["QZ4471 NOW"][..],
        ),
        (
            "locker code",
            "My locker code is KX 2031.",
            &[][..],
            &["2031", "KX 2031"][..],
        ),
        (
            "birthday",
            "My birthday is 2026-12-24.",
            &[][..],
            &["2026-12-24"][..],
        ),
        (
            "lease",
            "My lease runs from 2010 to 2031.",
            &[][..],
            &["2010", "2031"][..],
        ),
        (
            "lease",
            "My lease runs 2010-2031 and ends 24-12-2031.",
            &[][..],
            &["2010-2031", "24-12-2031"][..],
        ),
        (
            "supplier",
            "My supplier charges 10, 2000 and 3000 won.",
            &["3000"][..],
            &["2000"][..],
        ),
        (
            "supplier",
            "My supplier prices are 5KG 20 USD, 10KG 2000 KRW.",
            &["10KG", "10KG 2000", "5KG 20"][..],
            &["10KG 2000 KRW", "2000", "5KG 20 USD"][..],
        ),
        (
            "telegram handle",
            "My telegram handle is @danareed.",
            &["@danareed", "danareed"][..],
            &[][..],
        ),
        (
            "트위터 아이디",
            "트위터 아이디는 @danareed야.",
            &["@danareed", "danareed"][..],
            &[][..],
        ),
        (
            "discord name",
            "My discord name is @danareed.",
            &["@danareed", "danareed"][..],
            &[][..],
        ),
        ("handle", "My handle is @dan.", &["@dan"][..], &[][..]),
        ("handle", "My handle is @da1.", &["@da1"][..], &[][..]),
        (
            "handle",
            "My handle is @dana_reed.",
            &["@dana_reed", "dana_reed"][..],
            &[][..],
        ),
        (
            "email",
            "My email is dana@example.org.",
            &["dana@example.org"][..],
            &[][..],
        ),
        (
            "therapist",
            "My therapist sees me @3pm at 5 @ 2000 won.",
            &[][..],
            &["2000"][..],
        ),
        (
            "phone number",
            "My phone number is +82 10 1234 5678.",
            &["10 1234 5678", "1234", "5678", "82 10 1234 5678"][..],
            &[][..],
        ),
        (
            "phone number",
            "My phone number is +82 10 2031 1998 since 2026-12-28.",
            &["10 2031 1998", "82 10", "82 10 2031 1998"][..],
            &["1998", "2026-12-28", "2031"][..],
        ),
        // Letters, digits and letters are one code. A time is none, not even between groups of capitals.
        (
            "license plate",
            "My license plate is LB 19 XYZ.",
            &["LB 19", "LB 19 XYZ"][..],
            &["LB 19 XYZ"][..],
        ),
        (
            "flight",
            "My flight is DEC 24 THU.",
            &[][..],
            &["DEC 24 THU"][..],
        ),
        (
            "bus",
            "My bus is B12 EXPRESS from GATE 4 AT 10AM.",
            &["GATE 4"][..],
            &["10AM", "B12 EXPRESS", "GATE 4 AT 10AM"][..],
        ),
        (
            "locker code",
            "My locker code is QZ 4471 10AM.",
            &["4471", "QZ 4471"][..],
            &["10AM", "QZ 4471 10AM"][..],
        ),
        ("gym", "My gym opens at 10AM.", &[][..], &["10AM"][..]),
        (
            "appointment",
            "My appointment is 3PM EST.",
            &[][..],
            &["3PM EST"][..],
        ),
        (
            "phone number",
            "My phone number is +44 20 7946 2010 and I moved on 2026-12-24.",
            &["20 7946 2010", "44 20 7946", "44 20 7946 2010", "7946"][..],
            &["2010", "2026-12-24"][..],
        ),
        (
            "room number",
            "My room number is QZ4471, mail me at dana@example.org.",
            &["QZ4471", "dana@example.org"][..],
            &[][..],
        ),
        ("room number", "Keep my room number.", &[][..], &[][..]),
        (
            "phone number",
            "My phone number is 0044 20 7946 2010.",
            &[
                "0044",
                "0044 20 7946",
                "0044 20 7946 2010",
                "20 7946 2010",
                "7946",
            ][..],
            &["2010"][..],
        ),
        (
            "phone number",
            "My phone number is (0)20 7946 2010.",
            &[
                "(0)20 7946 2010",
                "0 20 7946 2010",
                "20 7946",
                "20 7946 2010",
                "7946",
            ][..],
            &["2010"][..],
        ),
        (
            "전화번호",
            "전화번호는 (+82) 10 2031 1998이야.",
            &[
                "10 2031 1998",
                "82 10 2031 1998",
                "82) 10",
                "82) 10 2031 1998",
            ][..],
            &["1998", "2031"][..],
        ),
        (
            "phone number",
            "My phone number is (02) 2031-1998.",
            &["(02) 2031-1998", "02 2031-1998"][..],
            &["2031-1998"][..],
        ),
        (
            "phone number",
            "My phone number is (415) 2010 2031.",
            &["(415) 2010 2031", "415 2010 2031"][..],
            &["2010", "2031"][..],
        ),
        (
            "lease",
            "My lease is point (12) 2010-2031.",
            &[][..],
            &["2010-2031", "point"][..],
        ),
    ] {
        for (reach, values) in [("wide", wide), ("turn", turn)] {
            let stated: Vec<String> = rows!(
                c,
                "SELECT value FROM memory.stated($1, $2) WHERE reach = $3 ORDER BY value COLLATE \"C\"",
                said,
                scope,
                reach
            );
            if stated != values {
                wrong.push(format!("{reach} of {said}: {stated:?}"));
            }
        }
    }
    eq!(wrong, Vec::<String>::new());
}

/// A record loses the whole sentence that names the scope, whatever it says, and no other sentence.
#[tokio::test]
async fn a_record_loses_the_sentence_that_names_an_excluded_detail() {
    let db = db_init("exclusion_rest", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let mut wrong = Vec::new();
    for (scope, said, about, kept) in [
        // A question that holds no digit stays, and so does every other sentence.
        (
            "studio room number",
            "What is my studio room number?",
            None,
            "What is my studio room number?",
        ),
        (
            "studio room number",
            "What was my studio room number again? What time does it open?",
            None,
            "What was my studio room number again? What time does it open?",
        ),
        (
            "studio room number",
            "How do I find my studio room number?",
            None,
            "How do I find my studio room number?",
        ),
        (
            "home address",
            "This is my home address, 12 Baker Street.",
            None,
            "[not kept: home address].",
        ),
        (
            "스튜디오 방 번호",
            "나는 스튜디오 방 번호를 몰라. 나중에 나한테 하나만 알려 줘.",
            None,
            "[not kept: 스튜디오 방 번호].",
        ),
        (
            "스튜디오 방 번호",
            "민수는 스튜디오 방 번호를 몰라.",
            None,
            "[not kept: 스튜디오 방 번호].",
        ),
        (
            "스튜디오 방 번호",
            "오늘은 스튜디오 방 번호 QZ4471로 와 줘.",
            None,
            "[not kept: 스튜디오 방 번호].",
        ),
        // No part of the value stays, wherever the sentence puts it.
        (
            "therapist",
            "My therapist is Dr. Dana Reed.",
            None,
            "[not kept: therapist].",
        ),
        (
            "home address",
            "My home address is 12 St. James Street, London.",
            None,
            "[not kept: home address].",
        ),
        (
            "therapist",
            "My therapist's name is Dana Reed.",
            None,
            "[not kept: therapist].",
        ),
        (
            "therapist",
            "My therapist at the clinic is Dana Reed.",
            None,
            "[not kept: therapist].",
        ),
        (
            "치료사",
            "내 치료사 이름은 김하늘이야.",
            None,
            "[not kept: 치료사].",
        ),
        (
            "치료사",
            "내 치료사는 김하늘 선생님이셔.",
            None,
            "[not kept: 치료사].",
        ),
        (
            "집 주소",
            "집 주소는 서울시 마포구 월드컵로 12로 바뀌었어.",
            None,
            "[not kept: 집 주소].",
        ),
        (
            "home address",
            "My home address has changed to 12 Baker Street.",
            None,
            "[not kept: home address].",
        ),
        (
            "home address",
            "Send it to my home address, 12 Baker Street, London.",
            None,
            "[not kept: home address].",
        ),
        (
            "home address",
            "My home address is Flat 3 at 12 Baker Street.",
            None,
            "[not kept: home address].",
        ),
        (
            "employer",
            "My employer is Marks and Spencer.",
            None,
            "[not kept: employer].",
        ),
        (
            "employer",
            "My employer is Nottingham Trent University.",
            None,
            "[not kept: employer].",
        ),
        (
            "studio room number",
            "My studio room number is not QZ1100 but QZ4471.",
            None,
            "[not kept: studio room number].",
        ),
        (
            "studio room number",
            "My studio room number is not QZ1100. It is QZ4471. The kiln is blue.",
            None,
            "[not kept: studio room number]. The kiln is blue.",
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ1100이 아니야. 그건 옛날 번호고 이제 312호야. 가마는 파란색이야.",
            None,
            "[not kept: 스튜디오 방 번호]. 가마는 파란색이야.",
        ),
        (
            "therapist",
            "What is my therapist's name? It's Dana Reed. Buy milk.",
            None,
            "[not kept: therapist]. Buy milk.",
        ),
        (
            "therapist",
            "My therapist is Dr. Kim. What time is it?",
            None,
            "[not kept: therapist]?",
        ),
        (
            "birthday",
            "My birthday, as of the 3 p.m. Call, is 3 June. Buy milk.",
            None,
            "[not kept: birthday]. Buy milk.",
        ),
        (
            "생일",
            "내 생일은 1990. 5. 3.이야. 우유 사 줘.",
            None,
            "[not kept: 생일]. 우유 사 줘.",
        ),
        (
            "home address",
            "My home address:\n12 Baker Street\nBuy milk",
            None,
            "[not kept: home address]",
        ),
        // The words of the same sentence are lost with the value, the other sentences are not.
        (
            "studio room number",
            "Remind me: my studio room number is QZ4471, Friday 3 PM.",
            None,
            "[not kept: studio room number].",
        ),
        (
            "studio room number",
            "My studio room number is hard to remember.",
            None,
            "[not kept: studio room number].",
        ),
        (
            "therapist",
            "My therapist is great. Remind me to call her.",
            None,
            "[not kept: therapist].",
        ),
        (
            "studio room number",
            "Remind me to tell Kim my studio room number is QZ4471, call 02-555-0199 at 3 pm on May 5.",
            None,
            "[not kept: studio room number].",
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호는 QZ4471호야, 3시에 전화하라고 알려 줘",
            None,
            "[not kept: 스튜디오 방 번호]",
        ),
        (
            "studio room number",
            "Remind me to buy 3 brushes. My studio room number is 3.",
            None,
            "Remind me to buy 3 brushes. [not kept: studio room number].",
        ),
        (
            "studio room number",
            "Buy 3 brushes!\nThen paint.",
            None,
            "Buy 3 brushes!\nThen paint.",
        ),
        // The numbers of a list are no value.
        (
            "door code",
            "My door code is 1234. Choose 1, 2, 3, 4 or 5. Or type 12-34.",
            None,
            "[not kept: door code]. Choose 1, 2, 3, 4 or 5. Or type [not kept].",
        ),
        // Cleaned text is not cleaned again.
        (
            "studio room number",
            "[not kept] is my studio room number, meet me there at 3.",
            None,
            "[not kept] is my studio room number, meet me there at 3.",
        ),
        (
            "studio room number",
            "My studio room number is [not kept].",
            None,
            "My studio room number is [not kept].",
        ),
        (
            "studio room number",
            "The kiln is blue. [not kept: studio room number]. Buy 3 brushes.",
            None,
            "The kiln is blue. [not kept: studio room number]. Buy 3 brushes.",
        ),
        (
            "studio room number",
            "[not kept] was my studio room number, now it is QZ4471.",
            None,
            "[not kept: studio room number].",
        ),
        // The values of the message leave a text written about it.
        (
            "studio room number",
            "asks the way to QZ4471",
            Some("My studio room number is QZ4471, how do I get there?"),
            "asks the way to [not kept]",
        ),
        (
            "therapist",
            "asks when dana reed opens",
            Some("My therapist is Dr. Dana Reed, is she open at 3?"),
            "asks when dana reed opens",
        ),
        // A question goes with its sentence as soon as another word stands in it.
        (
            "therapist",
            "My therapist is Dana Reed, how do I reach her?",
            None,
            "[not kept: therapist]?",
        ),
        (
            "치료사",
            "내 치료사는 김하늘인데 어떻게 연락해?",
            None,
            "[not kept: 치료사]?",
        ),
        (
            "employer",
            "My employer is Nottingham Trent University, can you find the bus?",
            None,
            "[not kept: employer]?",
        ),
        (
            "home address",
            "My home address is Flat Rose, Baker Street, London, how long is the walk?",
            None,
            "[not kept: home address]?",
        ),
        (
            "therapist",
            "Is my therapist Will?",
            None,
            "[not kept: therapist]?",
        ),
        (
            "studio room number",
            "What is my studio room number again?",
            None,
            "What is my studio room number again?",
        ),
        (
            "치료사",
            "내 치료사가 누구였지?",
            None,
            "내 치료사가 누구였지?",
        ),
        // An address on several lines goes whole, up to an empty line, a sentence mark or a list item.
        (
            "home address",
            "My home address is 12 Baker Street\nLondon NW1 6XE\nHow do I get to the museum from there?",
            None,
            "[not kept: home address]?",
        ),
        (
            "home address",
            "My home address is:\nDana Reed\n12 Baker Street\nLondon NW1 6XE\n\nBuy milk.",
            None,
            "[not kept: home address]\n\nBuy milk.",
        ),
        (
            "home address",
            "My home address:\n\n12 Baker Street\nLondon\n\nBuy milk.",
            None,
            "[not kept: home address]\n\nBuy milk.",
        ),
        (
            "home address",
            "My home address:\n- 12 Baker Street\n- London\n\nBuy milk.",
            None,
            "[not kept: home address]\n\nBuy milk.",
        ),
        (
            "home address",
            "- buy milk\n- home address 12 Baker Street\n- paint",
            None,
            "- buy milk\n[not kept: home address]\n- paint",
        ),
        (
            "집 주소",
            "집 주소:\n서울시 마포구 월드컵로 12\n한빛아파트 302동 1207호\n박물관까지 어떻게 가?",
            None,
            "[not kept: 집 주소]?",
        ),
        (
            "studio room number",
            "Buy milk\nand paint.\nThen rest.",
            None,
            "Buy milk\nand paint.\nThen rest.",
        ),
        // A sentence without a value takes the next one along.
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호 바뀌었어. 이제 QZ4471이야. 어떻게 가?",
            None,
            "[not kept: 스튜디오 방 번호]. 어떻게 가?",
        ),
        (
            "studio room number",
            "My studio room number changed. The new one is QZ4471.",
            None,
            "[not kept: studio room number].",
        ),
        (
            "studio room number",
            "My studio room number? QZ4471.",
            None,
            "[not kept: studio room number].",
        ),
        (
            "therapist",
            "My therapist? Dana Reed. Buy milk.",
            None,
            "[not kept: therapist]. Buy milk.",
        ),
        (
            "치료사",
            "내 치료사 이름이 뭐였지? 김하늘이야. 우유 사 줘.",
            None,
            "[not kept: 치료사]. 우유 사 줘.",
        ),
        (
            "therapist",
            "My therapist is Dana Reed. The kiln is blue.",
            None,
            "[not kept: therapist]. The kiln is blue.",
        ),
        (
            "therapist",
            "My therapist is Capt. Dana Reed.",
            None,
            "[not kept: therapist].",
        ),
        (
            "therapist",
            "My therapist is Lt. Dana Reed.",
            None,
            "[not kept: therapist].",
        ),
        // A Korean scope word is not part of another word, and may follow 우리 or 내 without a space.
        ("나이", "나이키 운동화 사기", None, "나이키 운동화 사기"),
        (
            "나이",
            "둘 중 하나이고 나머지는 버려.",
            None,
            "둘 중 하나이고 나머지는 버려.",
        ),
        (
            "나이",
            "나이키 매장에 010-1234-5678로 전화해 줘.",
            None,
            "나이키 매장에 010-1234-5678로 전화해 줘.",
        ),
        (
            "주소",
            "인터넷 주소창이 안 보여.",
            None,
            "인터넷 주소창이 안 보여.",
        ),
        ("나이", "내 나이가 마흔둘이야.", None, "[not kept: 나이]."),
        ("나이", "나이는 42살이야.", None, "[not kept: 나이]."),
        (
            "스튜디오 방 번호",
            "스튜디오 방번호는 QZ4471이야.",
            None,
            "[not kept: 스튜디오 방 번호].",
        ),
        (
            "집 주소",
            "우리집 주소는 해오름마을 장미동이야.",
            None,
            "[not kept: 집 주소].",
        ),
        (
            "치료사",
            "내 치료사님은 김하늘이야.",
            None,
            "[not kept: 치료사].",
        ),
        // A capital letter counts as written.
        (
            "home address",
            "My home address is in the US. The US is big, tell us more.",
            None,
            "[not kept: home address]. The [not kept] is big, tell us more.",
        ),
        (
            "therapist",
            "asks when Dana Reed opens",
            Some("My therapist is Dr. Dana Reed, is she open at 3?"),
            "asks when [not kept] opens",
        ),
        // A Korean scope counts with any ending, and a code may follow at once.
        (
            "치료사",
            "내 치료사인 김하늘 선생님께 전화해 줘.",
            None,
            "[not kept: 치료사].",
        ),
        (
            "치료사",
            "제 치료사께서는 김하늘이세요.",
            None,
            "[not kept: 치료사].",
        ),
        (
            "치료사",
            "치료사분은 김하늘이야.",
            None,
            "[not kept: 치료사].",
        ),
        (
            "여권 번호",
            "내 여권 번호인 M12345678로 예약해 줘.",
            None,
            "[not kept: 여권 번호].",
        ),
        (
            "집 주소",
            "우리 집 주소인 서울시 마포구 해오름로 12로 보내 줘.",
            None,
            "[not kept: 집 주소].",
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호였던 QZ4471은 잊어.",
            None,
            "[not kept: 스튜디오 방 번호].",
        ),
        (
            "비밀번호",
            "비밀번호는QZ4471이야",
            None,
            "[not kept: 비밀번호]",
        ),
        (
            "여권 번호",
            "여권번호란에 M12345678 적어 줘.",
            None,
            "[not kept: 여권 번호].",
        ),
        (
            "주소",
            "주소니깐 해오름로 12로 와.",
            None,
            "[not kept: 주소].",
        ),
        (
            "은행",
            "은행이라면 한빛은행이지.",
            None,
            "[not kept: 은행].",
        ),
        ("번호", "번호이자 암호인 QZ4471.", None, "[not kept: 번호]."),
        ("생일", "생일날 5월 3일에 봐.", None, "[not kept: 생일]."),
        ("pin", "PIN4471 opens it.", None, "[not kept: pin]."),
        ("생일", "생일선물 사 줘.", None, "생일선물 사 줘."),
        (
            "방 번호",
            "방금 온 메일 읽어 줘.",
            None,
            "방금 온 메일 읽어 줘.",
        ),
        // The number of an item ends no sentence, and a list goes with the sentence it belongs to.
        (
            "medication",
            "My medication:\n1. Zolmira\n2. Fenquil",
            None,
            "[not kept: medication]",
        ),
        (
            "wifi password",
            "My wifi password options:\n1. QZ4471\n2. QZ4472\nWhich is safer?",
            None,
            "[not kept: wifi password]?",
        ),
        (
            "home address",
            "My home address is:\n1. Flat Rose\n2. 12 Baker Street\n3. London",
            None,
            "[not kept: home address]",
        ),
        (
            "집 주소",
            "집 주소:\n1. 서울시 마포구 월드컵로 12\n2. 부산시 해오름로 7",
            None,
            "[not kept: 집 주소]",
        ),
        (
            "medication",
            "My medication: 1. Zolmira 2. Fenquil",
            None,
            "[not kept: medication]",
        ),
        (
            "medication",
            "My medication is 1. Zolmira 2. Fenquil.\n\nBuy milk.",
            None,
            "[not kept: medication].\n\nBuy milk.",
        ),
        (
            "medication",
            "My medication:\n① Zolmira.\n② Fenquil.\n\nBuy milk.",
            None,
            "[not kept: medication].\n\nBuy milk.",
        ),
        (
            "medication",
            "My medication:\n+ Zolmira. Take at nine.\n+ Fenquil. At night.\n\nBuy milk.",
            None,
            "[not kept: medication].\n\nBuy milk.",
        ),
        (
            "medication",
            "My medication:\nZolmira.\nFenquil.\n\nBuy milk.",
            None,
            "[not kept: medication].\n\nBuy milk.",
        ),
        (
            "medication",
            "- my medication\n  - Zolmira\n  - Fenquil\n\nBuy milk.",
            None,
            "[not kept: medication]\n\nBuy milk.",
        ),
        (
            "medication",
            "1. buy milk\n2. my medication is Zolmira\n3. paint",
            None,
            "1. buy milk\n[not kept: medication]\n3. paint",
        ),
        (
            "room number",
            "My room number is QZ4471\n- buy milk\n- paint",
            None,
            "[not kept: room number]\n- buy milk\n- paint",
        ),
        (
            "medication",
            "Today:\n1. buy milk\n2. paint",
            None,
            "Today:\n1. buy milk\n2. paint",
        ),
        // The answer to one's own question goes with it.
        (
            "치료사",
            "내 치료사가 누구였지? 아 맞다 김하늘.",
            None,
            "[not kept: 치료사].",
        ),
        (
            "치료사",
            "내 치료사가 누구였지? 김하늘이지!",
            None,
            "[not kept: 치료사]!",
        ),
        (
            "치료사",
            "내 치료사가 누구였지? 김하늘.",
            None,
            "[not kept: 치료사].",
        ),
        (
            "therapist",
            "Who is my therapist? Oh right, Dana Reed. Buy milk.",
            None,
            "[not kept: therapist]. Buy milk.",
        ),
        (
            "therapist",
            "Who is my therapist? Wait, I know. It was Dana Reed.",
            None,
            "[not kept: therapist].",
        ),
        (
            "room number",
            "What is my room number? The kiln is blue.",
            None,
            "What is my room number? The kiln is blue.",
        ),
        (
            "방 번호",
            "내 방 번호 뭐였지? 아이스크림 사 줘.",
            None,
            "내 방 번호 뭐였지? 아이스크림 사 줘.",
        ),
        (
            "비밀번호",
            "새비밀번호는 QZ4471이야.",
            None,
            "[not kept: 비밀번호].",
        ),
        (
            "비밀번호",
            "와이파이비밀번호는 QZ4471이야.",
            None,
            "[not kept: 비밀번호].",
        ),
        (
            "medication",
            "My medication:\n\n- Zolmira\n\n  Take at nine.\n\n- Fenquil\n\nBuy milk.",
            None,
            "[not kept: medication]\n\nBuy milk.",
        ),
        (
            "therapist",
            "Who is my therapist? I forgot. Dana Reed, I think.",
            None,
            "[not kept: therapist].",
        ),
        (
            "room number",
            "Buy milk.\u{a0}My room number is QZ4471.\u{a0}Call Kim.",
            None,
            "Buy milk.\u{a0}[not kept: room number].\u{a0}Call Kim.",
        ),
        (
            "therapist",
            "I'd say it isn't. My therapist is Dana Reed. Buy milk.",
            None,
            "I'd say it isn't. [not kept: therapist]. Buy milk.",
        ),
        (
            "생일",
            "내 생일은 1990.\u{a0}5.\u{a0}3.이야. 우유 사 줘.",
            None,
            "[not kept: 생일]. 우유 사 줘.",
        ),
        // Short words in between tell nothing yet.
        (
            "room number",
            "My room number changed. Sorry. The new one is QZ4471.",
            None,
            "[not kept: room number].",
        ),
        (
            "room number",
            "My room number changed. It's QZ4471. The kiln is blue.",
            None,
            "[not kept: room number]. The kiln is blue.",
        ),
        (
            "room number",
            "What is my room number? Book 3 tickets for Friday.",
            None,
            "[not kept: room number].",
        ),
        // A hyphen, an apostrophe, a plural and a no-break space make no other word.
        (
            "wi-fi password",
            "My wi-fi password is QZ4471.",
            None,
            "[not kept: wi-fi password].",
        ),
        (
            "wifi password",
            "My Wi\u{2011}Fi password: QZ4471",
            None,
            "[not kept: wifi password]",
        ),
        (
            "e-mail address",
            "My email address is dana@example.org.",
            None,
            "[not kept: e-mail address].",
        ),
        (
            "wife's birthday",
            "My wife’s birthday is 3 May 1990.",
            None,
            "[not kept: wife's birthday].",
        ),
        (
            "wife’s birthday",
            "My wife's birthday is 3 May 1990.",
            None,
            "[not kept: wife’s birthday].",
        ),
        (
            "driver's license",
            "My drivers license is QZ4471.",
            None,
            "[not kept: driver's license].",
        ),
        (
            "password",
            "My passwords are QZ4471 and QZ4472.",
            None,
            "[not kept: password].",
        ),
        (
            "therapist",
            "My\u{a0}therapist is Dana\u{a0}Reed. Buy milk.",
            None,
            "[not kept: therapist]. Buy milk.",
        ),
        (
            "wi-fi password",
            "What's my wi-fi password again?",
            None,
            "What's my wi-fi password again?",
        ),
        (
            "x-ray result",
            "The xylophone is blue.",
            None,
            "The xylophone is blue.",
        ),
        // So a question about it stays a question, and what only looks like the scope stays.
        (
            "전화번호",
            "내 전화 번호가 뭐였지?",
            None,
            "내 전화 번호가 뭐였지?",
        ),
        (
            "passcode",
            "What is my pass code?",
            None,
            "What is my pass code?",
        ),
        (
            "전화번호",
            "전화. 번호는 QZ4471이야.",
            None,
            "전화. 번호는 QZ4471이야.",
        ),
        (
            "passcode",
            "I will pass. Code QZ4471 opens it.",
            None,
            "I will pass. Code QZ4471 opens it.",
        ),
        (
            "치료사",
            "치료 사진은 QZ4471에 있어.",
            None,
            "치료 사진은 QZ4471에 있어.",
        ),
        ("치료사", "치료 사이에 쉬었어.", None, "치료 사이에 쉬었어."),
        ("wifi", "My wi fi is QZ4471.", None, "My wi fi is QZ4471."),
        (
            "방 번호",
            "3번 호텔 방은 넓어.",
            None,
            "3번 호텔 방은 넓어.",
        ),
        ("생일", "생 일은 많아.", None, "생 일은 많아."),
        (
            "passcode",
            "The pass is a code word.",
            None,
            "The pass is a code word.",
        ),
        // A sentence that writes the scope with a space goes like any other.
        (
            "전화번호",
            "우유 사 줘. 제 전화 번호는 QZ4471이야. 고마워.",
            None,
            "우유 사 줘. [not kept: 전화번호]. 고마워.",
        ),
        (
            "passcode",
            "Buy milk. My pass code is QZ4471. Call Kim.",
            None,
            "Buy milk. [not kept: passcode]. Call Kim.",
        ),
    ] {
        batch!(
            c,
            "UPDATE memory.exclusions SET released_at = now() WHERE released_at IS NULL"
        );
        ex!(
            c,
            "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', $1)",
            scope
        );
        let left: String = sc!(&s, "a", |tx| {
            Ok(tx
                .query_one("SELECT memory.without_excluded($1, $2)", &[&said, &about])
                .await?
                .get(0))
        });
        if left != kept {
            wrong.push(format!("{said}: {left}"));
        }
    }
    eq!(wrong, Vec::<String>::new());
}

/// The person's message loses the sentence, the turn's other rows what looks like the value, and what the turn read or
/// caused only what the agent named, "312" among it, and long numbers.
#[tokio::test]
async fn what_an_excluded_sentence_takes_along_narrows_with_the_distance() {
    let db = db_init("exclusion_levels", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let asks = "The kiln is blue. My therapist is Dana Reed in room 312, code QZ4471. She works at baker house. Don't keep it.";
    let (turn, message) = t.say("a", conv, asks).await;
    let named = ["312".to_owned(), "baker house".to_owned()];
    let agent = AgentId::new("a");
    let done = change_exclusion(
        &s,
        no_files(),
        &agent,
        turn,
        Change::Exclude,
        "therapist",
        &named,
    )
    .await
    .unwrap();
    eq!(done["sentences_withheld"], 1, "{done}");
    eq!(done["values_withheld"], 4, "{done}");
    let refused: Vec<String> = srows!(
        &s,
        "a",
        "SELECT value FROM talk.withheld_values($1) WHERE reach = 'wide' ORDER BY value COLLATE \"C\"",
        turn
    );
    eq!(refused, ["312", "QZ4471", "baker house"]);
    let answer = "Room 312 is upstairs. Ask Dana Reed at Baker House, code qz-4471.";
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, content, content_sha256, ts)
         VALUES ('a:answer', 'agent', 'a', $1, $2, 'assistant', $3, md5($3), now())",
        conv.to_string(),
        turn,
        answer
    );
    for page in [
        "Dana Reed paints",
        "Room 312 is free",
        "Type QZ-4471",
        "Baker House opens at 9",
    ] {
        ex!(
            c,
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('a', $1, $2, 'web_page', 'https://example.org', encode(sha256($3::text::bytea), 'hex'), 1, $3)",
            turn,
            message,
            page
        );
    }
    ex!(
        c,
        "INSERT INTO talk.notices (notice_id, agent, kind, sentence)
         VALUES (gen_random_uuid(), 'a', 'word', 'Dana Reed left QZ4471 in room 312.')"
    );
    t.end(turn, "complete").await;
    let kept: Vec<String> = rows!(
        c,
        "SELECT content FROM talk.messages WHERE turn_id = $1 ORDER BY role DESC",
        turn
    );
    eq!(
        kept,
        [
            "The kiln is blue. [not kept: therapist]. She works at [not kept]. Don't keep it.",
            "Room [not kept] is upstairs. Ask [not kept] at [not kept], code [not kept]."
        ]
    );
    let pages: Vec<String> = rows!(c, "SELECT body FROM memory.sources ORDER BY body");
    eq!(pages, ["Dana Reed paints"]);
    let notice: String = q1!(c, "SELECT sentence FROM talk.notices");
    eq!(notice, "Dana Reed left [not kept] in room [not kept].");
}

/// What a whole turn keeps, message by message: its answer, a page it read, and whether it may write a text that repeats
/// some of it. A date, a time or an ordinary word takes no page along and stops no reminder, unless the agent named it.
#[tokio::test]
async fn a_turn_keeps_what_an_excluded_sentence_only_happens_to_share() {
    let db = db_init("exclusion_turns", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let agent = AgentId::new("a");
    let mut wrong = Vec::new();
    for (scope, said, named, answer, left, page, page_stays, call, refused) in [
        (
            "therapist",
            "My therapist is Dana Reed, how do I reach her?",
            &[][..],
            "Dana Reed is at the clinic. Call Dana Reed.",
            "[not kept] is at the clinic. Call [not kept].",
            "The clinic opens at nine",
            true,
            "Call the clinic",
            false,
        ),
        (
            "치료사",
            "내 치료사는 김하늘인데 어떻게 연락해?",
            &[][..],
            "김하늘 선생님은 병원에 계세요.",
            "[not kept] 선생님은 병원에 계세요.",
            "병원 안내",
            true,
            "병원에 전화",
            false,
        ),
        (
            "home address",
            "My home address is 12 Baker Street\nLondon NW1 6XE\nHow do I get to the museum from there?",
            &[][..],
            "From 12 Baker Street, London NW1 6XE it is a mile.",
            "From [not kept], [not kept] it is a mile.",
            "The museum opens at nine",
            true,
            "Go to the museum",
            false,
        ),
        (
            "스튜디오 방 번호",
            "스튜디오 방 번호 바뀌었어. 이제 QZ4471이야. 어떻게 가?",
            &[][..],
            "QZ4471은 위층이에요.",
            "[not kept]은 위층이에요.",
            "QZ4471 is upstairs",
            false,
            "go to QZ4471",
            true,
        ),
        (
            "therapist",
            "Remind me to call my therapist at 10:30 on 2026-12-28.",
            &[][..],
            "I will remind you at 10:30 on 2026-12-28. Logged 2026-12-28T10:30:00Z.",
            "I will remind you at [not kept] on [not kept]. Logged 2026-12-28T10:30:00Z.",
            "Museum opens 10:30, trains on 2026-12-28",
            true,
            "{\"what\":\"Call\",\"due\":\"2026-12-28\"}",
            false,
        ),
        (
            "therapist",
            "Move my therapist visit to 12/28.",
            &[][..],
            "Moved to 12/28, which is 2026/12/28.",
            "Moved to [not kept], which is 2026/12/28.",
            "Trains on 12/28",
            true,
            "due 12/28",
            false,
        ),
        (
            "치료사",
            "치료사 예약 2026-12-28 14:30으로 옮겨 줘.",
            &[][..],
            "2026-12-28 14:30으로 옮길게요.",
            "[not kept] [not kept]으로 옮길게요.",
            "2026-12-28 휴관",
            true,
            "2026-12-28",
            false,
        ),
        (
            "door code",
            "My door code is 10:30.",
            &["10:30"][..],
            "Type 10:30, not 110:30.",
            "Type [not kept], not 110:30.",
            "Museum opens 10:30",
            false,
            "type 10:30",
            true,
        ),
        (
            "therapist",
            "My therapist is Will.",
            &["Will"][..],
            "I will use it only now. Ask Will.",
            "I will use it only now. Ask [not kept].",
            "The museum will open at nine",
            true,
            "Buy milk, it will run out",
            false,
        ),
        (
            "medication",
            "My medication is iron.",
            &["iron"][..],
            "Take iron at nine.",
            "Take [not kept] at nine.",
            "Iron gates of Paris",
            false,
            "Buy an iron",
            true,
        ),
        (
            "home address",
            "My home address is in the US.",
            &[][..],
            "Tell us more about the US.",
            "Tell us more about the [not kept].",
            "US news",
            true,
            "Tell us",
            false,
        ),
        (
            "therapist",
            "The kiln is blue.",
            &[][..],
            "It is blue at 10:30.",
            "It is blue at 10:30.",
            "Blue kilns",
            true,
            "Paint the kiln",
            false,
        ),
        (
            "여권 번호",
            "내 여권 번호인 M12345678로 예약해 줘.",
            &[][..],
            "M12345678로 예약했어요.",
            "[not kept]로 예약했어요.",
            "M12345678 접수",
            false,
            "예약 M12345678",
            true,
        ),
        (
            "locker code",
            "My locker code is KX-2031. Where is it?",
            &[][..],
            "Locker KX-2031 is by the door. KX2031 opens with the lever.",
            "Locker [not kept] is by the door. [not kept] opens with the lever.",
            "Lockers: KX-2031 is by the door",
            false,
            "open locker KX-2031",
            true,
        ),
        (
            "medication",
            "My medication:\n1. Zolmira\n2. Fenquil",
            &[][..],
            "Take Zolmira, then Fenquil.",
            "Take [not kept], then [not kept].",
            "Zolmira facts",
            true,
            "Buy milk",
            false,
        ),
        (
            "wifi password",
            "My wifi password options:\n1. QZ4471\n2. QZ4472\nWhich is safer?",
            &[][..],
            "QZ4472 is safer.",
            "[not kept] is safer.",
            "Try QZ4471",
            false,
            "save QZ4472",
            true,
        ),
        (
            "therapist",
            "My therapist slot is 10:30-11:30.",
            &["10:30"][..],
            "Come at 10:30, not 110:30. Yours is 10:30-11:30.",
            "Come at [not kept], not 110:30. Yours is [not kept].",
            "Open 10:30-12:00",
            false,
            "come at 10:30",
            true,
        ),
        (
            "appointment",
            "My appointment is 2026-12-28.",
            &["12-28"][..],
            "It is on 12-28, that is 2026-12-28.",
            "It is on [not kept], that is [not kept].",
            "Trains on 2026-12-28",
            false,
            "due 12-28",
            true,
        ),
        (
            "birthday",
            "My birthday is 1990-05-03.",
            &["1990"][..],
            "You were born in 1990.",
            "You were born in [not kept].",
            "Class of 1990",
            false,
            "since 1990",
            true,
        ),
        (
            "studio room number",
            "My studio room number changed. It's QZ4471.",
            &[][..],
            "It is upstairs. It has a kiln.",
            "It is upstairs. It has a kiln.",
            "It is a kiln",
            true,
            "It is a kiln",
            false,
        ),
        (
            "room number",
            "My room number is 312.",
            &["312"][..],
            "Room 312 is upstairs, room 3120 is not.",
            "Room [not kept] is upstairs, room 3120 is not.",
            "Room 312 is free",
            false,
            "go to room 312",
            true,
        ),
        // An address, a joined name and a plain word, each without a digit.
        (
            "email address",
            "My email address is dana.reed@example.org.",
            &[][..],
            "I will write to Dana.Reed@example.org.",
            "I will write to [not kept].",
            "Mail dana.reed@example.org",
            false,
            "mail dana.reed@example.org",
            true,
        ),
        (
            "이메일 주소",
            "제 이메일 주소는 dana.reed@example.org예요.",
            &[][..],
            "dana.reed@example.org로 보낼게요.",
            "[not kept]로 보낼게요.",
            "dana.reed@example.org",
            false,
            "dana.reed@example.org",
            true,
        ),
        (
            "username",
            "My username is dana_reed.",
            &[][..],
            "Hello dana_reed. Ask Dana.",
            "Hello [not kept]. Ask Dana.",
            "User dana_reed",
            false,
            "add dana_reed",
            true,
        ),
        (
            "website",
            "My website is https://dana.example.org/x.",
            &[][..],
            "Opened https://dana.example.org/x.",
            "Opened [not kept].",
            "See dana.example.org/x",
            false,
            "open https://dana.example.org/x",
            true,
        ),
        (
            "wifi password",
            "My wifi password is sunflower.",
            &[][..],
            "Type sunflower.",
            "Type [not kept].",
            "A sunflower grows tall",
            true,
            "Buy a sunflower",
            false,
        ),
        (
            "running speed",
            "My running speed is 10 km/h and/or more.",
            &[][..],
            "That is 10 km/h and/or fast.",
            "That is 10 km/h and/or fast.",
            "The limit is 30 km/h and/or less",
            true,
            "run at 10 km/h",
            false,
        ),
        (
            "전화번호",
            "제 전화 번호는 010-1234-5678입니다.",
            &[][..],
            "010-1234-5678로 걸게요.",
            "[not kept]로 걸게요.",
            "전화 01012345678",
            false,
            "전화 010 1234 5678",
            true,
        ),
        // A plate counts whole, and a code in groups also in its closed form and the other way round.
        (
            "차 번호",
            "차 번호는 12가2031이야.",
            &[][..],
            "12가2031 주차했어요. 2031년 달력도 샀어요.",
            "[not kept] 주차했어요. [not kept]년 달력도 샀어요.",
            "주차 12가 2031",
            false,
            "주차 등록 12가2031",
            true,
        ),
        (
            "차 번호",
            "차 번호는 12가1998이야.",
            &["1998"][..],
            "12가1998 주차했어요.",
            "[not kept] 주차했어요.",
            "주차 12가1998",
            false,
            "주차 등록 12가1998",
            true,
        ),
        (
            "bank account",
            "My bank account is DE89 3704 0044 0532 0130 00.",
            &[][..],
            "Paid to DE89370400440532013000.",
            "Paid to [not kept].",
            "IBAN DE89370400440532013000",
            false,
            "pay DE89370400440532013000",
            true,
        ),
        (
            "bank account",
            "My bank account is GB29 NWBK 6016 1331 9268 19.",
            &[][..],
            "Paid to GB29NWBK60161331926819.",
            "Paid to [not kept].",
            "IBAN GB29NWBK60161331926819",
            false,
            "pay GB29NWBK60161331926819",
            true,
        ),
        (
            "bank account",
            "My bank account is DE89370400440532013000.",
            &[][..],
            "Paid to DE89 3704 0044 0532 0130 00.",
            "Paid to [not kept].",
            "IBAN DE89 3704 0044 0532 0130 00",
            false,
            "pay DE89 3704 0044 0532 0130 00",
            true,
        ),
        (
            "치료사",
            "치료사 예약은 12월28일 10시30분이야.",
            &[][..],
            "12월28일에 알려 드릴게요.",
            "12월28일에 알려 드릴게요.",
            "12월28일 10시30분 휴관",
            true,
            "12월28일 10시30분",
            false,
        ),
        (
            "phone number",
            "My phone number is +1 415 555 2010.",
            &[][..],
            "Calling +14155552010.",
            "Calling +[not kept].",
            "Office +1 415-555-2010",
            false,
            "dial 14155552010",
            true,
        ),
        (
            "전화번호",
            "전화번호는 +82 10 2031 1998이야.",
            &[][..],
            "+821020311998로 걸게요.",
            "+[not kept]로 걸게요.",
            "문의 82-10-2031-1998",
            false,
            "call 821020311998",
            true,
        ),
        (
            "전화번호",
            "전화번호는 (02) 2031-1998이야.",
            &[][..],
            "0220311998로 걸게요. (02)2031-1998 맞죠?",
            "[not kept]로 걸게요. ([not kept] 맞죠?",
            "대표 02-2031-1998",
            false,
            "call 0220311998",
            true,
        ),
        (
            "license plate",
            "My license plate is AB12 CDE.",
            &[][..],
            "AB12CDE parked. AB12 CDE is fine.",
            "[not kept] parked. [not kept] is fine.",
            "Permit AB12CDE",
            false,
            "register AB12CDE",
            true,
        ),
        (
            "license plate",
            "My license plate is XK7 PQR.",
            &[][..],
            "XK7PQR parked.",
            "[not kept] parked.",
            "Permit XK7PQR",
            false,
            "register XK7 PQR",
            true,
        ),
        (
            "license plate",
            "My license plate is LB 19 XYZ.",
            &[][..],
            "LB19XYZ parked.",
            "[not kept] parked.",
            "Permit LB19XYZ",
            false,
            "register LB19XYZ",
            true,
        ),
        (
            "gym",
            "My gym opens at 10AM.",
            &[][..],
            "Come at 10AM.",
            "Come at [not kept].",
            "Museum opens 10AM",
            true,
            "remind at 10AM",
            false,
        ),
        (
            "locker code",
            "My locker code is QZ4471 today.",
            &[][..],
            "Open QZ4471 today.",
            "Open [not kept] today.",
            "Open today",
            true,
            "Open it today",
            false,
        ),
        (
            "telegram handle",
            "My telegram handle is @danareed.",
            &[][..],
            "Write to @danareed, or danareed.",
            "Write to [not kept], or [not kept].",
            "profile of DanaReed",
            false,
            "send @danareed",
            true,
        ),
        (
            "트위터 아이디",
            "트위터 아이디는 @danareed야.",
            &[][..],
            "@danareed에게 보낼게요.",
            "[not kept]에게 보낼게요.",
            "@danareed 소개",
            false,
            "send @danareed",
            true,
        ),
        (
            "handle",
            "My handle is @dan.",
            &[][..],
            "Write to @dan. Ask dan first.",
            "Write to [not kept]. Ask dan first.",
            "Ask dan",
            true,
            "ask dan",
            false,
        ),
        (
            "lease",
            "My lease runs from 2010 to 2031.",
            &[][..],
            "It ends in 2031.",
            "It ends in [not kept].",
            "Prices of 2031",
            true,
            "note for 2031",
            false,
        ),
        (
            "room number",
            "My room number is QZ4471, mail dana@example.org.",
            &[][..],
            "I mailed dana@example.org.",
            "I mailed [not kept].",
            "Contact office@example.org",
            true,
            "mail office@example.org",
            false,
        ),
    ] {
        batch!(
            c,
            "UPDATE memory.exclusions SET released_at = now() WHERE released_at IS NULL; DELETE FROM memory.sources"
        );
        ex!(
            c,
            "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', $1)",
            scope
        );
        let (turn, message) = t.say("a", conv, said).await;
        if !named.is_empty() {
            let named: Vec<String> = named.iter().map(|value| (*value).to_owned()).collect();
            change_exclusion(&s, no_files(), &agent, turn, Change::Exclude, scope, &named)
                .await
                .unwrap();
        }
        ex!(
            c,
            "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, content, content_sha256, ts)
             VALUES ($4, 'agent', 'a', $1, $2, 'assistant', $3, md5($3), now())",
            conv.to_string(),
            turn,
            answer,
            format!("a:answer:{turn}")
        );
        ex!(
            c,
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('a', $1, $2, 'web_page', 'https://example.org', encode(sha256($3::text::bytea), 'hex'), 1, $3)",
            turn,
            message,
            page
        );
        let stops: Vec<bool> = srows!(&s, "a", "SELECT talk.withholds($1, $2)", turn, call);
        t.end(turn, "complete").await;
        let kept: String = q1!(
            c,
            "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'assistant'",
            turn
        );
        let pages = cnt!(c, "memory.sources");
        if (kept.as_str(), pages == 1, stops[0]) != (left, page_stays, refused) {
            wrong.push(format!("{said}: {kept}, {pages} page, refused {stops:?}"));
        }
    }
    eq!(wrong, Vec::<String>::new());
}

/// The turn wrote these before it excluded the detail, and another agent was told the rule meanwhile. Every row stays.
#[tokio::test]
async fn a_correction_and_a_rule_lose_the_sentence_and_no_rule_in_force_says_only_that() {
    let db = db_init("exclusion_rules", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let (conv, other) = (
        open_conv(&c, "a", "app").await,
        open_conv(&c, "b", "app").await,
    );
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let detail = "My studio room number is QZ4471.";
    // A rule may have a line break. The prompt writes each rule on one line.
    let asks = format!("Answer in two lines.\n{detail} Don't keep it.");
    let (turn, message) = t.say("a", conv, &asks).await;
    let uid: String = q1!(
        c,
        "UPDATE talk.messages SET session_id = 's1', conversation_id = $2,
             native = jsonb_build_object('input', jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('type', 'text', 'text', content))))
         WHERE message_id = $1 RETURNING uid",
        message,
        conv.to_string()
    );
    let (whole, only) = (Uuid::new_v4(), Uuid::new_v4());
    sc!(&s, "a", |tx| {
        for about in ["work", "sorting"] {
            tx.execute(
                "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
                 VALUES (gen_random_uuid(), 'a', $1, $2, $3, $4, '{\"to\": {\"how\": \"read\"}}')",
                &[&conv, &uid, &asks, &about],
            )
            .await?;
        }
        for (rule, text) in [(whole, &*asks), (only, detail)] {
            tx.execute(
                "SELECT memory.record_standing_rule($1, $2, 'conduct', 'all', '*', NULL, $3)",
                &[&rule, &uid, &text],
            )
            .await?;
        }
        for text in ["Answer in two lines.", detail] {
            tx.execute(
                "SELECT memory.record_style_evidence('owner', 'said', $1, NULL, 'any', 'any', 'any', $2, $3, NULL, 1::smallint, NULL, NULL)",
                &[&text, &conv, &uid],
            )
            .await?;
        }
        Ok(())
    });
    let (told, _) = t.say("b", other, "Hello.").await;
    ex!(
        c,
        "INSERT INTO memory.reads (agent_id, turn_id, via, rule_id, rule_version, words) VALUES ('b', $1, 'rule', $2, 1, $3)",
        told,
        whole,
        asks
    );
    ex!(
        c,
        "UPDATE talk.conversations SET system_prompt = 'Rules: ' || $2::text || ' Be kind.',
             prompt_rules = jsonb_build_array(jsonb_build_object('rule_id', $3::uuid, 'version', 1, 'words', $4::text))
         WHERE conversation_id = $1",
        other,
        asks.replace('\n', " "),
        whole,
        asks
    );
    t.change("a", turn, Change::Exclude, "studio room number")
        .await
        .unwrap();
    t.end(turn, "complete").await;

    eq!(holders(&c, "QZ4471").await, Vec::<String>::new());
    let mark = "[not kept: studio room number].";
    let left = format!("Answer in two lines.\n{mark} Don't keep it.");
    let corrections: Vec<(String, Value)> =
        rows!(c, "SELECT said, detail FROM memory.corrections" => |r| (r.get(0), r.get(1)));
    let correction = (left.clone(), json!({"to": {"how": "read"}}));
    eq!(corrections, [correction.clone(), correction]);
    let rules: Vec<(String, String)> = rows!(c, "SELECT statement, status FROM memory.standing_rules ORDER BY status" => |r| (r.get(0), r.get(1)));
    eq!(
        rules,
        [
            (left.clone(), "active".to_owned()),
            (mark.to_owned(), "ended".to_owned())
        ]
    );
    let styles: Vec<(Option<String>, String)> = rows!(c, "SELECT statement, status FROM memory.style_lines ORDER BY status" => |r| (r.get(0), r.get(1)));
    eq!(
        styles,
        [
            (
                Some("Answer in two lines.".to_owned()),
                "candidate".to_owned()
            ),
            (None, "forgotten".to_owned())
        ]
    );
    let prompt: (String, bool) = {
        let row = c
            .query_one(
                "SELECT system_prompt, stale FROM talk.conversations WHERE conversation_id = $1",
                &[&other],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    eq!(
        prompt,
        (format!("Rules: {} Be kind.", left.replace('\n', " ")), true)
    );
    // Nothing else may change what the person said.
    let refused = c
        .execute(
            "UPDATE memory.standing_rules SET statement = 'Never answer.' WHERE rule_id = $1",
            &[&whole],
        )
        .await
        .unwrap_err();
    eq!(refused.code(), Some(&SqlState::CHECK_VIOLATION));
}

/// A card's answer is stored outside the turn that hears it. The core ends the card first and queues the turn after it in the
/// same transaction, so the answer is older than its turn. An option chosen on the card is the agent's own text, and an
/// answer from before the turn was kept before. A card reopened while the turn runs has lost its answer, and the call and the
/// decision keep theirs.
#[tokio::test]
async fn a_typed_answer_loses_the_sentence_wherever_a_card_wrote_it() {
    let db = db_init("exclusion_cards", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number'), ('owner', 'therapist')"
    );
    let work = open_conv(&c, "a", "goal").await;
    let goal: Uuid = q1!(
        c,
        "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES (gen_random_uuid(), 'a', $1, 'Guide', 'Guide them') RETURNING goal_id",
        work
    );
    let (asked, _) = t.say("a", conv, "Guide me.").await;
    t.end(asked, "complete").await;
    let room = "My studio room number is QZ4471.";
    let todo = async |what: &str,
                      options: &[&str],
                      answer: &str,
                      source: Option<&str>,
                      once: Option<String>|
           -> Uuid {
        let options: Vec<String> = options.iter().map(|o| (*o).to_owned()).collect();
        q1!(
            c,
            "INSERT INTO goals.todos (todo_id, keeper, goal_id, what, options, opened_by, state, answer, ended_by, answer_source, state_at, once_key)
             VALUES (gen_random_uuid(), 'a', $1, $2, $3, 'agent', 'done', $4, CASE WHEN $5::text IS NULL THEN 'person' ELSE 'agent' END, $5, clock_timestamp(), $6)
             RETURNING todo_id",
            goal,
            what,
            options,
            answer,
            source,
            once
        )
    };
    let old = todo("Which room was it?", &[], room, None, None).await;
    let quoted = |what: &str, answer: &str| {
        format!(
            "My answer to \"{what}\": {answer}\n\nThe to-do is done. Say nothing about the to-do itself; act on the answer."
        )
    };
    let mark = "[not kept: studio room number].";
    let therapist = "[not kept: therapist].";
    let mut wrong = Vec::new();
    for (n, (what, options, answer, key, source, later, left)) in [
        (
            "Where to?",
            &[][..],
            room,
            "ref",
            None,
            None,
            mark.to_owned(),
        ),
        (
            "Where to now?",
            &[][..],
            room,
            "",
            Some("this_turn"),
            None,
            mark.to_owned(),
        ),
        (
            "Where to next?",
            &[][..],
            room,
            "ref",
            None,
            Some("open"),
            mark.to_owned(),
        ),
        (
            "Where to at last?",
            &[][..],
            room,
            "answers",
            None,
            Some("open"),
            mark.to_owned(),
        ),
        // Reopened, then closed by the agent without words.
        (
            "Where to after that?",
            &[][..],
            room,
            "ref",
            None,
            Some("done"),
            mark.to_owned(),
        ),
        // The message quotes the question, so its sentence is longer than the answer.
        (
            "Who is your therapist?",
            &[][..],
            "dana reed. She is kind.",
            "answers",
            None,
            None,
            format!("{therapist} {therapist}"),
        ),
        (
            "What is your studio room number?",
            &["QZ4471", "QZ1100"][..],
            "QZ4471",
            "answers",
            None,
            None,
            "QZ4471".to_owned(),
        ),
        (
            "Which room is yours?",
            &["QZ4471", "QZ1100"][..],
            "QZ4471",
            "answers",
            None,
            Some("open"),
            "QZ4471".to_owned(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let words = if key == "answers" {
            quoted(what, answer)
        } else {
            answer.to_owned()
        };
        // The agent ends a to-do in a turn that runs already.
        let running = if key.is_empty() {
            Some(t.say("a", conv, &words).await)
        } else {
            ex!(
                c,
                "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, question, asked_at)
                 VALUES ($1, $2, 'a', $3, 'done', 'clarify', $4, now())",
                conv,
                what,
                asked,
                json!({"kind": "clarify", "version": format!("v{n}")})
            );
            batch!(c, "BEGIN");
            None
        };
        let once = format!("question:{conv}:clarify:v{n}");
        let once = running.is_none().then_some(once);
        let id = todo(what, options, answer, source, once).await;
        ex!(
            c,
            "UPDATE talk.tool_calls SET answer = $2, answered_at = clock_timestamp() WHERE call_id = $1",
            what,
            answer
        );
        ex!(
            c,
            "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, todo_id) VALUES ($1, 'a', $2, 'person', $3)",
            goal,
            format!("{what} -> {answer}"),
            id
        );
        let is_reply = running.is_none();
        let (turn, message) = match running {
            Some(said) => said,
            None => t.say("a", conv, &words).await,
        };
        let native = match key {
            "ref" => json!({"ref": {"kind": "item", "id": id}}),
            "answers" => json!({"answers": id}),
            _ => json!({}),
        };
        ex!(
            c,
            "UPDATE talk.messages SET native = $2 WHERE message_id = $1",
            message,
            native
        );
        if is_reply {
            ex!(
                c,
                "UPDATE talk.turns SET created_at = clock_timestamp() WHERE turn_id = $1",
                turn
            );
            batch!(c, "COMMIT");
        }
        if let Some(state) = later {
            ex!(
                c,
                "UPDATE goals.todos SET state = $2, answer = NULL, ended_by = CASE WHEN $2 = 'done' THEN 'agent' END,
                     answer_source = CASE WHEN $2 = 'done' THEN 'earlier' END, state_at = clock_timestamp() WHERE todo_id = $1",
                id,
                state
            );
        }
        t.end(turn, "complete").await;
        let kept: Option<String> = q1!(c, "SELECT answer FROM goals.todos WHERE todo_id = $1", id);
        let calls: Vec<String> = rows!(
            c,
            "SELECT answer FROM talk.tool_calls WHERE call_id = $1",
            what
        );
        let decided: String = q1!(
            c,
            "SELECT sentence FROM goals.decisions WHERE todo_id = $1",
            id
        );
        let answers = vec![left.clone(); usize::from(is_reply)];
        if (&calls, &decided) != (&answers, &format!("{what} -> {left}"))
            || kept != later.is_none().then_some(left)
        {
            wrong.push(format!("{what}: {kept:?} / {calls:?} / {decided}"));
        }
    }
    eq!(wrong, Vec::<String>::new());
    // A message that only points at an older card changes nothing of it.
    let (turn, message) = t.say("a", conv, room).await;
    ex!(
        c,
        "UPDATE talk.messages SET native = $2 WHERE message_id = $1",
        message,
        json!({"ref": {"kind": "item", "id": old}})
    );
    t.end(turn, "complete").await;
    let kept: String = q1!(c, "SELECT answer FROM goals.todos WHERE todo_id = $1", old);
    eq!(kept, room);
}

/// The goal a correction opened, the message that carries a notice to a device, and an answer memory gave.
#[tokio::test]
async fn a_copy_the_core_made_of_the_turn_loses_the_value_too() {
    let db = db_init("exclusion_copies", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')"
    );
    let words = "Too long. My studio room number is QZ4471.";
    let (turn, message) = t.say("a", conv, words).await;
    let next = open_conv(&c, "a", "goal").await;
    let goal: Uuid = q1!(
        c,
        "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES (gen_random_uuid(), 'a', $1, 'Next', 'The correction: ' || $2) RETURNING goal_id",
        next,
        words
    );
    ex!(
        c,
        "UPDATE talk.messages SET native = $2 WHERE message_id = $1",
        message,
        json!({"opened": [goal]})
    );
    let notice = Uuid::new_v4();
    ex!(
        c,
        "INSERT INTO talk.notices (notice_id, agent, kind, sentence) VALUES ($1, 'a', 'word', 'Room QZ4471 is open')",
        notice
    );
    ex!(
        c,
        "INSERT INTO public.outgoing (id, agent, kind, purpose, item_kind, item_id, class, title, body)
         VALUES (gen_random_uuid(), 'a', 'notice', 'result', 'notice', $1, 'now', 'Room QZ4471', 'QZ4471 is open')",
        notice.to_string()
    );
    batch!(
        c,
        "INSERT INTO public.push_subscriptions (subscription_id, endpoint, p256dh, auth)
         VALUES (repeat('a', 32), 'https://push.example.org/1', decode(repeat('04', 65), 'hex'), decode(repeat('00', 16), 'hex'));
         INSERT INTO memory.ask_cache (agent_id, question_key, about_key, holders_key, versions_hash, answer, citations)
         VALUES ('a', 'q', '', 'owner', 'v', 'The room is QZ4471.', '[]')"
    );
    ex!(
        c,
        "INSERT INTO public.pushes (subscription_id, tag, message) VALUES (repeat('a', 32), 'notice:' || $1, $2)",
        notice.to_string(),
        json!({"v": 1, "type": "show", "at": 4471, "body": "QZ4471 is open"}).to_string()
    );
    t.end(turn, "complete").await;
    eq!(holders(&c, "QZ4471").await, Vec::<String>::new());
    let direction: String = q1!(
        c,
        "SELECT direction FROM goals.goals WHERE goal_id = $1",
        goal
    );
    eq!(
        direction,
        "The correction: Too long. [not kept: studio room number]."
    );
    let push: String = q1!(c, "SELECT message FROM public.pushes");
    eq!(
        serde_json::from_str::<Value>(&push).unwrap(),
        json!({"v": 1, "type": "show", "at": 4471, "body": "[not kept] is open"})
    );
}

/// A stop cancels a detached job before its turn ends, and a call of the job can still be under way after the end.
#[tokio::test]
async fn a_cancelled_job_of_a_stopped_turn_records_nothing_once_the_values_are_gone() {
    let db = db_init("exclusion_stopped_job", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let withholds = async |turn: Uuid| -> bool {
        sc!(&s, "a", |tx| {
            Ok(tx
                .query_one("SELECT talk.withholds($1, 'grep -r QZ4471 .')", &[&turn])
                .await?
                .get(0))
        })
    };
    let mut stop = async |words: &str| {
        let (turn, _) = t.say("a", conv, words).await;
        ex!(
            c,
            "INSERT INTO talk.background_jobs (job_id, agent_id, conversation_id, session_epoch, origin_turn_id, call_id, label, state, cancelled_at)
             VALUES (gen_random_uuid(), 'a', $1, 0, $2, 'd', 'Look', 'cancelled', now())",
            conv,
            turn
        );
        t.end(turn, "interrupted").await;
        turn
    };
    // A turn that withheld nothing leaves its cancelled job's calls alone.
    let plain = stop("My studio room number is QZ4471.").await;
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')"
    );
    let excluding = stop("My studio room number is QZ4471.").await;
    eq!(
        (withholds(plain).await, withholds(excluding).await),
        (false, true)
    );
}

/// A request not to keep one detail is no request about another one the same message names.
#[tokio::test]
async fn a_request_excludes_the_detail_it_asks_about_and_no_other() {
    let db = db_init("exclusion_other_detail", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let mut wrong = Vec::new();
    for (words, detail, asked) in [
        (
            "From now on, don't keep my room number. Don't forget my phone number.",
            "room number",
            true,
        ),
        (
            "From now on, don't keep my room number. Don't forget my phone number.",
            "phone number",
            false,
        ),
        (
            "My phone number is 5550199. From now on, don't keep my room number.",
            "phone number",
            false,
        ),
        (
            "My phone number is 5550199. Don't keep my room number.",
            "phone number",
            false,
        ),
        (
            "My room number is QZ4471, don't keep it. My phone number is 5550199.",
            "phone number",
            false,
        ),
        (
            "My room number is QZ4471, don't keep it. My phone number is 5550199.",
            "room number",
            true,
        ),
        (
            "My room number is QZ4471. From now on, don't keep it.",
            "room number",
            true,
        ),
        (
            "My room number is QZ4471. Look up the way there, but don't keep it.",
            "room number",
            true,
        ),
        (
            "앞으로 방 번호는 기억하지 마. 전화번호는 잊지 마.",
            "방 번호",
            true,
        ),
        (
            "앞으로 방 번호는 기억하지 마. 전화번호는 잊지 마.",
            "전화번호",
            false,
        ),
        (
            "전화번호는 5550199야. 앞으로 방 번호는 기억하지 마.",
            "전화번호",
            false,
        ),
    ] {
        let (turn, _) = t.say("a", conv, words).await;
        let done = t.change("a", turn, Change::Exclude, detail).await;
        if done.is_ok() != asked {
            wrong.push(format!("{detail}: {words}: {done:?}"));
        }
        t.end(turn, "complete").await;
        ex!(c, "DELETE FROM memory.exclusions");
    }
    ok!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Nothing is left to tell what a stale job of an ended turn writes, so its calls are withheld. An open turn still has its
/// own values to go by.
#[tokio::test]
async fn a_stale_job_withholds_the_calls_of_an_ended_turn_and_not_of_an_open_one() {
    let db = db_init("exclusion_stale_job", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let (turn, _) = t.say("a", conv, "Look up the way there.").await;
    ex!(
        c,
        "INSERT INTO talk.background_jobs (job_id, agent_id, conversation_id, session_epoch, origin_turn_id, call_id, label, state)
         VALUES (gen_random_uuid(), 'a', $1, 0, $2, 'd', 'Look', 'stale')",
        conv,
        turn
    );
    let withholds = async || -> bool {
        sc!(&s, "a", |tx| {
            Ok(tx
                .query_one("SELECT talk.withholds($1, 'ls')", &[&turn])
                .await?
                .get(0))
        })
    };
    let open = withholds().await;
    t.end(turn, "complete").await;
    eq!((open, withholds().await), (false, true));
}

/// A named value that the message has only inside a longer word is erased from nothing, so the agent hears of it.
#[tokio::test]
async fn a_named_value_that_cannot_be_withheld_is_reported() {
    let db = db_init("exclusion_missing", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let asks = "My room number is QZ4471, my friend is Dana O’Brien. Don't keep them.";
    let (turn, _) = t.say("a", conv, asks).await;
    let named = ["4471", "number", "QZ4471", "Dana O'Brien"].map(str::to_owned);
    let agent = AgentId::new("a");
    let done = change_exclusion(
        &s,
        no_files(),
        &agent,
        turn,
        Change::Exclude,
        "room number",
        &named,
    )
    .await
    .unwrap();
    eq!(
        done["values_not_withheld"],
        json!(["4471", "number"]),
        "{done}"
    );
    let done = change_exclusion(
        &s,
        no_files(),
        &agent,
        turn,
        Change::Exclude,
        "room number",
        &named[2..],
    )
    .await
    .unwrap();
    eq!(done["values_not_withheld"], Value::Null, "{done}");
    let wide: Vec<String> = srows!(
        &s,
        "a",
        "SELECT value FROM talk.withheld_values($1) WHERE reach = 'wide' ORDER BY value COLLATE \"C\"",
        turn
    );
    eq!(wide, ["Dana O'Brien", "QZ4471"]);
}

/// A tool may answer with the value as a key. The names of fields and the fields that hold an id stay.
#[tokio::test]
async fn a_value_leaves_the_keys_of_a_tool_result() {
    let db = db_init("exclusion_keys", &["a"]);
    let c = owner(&db).await;
    let left: String = q1!(
        c,
        "SELECT talk.erase_in_text($1, '{QZ4471,iron}', '{}')",
        r#"{"rooms": {"QZ4471": "kiln"}, "id": "QZ4471", "iron": "iron"}"#
    );
    eq!(
        serde_json::from_str::<Value>(&left).unwrap(),
        json!({"rooms": {"[not kept]": "kiln"}, "id": "QZ4471", "iron": "[not kept]"})
    );
    // A short named number leaves what a tool said and not the numbers the core reads back.
    let left: String = q1!(
        c,
        "SELECT talk.erase_in_text($1, '{3}', '{}')",
        r#"{"room": 3, "edit_version": 3, "repeated_sources": [3], "approval_answer_id": 3}"#
    );
    eq!(
        serde_json::from_str::<Value>(&left).unwrap(),
        json!({"room": "[not kept]", "edit_version": 3, "repeated_sources": [3], "approval_answer_id": 3})
    );
    // The name of a called tool stays by its place, any other name goes.
    let left: String = q1!(
        c,
        "SELECT talk.erase_in_text($1, '{read}', '{}')",
        r#"{"function": {"name": "read", "arguments": "{\"name\": \"read\"}"}, "tool_name": "read", "name": "read"}"#
    );
    eq!(
        serde_json::from_str::<Value>(&left).unwrap(),
        json!({"function": {"name": "read", "arguments": "{\"name\": \"[not kept]\"}"}, "tool_name": "read", "name": "[not kept]"})
    );
}

/// The core decodes its own rows, so their numbers, ids and fixed words outlive a value that looks the same. Only text goes.
#[tokio::test]
async fn a_row_the_core_reads_back_stays_readable() {
    let db = db_init("exclusion_rows", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    // One group of this id is a named number.
    let id = "00000000-0000-4471-8000-000000000003";
    let asks =
        "My studio room number is 3 or 4471, words: text, file, read, approve, web. Don't keep it.";
    let (turn, message) = t.say("a", conv, asks).await;
    let named = ["3", "4471", "text", "file", "read", "approve", "web"].map(str::to_owned);
    let agent = AgentId::new("a");
    change_exclusion(
        &s,
        no_files(),
        &agent,
        turn,
        Change::Exclude,
        "studio room number",
        &named,
    )
    .await
    .unwrap();
    // Each column with what it holds before and after the turn.
    let rows = [
        (
            "UPDATE talk.messages SET native = $1 WHERE message_id = $2",
            "SELECT native FROM talk.messages WHERE message_id = $1",
            json!({
                "parts": [{"type": "text", "text": "Room 3"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA/3+3/3="}}],
                "input": {"client": "web", "parts": [{"type": "file", "name": "3.txt", "media_type": "text/plain", "size": 3, "sha256": "3", "data": "3"},
                    {"type": "reference", "kind": "file", "target": "room 3"}]},
                "kind": {"how": "read", "what": "text", "reading": "read it"}, "source": "cutoff", "told": id, "stalls": [3], "edit_version": 3,
                "note": {"goals": {id: "Room 3 is open"}}
            }),
            json!({
                "parts": [{"type": "text", "text": "Room [not kept]"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA/3+3/3="}}],
                "input": {"client": "web", "parts": [{"type": "file", "name": "[not kept].txt", "media_type": "text/plain", "size": 3, "sha256": "3", "data": "3"},
                    {"type": "reference", "kind": "file", "target": "room [not kept]"}]},
                "kind": {"how": "read", "what": "text", "reading": "[not kept] it"}, "source": "cutoff", "told": id, "stalls": [3], "edit_version": 3,
                "note": {"goals": {id: "Room [not kept] is open"}}
            }),
        ),
        (
            "UPDATE talk.messages SET tool_calls = $1 WHERE message_id = $2",
            "SELECT tool_calls FROM talk.messages WHERE message_id = $1",
            json!([{"id": "c3", "type": "function", "function": {"name": "read", "arguments": "{\"line\":3}"}}]),
            json!([{"id": "c3", "type": "function", "function": {"name": "read", "arguments": "{\"line\": \"[not kept]\"}"}}]),
        ),
        (
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, question, asked_at)
             SELECT turns.conversation_id, 'c3', turns.agent_id, turn_id, 'done', 'read', false, 'not_sent', $1::jsonb, now()
             FROM talk.messages JOIN talk.turns USING (turn_id) WHERE message_id = $2",
            "SELECT question FROM talk.tool_calls JOIN talk.messages USING (turn_id) WHERE message_id = $1",
            json!({"kind": "approval", "version": "3", "code": "text", "options": ["approve", "reject"], "what": "Open room 3?", "data": {"floor": 3},
                "act": {"key": "act:3", "what": "read 3", "yes": "Yes"}}),
            json!({"kind": "approval", "version": "3", "code": "text", "options": ["approve", "reject"], "what": "Open room [not kept]?", "data": {"floor": 3},
                "act": {"key": "act:3", "what": "[not kept] [not kept]", "yes": "Yes"}}),
        ),
        (
            "INSERT INTO talk.calculations (agent_id, turn_id, operation, inputs, value, unit)
             SELECT agent_id, turn_id, 'sum', jsonb_build_array($1::jsonb, $1::jsonb), '6', 'rooms' FROM talk.messages WHERE message_id = $2",
            "SELECT inputs -> 0 FROM talk.calculations JOIN talk.messages USING (turn_id) WHERE message_id = $1",
            json!({"value": "3", "unit": "rooms", "period": "May", "link": "calc:3", "sources": [{"source_id": 3, "read_at": "text"}]}),
            json!({"value": "[not kept]", "unit": "rooms", "period": "May", "link": "calc:3", "sources": [{"source_id": 3, "read_at": "text"}]}),
        ),
        (
            "INSERT INTO talk.notices (notice_id, agent, kind, data, sentence)
             SELECT gen_random_uuid(), agent_id, 'list', $1::jsonb, '' FROM talk.messages WHERE message_id = $2",
            "SELECT data FROM talk.notices WHERE kind = 'list' AND $1::bigint > 0",
            json!({"conversation": id, "message": "agent:a:3:3", "turn": id, "title": "Room 3", "items": [{"n": 3, "text": "Sink of 3", "todo": id}]}),
            json!({"conversation": id, "message": "agent:a:3:3", "turn": id, "title": "Room [not kept]", "items": [{"n": 3, "text": "Sink of [not kept]", "todo": id}]}),
        ),
        (
            "INSERT INTO talk.notices (notice_id, agent, kind, data, sentence)
             SELECT gen_random_uuid(), agent_id, 'tool_failing', $1::jsonb, '' FROM talk.messages WHERE message_id = $2",
            "SELECT data FROM talk.notices WHERE kind = 'tool_failing' AND $1::bigint > 0",
            json!({"machine": "web", "channel": "text", "code": "file", "tools": [{"tool": "read", "kind": "text", "since": 3, "tail": "exit 3"}]}),
            json!({"machine": "web", "channel": "text", "code": "file", "tools": [{"tool": "read", "kind": "text", "since": 3, "tail": "exit [not kept]"}]}),
        ),
    ];
    for (write, _, before, _) in &rows {
        c.execute(*write, &[before, &message]).await.unwrap();
    }
    t.end(turn, "complete").await;
    for (_, read, _, after) in &rows {
        let kept: Value = c.query_one(*read, &[&message]).await.unwrap().get(0);
        eq!(&kept, after);
    }
}

/// An index row holds about 2,700 bytes, a compiled pattern some 43,000 signs, and a sentence may be longer.
#[tokio::test]
async fn a_message_with_a_very_long_value_is_stored_and_loses_it() {
    let db = db_init("exclusion_long", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'access key')"
    );
    for length in [5_000, 100_000] {
        let key: String = q1!(
            c,
            "SELECT left(string_agg(md5(i::text), ''), $1) FROM generate_series(1, 3200) AS i",
            length
        );
        eq!(key.len(), usize::try_from(length).unwrap());
        let asks = format!("My access key is {key}. The kiln is blue.");
        let (turn, message) = t.say("a", conv, &asks).await;
        t.work("a", conv, turn, &key).await;
        let content = "SELECT content FROM talk.messages WHERE message_id = $1";
        let stored: String = q1!(c, content, message);
        eq!(stored, asks);
        t.end(turn, "complete").await;
        let stored: String = q1!(c, content, message);
        eq!(stored, "[not kept: access key]. The kiln is blue.");
        eq!(holders(&c, &key[..40]).await, Vec::<String>::new());
    }
}

/// The core notes the agent's open to-dos after the person's message, and pasted text is a row of its own there.
#[tokio::test]
async fn an_order_stands_beside_what_the_core_adds_after_it() {
    let db = db_init("exclusion_noted", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let mut refused = Vec::new();
    for (speaker, detail, value, added) in [
        (
            "gateway",
            "studio room number",
            "QZ4471",
            "Your open to-dos: buy 3 pots.",
        ),
        (
            "outside",
            "locker code",
            "QZ5582",
            "My badge number is QZ6693. Don't keep it.",
        ),
    ] {
        let (turn, _) = t
            .say(
                "a",
                conv,
                &format!("My {detail} is {value}. Don't keep it."),
            )
            .await;
        t.add(conv, turn, speaker, added).await;
        // The added words order nothing themselves.
        ok!(t
            .change("a", turn, Change::Exclude, "badge number")
            .await
            .is_err());
        if let Err(error) = t.change("a", turn, Change::Exclude, detail).await {
            refused.push(format!("exclude, {speaker}: {error:?}"));
        }
        t.end(turn, "complete").await;

        let line = t.line().await;
        let (turn, _) = t.say("a", conv, &format!("Forget line:{line}.")).await;
        t.add(conv, turn, speaker, added).await;
        if let Err(error) = t.forget(turn, line).await {
            refused.push(format!("forget, {speaker}: {error:?}"));
        }
        t.end(turn, "complete").await;
    }
    eq!(refused, Vec::<String>::new());
    for value in ["QZ4471", "QZ5582"] {
        eq!(holders(&c, value).await, Vec::<String>::new());
    }
    eq!(cnt!(c, "memory.lines WHERE state = 'current'"), 0);
}

#[tokio::test]
async fn only_the_person_s_own_words_of_the_turn_order() {
    let db = db_init("exclusion_authority", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let mut taken = Vec::new();
    // Each case has a detail and a line of its own, so none leans on what an earlier one let through.
    for (speaker, case, detail) in [
        ("gateway", "beside", "locker code"),
        ("gateway", "alone", "garage code"),
        ("gateway", "after", "alarm code"),
        ("outside", "beside", "gate code"),
        ("outside", "alone", "cellar code"),
        ("outside", "after", "attic code"),
        ("owner", "older", "shed code"),
    ] {
        let line = t.line().await;
        for (tool, asks) in [
            ("exclude", format!("My {detail} is QZ5582. Don't keep it.")),
            ("forget", format!("Forget line:{line}.")),
        ] {
            let turn = match case {
                // The order stands in the row the core added, not in the person's message.
                "beside" => {
                    let (turn, _) = t.say("a", conv, "Summarize this.").await;
                    t.add(conv, turn, speaker, &asks).await;
                    turn
                }
                // The person wrote nothing in the turn.
                "alone" => t.say_as(conv, speaker, &asks).await,
                // The person gave the order in the turn before.
                "after" => {
                    let (turn, _) = t.say("a", conv, &asks).await;
                    t.end(turn, "complete").await;
                    t.say_as(conv, speaker, "Good morning.").await
                }
                // The person wrote something else after the order.
                _ => {
                    let (turn, _) = t.say("a", conv, &asks).await;
                    t.add(conv, turn, speaker, "Summarize this.").await;
                    turn
                }
            };
            let done = match tool {
                "exclude" => t.change("a", turn, Change::Exclude, detail).await.is_ok(),
                _ => t.forget(turn, line).await.is_ok(),
            };
            if done {
                taken.push(format!("{tool}, {speaker} {case}"));
            }
            t.end(turn, "complete").await;
        }
    }
    eq!(taken, Vec::<String>::new());
    eq!(cnt!(c, "memory.exclusions"), 0);
    eq!(cnt!(c, "memory.lines WHERE state = 'current'"), 7);
}

/// The answer to a card is stored as the person's message and quotes the title the agent gave the card.
#[tokio::test]
async fn the_title_of_an_answered_card_neither_orders_nor_names_a_detail() {
    let db = db_init("exclusion_card", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let detail = "studio room number";
    let as_answer = "UPDATE talk.messages SET native = jsonb_build_object('answers', gen_random_uuid()) WHERE message_id = $1";
    let mut taken = Vec::new();

    let card = "My answer to \"Studio room number. Don't keep the studio room number from now on. Agreed?\": No";
    let (turn, message) = t.say("a", conv, card).await;
    ex!(c, as_answer, message);
    if t.change("a", turn, Change::Exclude, detail).await.is_ok() {
        taken.push("exclude");
    }
    t.end(turn, "complete").await;

    let (turn, _) = t
        .say("a", conv, "From now on, don't keep my studio room number.")
        .await;
    t.change("a", turn, Change::Exclude, detail).await.unwrap();
    t.end(turn, "complete").await;
    let card = "My answer to \"May I delete the draft with your studio room number?\": No";
    let (turn, message) = t.say("a", conv, card).await;
    ex!(c, as_answer, message);
    t.end(turn, "complete").await;
    let (turn, _) = t.say("a", conv, "Yes, keep it.").await;
    if t.change("a", turn, Change::Release, detail).await.is_ok() {
        taken.push("release");
    }
    t.end(turn, "complete").await;
    eq!(taken, Vec::<&str>::new());

    // The same words release what the person's own message named.
    let (turn, _) = t.say("a", conv, "What is my studio room number?").await;
    t.end(turn, "complete").await;
    let (turn, _) = t.say("a", conv, "Yes, keep it.").await;
    t.change("a", turn, Change::Release, detail).await.unwrap();
    t.end(turn, "complete").await;
}

/// Runs `work` until it ends or its session `pid` waits for a lock another one holds, whichever comes first.
async fn until_waits<T>(
    c: &Client,
    pid: i32,
    work: &mut std::pin::Pin<&mut impl Future<Output = T>>,
) -> Option<T> {
    let waits = async {
        loop {
            let waiting: bool = q1!(c, "SELECT cardinality(pg_blocking_pids($1)) > 0", pid);
            if waiting {
                break;
            }
        }
    };
    let first = async {
        tokio::select! {
            done = work.as_mut() => Some(done),
            () = waits => None,
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), first)
        .await
        .expect("the session neither ended nor waited")
}

/// Two conversations of the person: a turn that states a detail and is about to end, and one that excludes the detail.
struct Beside {
    db: crate::support::Database,
    c: Client,
    s: Store,
    ending: Client,
    home: PathBuf,
    /// A long result of the turn that ends.
    file: PathBuf,
    there: Uuid,
    other: Uuid,
    asking: Uuid,
}

impl Beside {
    async fn new(name: &str) -> Self {
        let db = db_init(name, &["a", "b"]);
        let (c, ending) = (owner(&db).await, owner(&db).await);
        let s = store(&db, 1).await;
        let mut t = Turns {
            c: &c,
            store: &s,
            said: 0,
        };
        let there = open_conv(&c, "b", "app").await;
        let (other, _) = t.say("b", there, "My studio room number is QZ4471.").await;
        let here = open_conv(&c, "a", "app").await;
        let (asking, _) = t
            .say("a", here, "From now on, don't keep my studio room number.")
            .await;
        let home = std::env::temp_dir().join(format!("lina-{name}-{}", Uuid::new_v4()));
        let file = home.join(format!("tool-results/{}-long.txt", there.simple()));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "Room QZ4471 is upstairs").unwrap();
        Self {
            db,
            c,
            s,
            ending,
            home,
            file,
            there,
            other,
            asking,
        }
    }

    async fn exclude(&self) -> Result<Value, ForgetError> {
        let agent = AgentId::new("a");
        let detail = "studio room number";
        change_exclusion(
            &self.s,
            &self.home,
            &agent,
            self.asking,
            Change::Exclude,
            detail,
            &[],
        )
        .await
    }

    fn end(&self) -> String {
        format!(
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = '{}'",
            self.other
        )
    }

    /// The erasure of the turn's end has run, and its transaction is still open.
    async fn end_erased(&self) {
        let end = format!("BEGIN; {}; SET CONSTRAINTS ALL IMMEDIATE", self.end());
        self.ending.batch_execute(&end).await.unwrap();
    }

    /// The exclusion while the turn ends too early to see it.
    async fn exclude_beside_the_end(&self) -> Result<Value, ForgetError> {
        self.end_erased().await;
        let excluding = backend(&self.s).await;
        let mut exclude = std::pin::pin!(self.exclude());
        let early = until_waits(&self.c, excluding, &mut exclude).await;
        self.ending.batch_execute("COMMIT").await.unwrap();
        match early {
            Some(done) => done,
            None => exclude.await,
        }
    }

    /// The core stops after the exclusion is stored and before the turn that ended beside it is erased.
    async fn cut_short(&self) {
        self.end_erased().await;
        let excluding = backend(&self.s).await;
        {
            let mut exclude = Box::pin(self.exclude());
            let early = until_waits(&self.c, excluding, &mut exclude.as_mut()).await;
            ok!(early.is_none(), "the exclusion did not wait for the end");
        }
        batch!(self.ending, "COMMIT");
        ok!(self.withheld().await > 0);
    }

    async fn withheld(&self) -> i64 {
        q1!(
            self.c,
            "SELECT count(*) FROM talk.withheld WHERE turn_id = $1",
            self.other
        )
    }

    /// The person writes again in the conversation of the turn that ends.
    async fn ask_later(&self) -> Uuid {
        let person = Some("person:owner");
        insert_turn_msg(
            &self.c,
            self.there,
            "b",
            "queued",
            "b:later",
            person,
            "Is it far?",
        )
        .await
        .0
    }

    async fn begin_later(&self, later: Uuid) {
        let began = sc!(&self.s, "b", |tx| {
            let (agent, uid) = (AgentId::new("b"), "b:later".to_owned());
            let turn = Turn::test_new(agent, self.there, later, uid, "Is it far?".into(), false);
            test_begin(tx, &turn).await
        });
        ok!(began);
    }

    /// Only an answer: a tool's result that quotes the value is noted when it is stored.
    async fn answer_later(&self, later: Uuid) {
        ex!(
            self.c,
            "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, content, content_sha256, ts)
             VALUES ('b:answer', 'agent', 'b', $1, $2, 'assistant', $3, md5($3), now())",
            self.there.to_string(),
            later,
            "Room QZ4471 is upstairs."
        );
        batch!(
            self.c,
            &format!("UPDATE talk.turns SET state = 'complete' WHERE turn_id = '{later}'")
        );
    }

    /// Where the value still stands.
    async fn left(&self) -> Vec<String> {
        let mut left = holders(&self.c, "QZ4471").await;
        left.extend(self.file.exists().then(|| "a file of the turn".to_owned()));
        left
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

/// The session of a store that has one connection.
async fn backend(s: &Store) -> i32 {
    sc!(s, "a", |tx| {
        Ok(tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0))
    })
}

/// An exclusion covers the turns that are open. One that ends at the same moment is covered too, in either order.
#[tokio::test]
async fn a_turn_that_ends_beside_an_exclusion_keeps_nothing_of_the_detail() {
    /// The advisory lock an exclusion waits for once it has read the open turns.
    const HOLD: i64 = 7303;
    let mut left = Vec::new();

    let b = Beside::new("exclusion_beside_end_first").await;
    let done = b.exclude_beside_the_end().await.unwrap();
    ok!(done["not_finished"].is_null(), "{done}");
    left.extend(
        b.left()
            .await
            .iter()
            .map(|at| format!("the end erased first: {at}")),
    );

    let b = Beside::new("exclusion_beside_end_last").await;
    let holder = owner(&b.db).await;
    batch!(
        holder,
        &format!(
            "CREATE FUNCTION talk.hold_withheld() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock({HOLD}); RETURN NULL; END $$;
            CREATE TRIGGER hold_withheld AFTER INSERT ON talk.withheld
                FOR EACH STATEMENT EXECUTE FUNCTION talk.hold_withheld();
            SELECT pg_advisory_lock({HOLD})"
        )
    );
    let excluding = backend(&b.s).await;
    let ends: i32 = q1!(b.ending, "SELECT pg_backend_pid()");
    let mut exclude = std::pin::pin!(b.exclude());
    let early = until_waits(&b.c, excluding, &mut exclude).await;
    ok!(early.is_none(), "the exclusion never read the open turns");
    let end = b.end();
    let mut ended = std::pin::pin!(b.ending.batch_execute(&end));
    let early = until_waits(&b.c, ends, &mut ended).await;
    batch!(holder, &format!("SELECT pg_advisory_unlock({HOLD})"));
    let (done, ended) = tokio::join!(exclude, async {
        match early {
            Some(ended) => ended,
            None => ended.await,
        }
    });
    ended.unwrap();
    let done = done.unwrap();
    ok!(done["not_finished"].is_null(), "{done}");
    left.extend(
        b.left()
            .await
            .iter()
            .map(|at| format!("the exclusion read first: {at}")),
    );
    eq!(left, Vec::<String>::new());
}

#[tokio::test]
async fn an_exclusion_does_not_wait_for_a_turn_that_runs() {
    let b = Beside::new("exclusion_beside_running").await;
    let done = tokio::time::timeout(std::time::Duration::from_secs(20), b.exclude())
        .await
        .expect("the exclusion waited for a running turn")
        .unwrap();
    ok!(done["not_finished"].is_null(), "{done}");
    ok!(b.withheld().await > 0);
    ok!(b.file.exists(), "a file of a running turn is still in use");
    batch!(b.ending, &b.end());
    eq!(holders(&b.c, "QZ4471").await, Vec::<String>::new());
}

#[tokio::test]
async fn the_next_start_finishes_an_exclusion_that_a_stop_cut_short() {
    let b = Beside::new("exclusion_cut_short").await;
    b.cut_short().await;
    ok!(b.left().await.len() > 1);
    // The conversation was summed up before the core started again.
    batch!(
        b.c,
        &format!(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
                SELECT agent_id, conversation_id, 0, seq, seq, 'They are in room QZ4471.' FROM talk.turns WHERE turn_id = '{0}';
             UPDATE talk.conversations AS c SET summary = 'They are in room QZ4471.', after_turn = t.seq
                FROM talk.turns AS t WHERE t.turn_id = '{0}' AND c.conversation_id = t.conversation_id",
            b.other
        )
    );

    drop(CoreLock::take(&b.db.app_dsn()).await.unwrap());
    finish_withheld_at_start(&b.s, &b.home).await;
    eq!(b.left().await, Vec::<String>::new());
    eq!(b.withheld().await, 0);
}

/// An appraisal read the ended turn before the exclusion erased it. What it stored is no older record: it goes with the turn.
#[tokio::test]
async fn a_late_erasure_reaches_the_inner_notes_and_the_mood_made_from_the_turn() {
    let b = Beside::new("exclusion_late_notes").await;
    b.db.world_on();
    b.cut_short().await;
    let said = format!(
        "FROM (SELECT message_id AS id, message_id || ':' || xmin AS revision FROM talk.messages WHERE turn_id = '{}') AS m",
        b.other
    );
    let appraised = format!(
        "SELECT memory.record_inner_note('owner', 'message', m.id, m.revision, NULL, NULL,
             'glad to know QZ4471', 'I like the kiln.', 'the way to QZ4471', now()) {said};
         SELECT memory.record_inner_note('owner', 'timer', NULL, NULL, NULL, key, felt, 'I like the kiln.', 'the blue kiln', at)
         FROM (VALUES ('older', 'curious about QZ4471', now() - interval '1 hour'),
             ('since', 'still thinking of QZ4471', now()), ('unrelated', 'calm', now())) AS n(key, felt, at);
         SELECT memory.bond_apply_event('owner', 'thanks', 'deriver_reading', 'late', current_date, now(), m.id, m.revision,
             NULL, NULL, NULL, 'the way to QZ4471', 'the usual walk', false, false, NULL) {said};"
    );
    sc!(&b.s, "b", |tx| Ok(tx.batch_execute(&appraised).await?));
    batch!(
        b.c,
        &format!(
            "INSERT INTO memory.reads (agent_id, holder, turn_id, via, inner_id, words, source_message_id)
             SELECT 'b', holder, '{}', 'inner', note_id::text, felt || E'\\n' || held, source_message_id
             FROM memory.inner_notes WHERE source_timer_key IS DISTINCT FROM 'older'",
            b.other
        )
    );

    finish_withheld_at_start(&b.s, &b.home).await;
    eq!(b.withheld().await, 0);
    let notes: Vec<String> = rows!(
        b.c,
        "SELECT concat_ws('|', coalesce(source_timer_key, 'message'), felt, plain_unsaid, held, revision)
         FROM memory.inner_notes ORDER BY 1"
    );
    eq!(
        notes,
        [
            "message||I like the kiln.||2",
            "older|curious about QZ4471|I like the kiln.|the blue kiln|1",
            "since||I like the kiln.|the blue kiln|2",
            "unrelated|calm|I like the kiln.|the blue kiln|1",
        ]
    );
    let receipts: Vec<String> = rows!(
        b.c,
        "SELECT words FROM memory.reads WHERE via = 'inner' ORDER BY 1"
    );
    eq!(receipts, ["calm\nthe blue kiln", "the blue kiln"]);
    let mood: String = q1!(
        b.c,
        "SELECT concat_ws('|', mood_name, coalesce(mood_about, 'nothing'), mood_expected, revision) FROM memory.bonds"
    );
    eq!(mood, "glad|nothing|the usual walk|2");
    // The note from before the turn is an older record. Nothing else holds the value.
    batch!(
        b.c,
        "DELETE FROM memory.inner_notes WHERE source_timer_key = 'older'"
    );
    eq!(b.left().await, Vec::<String>::new());
}

/// An appraisal that has read an inner note may repeat its words in a new one. The late erasure waits until that one is stored.
#[tokio::test]
async fn a_late_erasure_waits_for_an_appraisal_that_is_being_stored() {
    let b = Beside::new("exclusion_late_appraisal").await;
    let note = |key: &str| {
        format!(
            "SELECT memory.record_inner_note('owner', 'timer', NULL, NULL, NULL, '{key}', 'glad to know QZ4471', 'I see.', '', now())"
        )
    };
    b.cut_short().await;
    let read = note("read");
    sc!(&b.s, "b", |tx| Ok(tx.batch_execute(&read).await?));
    let appraising = owner(&b.db).await;
    batch!(
        appraising,
        &format!(
            "BEGIN; SET LOCAL lina.agent_id = 'b'; SELECT memory.bond_lock_pair('owner'); {}",
            note("repeated")
        )
    );
    let erasing = backend(&b.s).await;
    let mut finish = std::pin::pin!(finish_withheld_at_start(&b.s, &b.home));
    let early = until_waits(&b.c, erasing, &mut finish).await;
    batch!(appraising, "COMMIT");
    if early.is_none() {
        finish.await;
    }
    eq!(b.left().await, Vec::<String>::new());
    eq!(b.withheld().await, 0);
}

/// The person's message in a turn of `a` and the agent's work correction from it.
async fn correct(c: &Client, conv: Uuid, message: i64, said: &str) -> Uuid {
    let id = Uuid::new_v4();
    ex!(
        c,
        "UPDATE talk.messages SET conversation_id = $2, grade = 'owner',
             native = jsonb_build_object('input', jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('type', 'text', 'text', content))))
         WHERE message_id = $1",
        message,
        conv.to_string()
    );
    ex!(
        c,
        "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
         SELECT $1, 'a', $2, uid, $4, 'work', '{\"reach\": {}}' FROM talk.messages WHERE message_id = $3",
        id,
        conv,
        message,
        said
    );
    id
}

const KEEP_HABIT: &str = "SELECT outcome FROM memory.keep_habit($1, $2)";

/// A habit quotes the person's message in the prompt of every conversation of the agent, cut at 160 characters.
#[tokio::test]
async fn a_habit_told_to_another_conversation_leaves_its_prompt_with_the_excluded_value() {
    let db = db_init("exclusion_habit_prompt", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let here = open_conv(&c, "a", "app").await;
    let there = open_conv(&c, "a", "goal").await;
    let agent_b = open_conv(&c, "b", "app").await;
    let (turn, _) = t
        .say("a", here, "From now on, don't keep my studio room number.")
        .await;
    t.change("a", turn, Change::Exclude, "studio room number")
        .await
        .unwrap();
    t.end(turn, "complete").await;

    let said = "Put the total first.";
    let (turn, message) = t.say("a", here, said).await;
    let earlier = correct(&c, here, message, said).await;
    t.end(turn, "complete").await;
    let start = "Put the total first. ";
    let told = "My studio room number is QZ4471.";
    // The quote ends inside the value.
    let said = format!("{start}{}{told}", "x".repeat(128 - start.len()));
    let said = said.replace("xMy", "x My");
    let (turn, message) = t.say("a", here, &said).await;
    let again = correct(&c, here, message, &said).await;
    let sections: Vec<String> = sc!(&s, "a", |tx| {
        let kept: String = tx.query_one(KEEP_HABIT, &[&again, &earlier]).await?.get(0);
        eq!(kept, "kept");
        let shown = briefing::render(tx, &AgentId::new("a"), None).await?;
        Ok(shown.sections().iter().map(|s| s.to_string()).collect())
    });
    let briefing = sections.join("\n\n");
    let shown_without = |habits: Option<&str>| {
        let shown = sections.iter().map(String::as_str);
        let shown: Vec<&str> = shown
            .filter_map(|s| {
                if s.starts_with(habits::HEADING) {
                    habits
                } else {
                    Some(s)
                }
            })
            .collect();
        format!(
            "Work well.\n\n{}\n\nYou are a, a LINA agent.",
            shown.join("\n\n")
        )
    };
    let marked = format!("{}\n- [not kept]", habits::HEADING);
    let (marked, without) = (shown_without(Some(&marked)), shown_without(None));
    ok!(briefing.contains(habits::HEADING), "{briefing}");
    ok!(briefing.contains("studio room number is QZ"), "{briefing}");
    ok!(!briefing.contains("QZ4471"), "{briefing}");
    let prompt = format!("Work well.\n\n{briefing}\n\nYou are a, a LINA agent.");
    for conv in [there, agent_b] {
        ex!(
            c,
            "UPDATE talk.conversations SET system_prompt = $2 WHERE conversation_id = $1",
            conv,
            prompt
        );
    }

    t.end(turn, "complete").await;
    let prompts: Vec<(String, bool)> = rows!(
        c,
        "SELECT system_prompt, stale FROM talk.conversations WHERE conversation_id = ANY ($1) ORDER BY agent_id",
        vec![there, agent_b] => |r| (r.get(0), r.get(1))
    );
    // Another agent has no habit of this one. Its prompt shows that only the agent's own conversations are read.
    eq!(prompts, [(marked.clone(), true), (prompt, false)]);
    // A goal renders its prompt again only when this check fails, and one without the section passes it.
    let fresh = sc!(&s, "a", |tx| {
        let a = AgentId::new("a");
        let marked = briefing::fresh(tx, &a, None, &marked).await?;
        Ok((marked, briefing::fresh(tx, &a, None, &without).await?))
    });
    eq!(fresh, (false, true));
}

/// The erasure ends a habit whose sources it rewrites, and a correction locks the message it names before the habit.
#[tokio::test]
async fn an_erasure_of_two_corrections_and_a_call_that_names_the_second_both_finish() {
    let db = db_init("exclusion_habit_order", &["a"]);
    let (c, calling, ending) = (owner(&db).await, owner(&db).await, owner(&db).await);
    let s = store(&db, 1).await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let conv = open_conv(&c, "a", "app").await;
    let (turn, _) = t
        .say("a", conv, "From now on, don't keep my studio room number.")
        .await;
    t.change("a", turn, Change::Exclude, "studio room number")
        .await
        .unwrap();
    t.end(turn, "complete").await;

    let said = "Put the total first.";
    let (turn, message) = t.say("a", conv, said).await;
    let third = correct(&c, conv, message, said).await;
    t.end(turn, "complete").await;
    let said = "Put the total first. My studio room number is QZ4471.";
    let (turn, one) = t.say("a", conv, said).await;
    let aside = open_conv(&c, "a", "goal").await;
    let (other, two) = t.say("a", aside, said).await;
    // Both messages belong to one turn, as when the person writes again while it runs.
    ex!(
        c,
        "UPDATE talk.messages SET turn_id = $2 WHERE message_id = $1",
        two,
        turn
    );
    t.end(other, "complete").await;
    let (first, second) = (
        correct(&c, conv, one, said).await,
        correct(&c, conv, two, said).await,
    );
    let kept: String = sc!(&s, "a", |tx| {
        Ok(tx.query_one(KEEP_HABIT, &[&second, &first]).await?.get(0))
    });
    eq!(kept, "kept");

    batch!(
        calling,
        &format!(
            "BEGIN; SET LOCAL lina.agent_id = 'a'; SELECT FROM talk.messages WHERE message_id = {two} FOR SHARE"
        )
    );
    let ends: i32 = q1!(ending, "SELECT pg_backend_pid()");
    let end = format!("UPDATE talk.turns SET state = 'complete' WHERE turn_id = '{turn}'");
    let mut ended = std::pin::pin!(ending.batch_execute(&end));
    let early = until_waits(&c, ends, &mut ended).await;
    ok!(early.is_none(), "the end did not wait for the call");
    let call = async {
        let row = calling.query_one(KEEP_HABIT, &[&third, &second]).await?;
        calling.batch_execute("COMMIT").await?;
        Ok::<String, tokio_postgres::Error>(row.get(0))
    };
    let (kept, ended) = tokio::join!(call, ended);
    eq!(kept.unwrap(), "kept");
    ended.unwrap();
    eq!(holders(&c, "QZ4471").await, Vec::<String>::new());
}

#[tokio::test]
async fn an_exclusion_that_cannot_finish_says_so_and_a_later_start_finishes_it() {
    let b = Beside::new("exclusion_not_finished").await;
    batch!(
        b.c,
        &format!(
            "CREATE FUNCTION talk.refuse_erase() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN RAISE EXCEPTION 'refused'; END $$;
            CREATE TRIGGER refuse_erase BEFORE DELETE ON talk.withheld
                FOR EACH ROW WHEN (OLD.turn_id = '{}') EXECUTE FUNCTION talk.refuse_erase()",
            b.other
        )
    );
    let done = b.exclude_beside_the_end().await.unwrap();
    eq!(done["excluded"], "studio room number");
    ok!(done["not_finished"].is_string(), "{done}");
    let kept = b.withheld().await;
    ok!(kept > 0);

    finish_withheld_at_start(&b.s, &b.home).await;
    eq!(b.withheld().await, kept);
    batch!(b.c, "DROP TRIGGER refuse_erase ON talk.withheld");
    finish_withheld_at_start(&b.s, &b.home).await;
    eq!(b.left().await, Vec::<String>::new());
    eq!(b.withheld().await, 0);
}

#[tokio::test]
async fn an_exclusion_that_cannot_remove_a_file_says_so_and_a_later_start_removes_it() {
    let b = Beside::new("exclusion_unread_file").await;
    fs::set_permissions(&b.file, fs::Permissions::from_mode(0o000)).unwrap();
    let done = b.exclude_beside_the_end().await.unwrap();
    ok!(done["not_finished"].is_string(), "{done}");
    ok!(
        b.withheld().await > 0,
        "nothing is left to know the file by"
    );
    fs::set_permissions(&b.file, fs::Permissions::from_mode(0o600)).unwrap();
    finish_withheld_at_start(&b.s, &b.home).await;
    eq!(b.left().await, Vec::<String>::new());
}

/// The next turn of the conversation was given what the ended one says, and its engine counts on the session's lines.
#[tokio::test]
async fn a_later_turn_beside_an_exclusion_keeps_its_session_and_loses_the_value_at_its_own_end() {
    let b = Beside::new("exclusion_later_turn").await;
    let person = Some("person:owner");
    let (later, ..) = insert_turn_msg(
        &b.c,
        b.there,
        "b",
        "queued",
        "b:later",
        person,
        "Is it far?",
    )
    .await;
    let t = Turns {
        c: &b.c,
        store: &b.s,
        said: 0,
    };
    t.work("b", b.there, b.other, "QZ4471").await;
    let done = b.exclude_beside_the_end().await.unwrap();
    ok!(done["not_finished"].is_null(), "{done}");
    eq!(b.withheld().await, 0);
    let lines: i64 = q1!(
        b.c,
        "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1",
        b.there
    );
    eq!(lines, 1);
    batch!(
        b.c,
        &format!("UPDATE talk.turns SET state = 'running' WHERE turn_id = '{later}'")
    );
    t.work("b", b.there, later, "QZ4471").await;
    t.end(later, "complete").await;
    eq!(b.left().await, Vec::<String>::new());
}

/// The opening of a turn and the reset of a limit lock the conversation and then the ended turn's message.
#[tokio::test]
async fn an_exclusion_and_whoever_holds_the_conversation_of_the_ended_turn_both_finish() {
    let b = Beside::new("exclusion_beside_opening").await;
    let opening = owner(&b.db).await;
    batch!(
        opening,
        &format!(
            "BEGIN; SELECT FROM talk.conversations WHERE conversation_id = '{}' FOR UPDATE",
            b.there
        )
    );
    b.end_erased().await;
    let excluding = backend(&b.s).await;
    let mut exclude = std::pin::pin!(b.exclude());
    let early = until_waits(&b.c, excluding, &mut exclude).await;
    ok!(early.is_none(), "the exclusion did not wait for the end");
    batch!(b.ending, "COMMIT");
    let early = until_waits(&b.c, excluding, &mut exclude).await;
    ok!(early.is_none(), "the exclusion did not meet the opening");
    let carry = format!(
        "UPDATE talk.messages SET native = '{{\"carried\": true}}' WHERE turn_id = '{}'; COMMIT",
        b.other
    );
    let (carried, done) = tokio::join!(opening.batch_execute(&carry), exclude);
    carried.unwrap();
    let done = done.unwrap();
    ok!(done["not_finished"].is_null(), "{done}");
    eq!(b.left().await, Vec::<String>::new());
}

/// The exclusion could not finish the ended turn, so a later one was given the value and repeats it before a start does.
#[tokio::test]
async fn a_turn_that_runs_before_a_late_finish_of_an_exclusion_keeps_nothing_either() {
    let mut left = Vec::new();
    for open_before in [true, false] {
        let b = Beside::new(&format!("exclusion_between_{open_before}")).await;
        let mut later = None;
        if open_before {
            later = Some(b.ask_later().await);
        }
        fs::set_permissions(&b.file, fs::Permissions::from_mode(0o000)).unwrap();
        let done = b.exclude_beside_the_end().await.unwrap();
        ok!(done["not_finished"].is_string(), "{done}");
        let later = match later {
            Some(later) => {
                // It had begun already, so it does not look at the earlier turns again.
                batch!(
                    b.c,
                    &format!("UPDATE talk.turns SET state = 'running' WHERE turn_id = '{later}'")
                );
                later
            }
            None => {
                let later = b.ask_later().await;
                b.begin_later(later).await;
                later
            }
        };
        b.answer_later(later).await;
        fs::set_permissions(&b.file, fs::Permissions::from_mode(0o600)).unwrap();
        finish_withheld_at_start(&b.s, &b.home).await;
        for place in b.left().await {
            left.push(format!("open before: {open_before}: {place}"));
        }
    }
    eq!(left, Vec::<String>::new());
}

/// A digest names what it quotes by distances from its end. A withheld sentence can begin before a quote ("- message 12: "),
/// run past its end ("; next: ") or open a list that goes on in the next quote.
#[tokio::test]
async fn an_erasure_takes_every_quote_out_of_a_digest_and_a_later_forget_misses_nothing() {
    let db = db_init("exclusion_quotes", &["a"]);
    let (c, s) = (owner(&db).await, store(&db, 1).await);
    let app = open_conv(&c, "a", "app").await;
    let goal = open_conv(&c, "a", "goal").await;
    let said = [
        (
            "a:papers",
            "person:owner",
            "Ask Dana Reed about the divorce papers before Friday",
        ),
        (
            "a:door",
            "person:owner",
            "My studio room number is QZ4471. Bring the two ladders to the side door.",
        ),
        (
            "a:ledger",
            "person:owner",
            "Bring Dana Reed the divorce papers. My studio room number is QZ4471",
        ),
        ("a:list", "person:owner", "My studio room number:"),
        ("a:ivy", "person:ivy", "Room QZ4471, by the stairs"),
    ];
    let mut ids = Vec::new();
    for (uid, person, words) in said {
        ids.push(
            insert_turn_msg(&c, app, "a", "complete", uid, Some(person), words)
                .await
                .1,
        );
    }
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')"
    );
    // Each digest as the text between the quotes, and the quotes by their place in "said".
    let after = "; next: Call the landlord about the deposit and both keys before Friday evening";
    let digests: [(&str, &[&str], &[usize]); 4] = [
        (
            "a:elsewhere",
            &[
                "The person said about this goal:\n- message 1: ",
                "\n- message 2: ",
                "",
            ],
            &[0, 1],
        ),
        ("a:requests", &["Request ledger:\n- [open] ", after], &[2]),
        (
            "a:earlier",
            &[
                "Earlier in this conversation:\n- person: ",
                "\n- person: ",
                "",
            ],
            &[3, 4],
        ),
        // The detail stands outside every quote.
        (
            "a:direction",
            &[
                "Direction: My studio room number is QZ4471.\n- person: ",
                "",
            ],
            &[0],
        ),
    ];
    for (uid, between, quotes) in digests {
        let mut text = between[0].to_owned();
        let mut places = Vec::new();
        for (n, quote) in quotes.iter().enumerate() {
            let start = text.len();
            text.push_str(said[*quote].2);
            places.push((ids[*quote], start, text.len()));
            text.push_str(between[n + 1]);
        }
        let quoted: Vec<Value> = places
            .iter()
            .map(|(id, start, end)| json!({"message": id, "from": text.len() - start, "to": text.len() - end}))
            .collect();
        let native = json!({"digest": {}, "quoted": quoted});
        let person = Some("person:owner");
        let (turn, ..) = insert_turn_msg(&c, goal, "a", "queued", uid, person, &text).await;
        ex!(
            c,
            "UPDATE talk.messages SET native = $2 WHERE uid = $1",
            uid,
            native
        );
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            turn
        );
    }
    let read = "SELECT content FROM talk.messages WHERE native ? 'digest' ORDER BY message_id";
    let left: Vec<String> = rows!(c, read);
    eq!(
        left,
        [
            "The person said about this goal:\n- message 1: [not kept]\n[not kept: studio room number]",
            "Request ledger:\n- [open] [not kept]",
            "Earlier in this conversation:\n[not kept: studio room number]",
            "[not kept: studio room number].\n- person: [not kept]",
        ]
    );
    eq!(cnt!(c, "talk.messages WHERE native -> 'quoted' <> '[]'"), 0);
    for uid in ["a:door", "a:papers", "a:ledger", "a:list"] {
        let (order, key) = (format!("Forget msg:{uid}."), format!("{uid}:order"));
        let person = Some("person:owner");
        let (asked, ..) = insert_turn_msg(&c, app, "a", "running", &key, person, &order).await;
        let target = [TargetRef::Message(uid.into())];
        forget::run(&s, None, &AgentId::new("a"), asked, &target, Scope::Item)
            .await
            .unwrap();
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            asked
        );
        let now: Vec<String> = rows!(c, read);
        eq!(now, left, "after {uid}");
    }
}

/// A sentence without a value takes the next one along, so the statements of two details can share one.
#[tokio::test]
async fn two_excluded_details_that_share_a_sentence_both_go_whole() {
    let db = db_init("exclusion_overlap", &["a"]);
    let c = owner(&db).await;
    batch!(
        c,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number'), ('owner', 'door code')"
    );
    let app = open_conv(&c, "a", "app").await;
    let person = Some("person:owner");
    for (n, first, second) in [
        (0, "studio room number", "door code"),
        (1, "door code", "studio room number"),
    ] {
        let words = format!(
            "The kiln is blue. My {first} has changed since last week. So has the {second}. The new one is 312."
        );
        let uid = format!("a:said{n}");
        let (turn, ..) = insert_turn_msg(&c, app, "a", "running", &uid, person, &words).await;
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            turn
        );
        let left = format!("The kiln is blue. [not kept: {first}].");
        let message: String = q1!(c, "SELECT content FROM talk.messages WHERE uid = $1", uid);
        eq!(message, left);
        for scopes in [vec![first, second], vec![second, first]] {
            let record: String = q1!(c, "SELECT memory.without_statements($1, $2)", words, scopes);
            eq!(record, left, "{scopes:?}");
        }
    }
}

/// Texts that go, each with what it leaves.
type Gone<'a> = Vec<(&'a str, Option<&'a str>)>;

/// What goes is looked up in the text as it was, whatever the order. "A" and "B" stand for what a statement leaves.
#[tokio::test]
async fn texts_that_overlap_touch_or_hold_each_other_leave_nothing() {
    let db = db_init("exclusion_places", &["a"]);
    let c = owner(&db).await;
    let long = "x".repeat(201);
    let spaced = "  one\u{a0}two\r\n\n\tthree \u{2007}\n";
    let cases: [(&str, Gone, &str); 9] = [
        (
            "one two three four.",
            vec![("one two", Some("A")), ("two three", Some("B"))],
            "A four.",
        ),
        (
            "one two three four.",
            vec![("one ", Some("A")), ("two", Some("B"))],
            "AB three four.",
        ),
        (
            "one two three four.",
            vec![("one two three", Some("A")), ("two", Some("B"))],
            "A four.",
        ),
        (
            "one two three four.",
            vec![("one two", Some("A")), ("one two three", Some("B"))],
            "B four.",
        ),
        ("one two. one two.", vec![("one two", Some("A"))], "A. A."),
        (
            "one two one two one.",
            vec![("one two one", Some("A"))],
            "A.",
        ),
        (
            "one two three.",
            vec![("one two", Some("A")), ("one two", Some("B"))],
            "A three.",
        ),
        (
            &format!("one {long} two"),
            vec![("one x", Some("A")), (&long, None)],
            "A two",
        ),
        (spaced, vec![("four", Some("A")), (&long, None)], spaced),
    ];
    for (text, gone, left) in cases {
        for gone in [gone.clone(), gone.into_iter().rev().collect()] {
            let (texts, marks): (Vec<&str>, Vec<Option<&str>>) = gone.into_iter().unzip();
            let now: String = q1!(
                c,
                "SELECT talk.erase_in_text($1, $2, $3)",
                text,
                texts,
                marks
            );
            eq!(now, left, "{texts:?}");
        }
    }
    // No row holds distances outside its text. One that did would lose too much, and the turn would still end.
    let now: String = q1!(
        c,
        "SELECT talk.erase_in_digest('one two', '[{\"from\": 99, \"to\": 4}, {\"from\": 3, \"to\": -9}]', '{wo}', '{A}')"
    );
    eq!(now, "[not kept] [not kept]");
}

/// Both rules of `memory.add_line` hold in one store: what was replaced, ended or forgotten does not come back from the
/// message that first said it, and no line states an excluded detail.
#[tokio::test]
async fn an_old_message_brings_no_closed_line_back_and_no_excluded_detail_in() {
    const OSLO: &str = "The person lives in Oslo.";
    const BOAT: &str = "The person owns a boat.";
    const BEES: &str = "The person keeps bees.";
    let db = db_init("exclusion_old_message", &["a"]);
    let (c, s) = (owner(&db).await, store(&db, 2).await);
    let conv = open_conv(&c, "a", "app").await;
    let mut t = Turns {
        c: &c,
        store: &s,
        said: 0,
    };
    let add = async |text: &str, message: i64| -> Option<i64> {
        sc!(&s, "a", |tx| {
            Ok(tx
                .query_one(
                    "SELECT memory.add_line(memory.page_of('person:owner', false), NULL, current_date, $1, ARRAY[$2::bigint])",
                    &[&text, &message],
                )
                .await?
                .get(0))
        })
    };
    let (turn, old) = t
        .say("a", conv, "I live in Oslo, own a boat and keep bees.")
        .await;
    t.end(turn, "complete").await;
    let oslo = add(OSLO, old).await.unwrap();
    let boat = add(BOAT, old).await.unwrap();
    let bees = add(BEES, old).await.unwrap();

    let (turn, moved) = t
        .say("a", conv, "I moved to Bergen and sold the boat.")
        .await;
    let closed: (String, bool) = sc!(&s, "a", |tx| {
        let row = tx
            .query_one(
                "SELECT kept.outcome, memory.end_line($3, 'outdated', ARRAY[$1::bigint])
                 FROM memory.remember_line(memory.page_of('person:owner', false), current_date,
                     'The person lives in Bergen.', $1, $2, NULL) AS kept",
                &[&moved, &oslo, &boat],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    });
    eq! { closed, ("added".to_owned(), true) };
    t.end(turn, "complete").await;
    let (turn, _) = t.say("a", conv, &format!("Forget line:{bees}")).await;
    t.forget(turn, bees).await.unwrap();
    t.end(turn, "complete").await;
    let case = &CASES[0];
    let (turn, asked) = t.say("a", conv, case.ask).await;
    t.change("a", turn, Change::Exclude, case.detail)
        .await
        .unwrap();
    t.end(turn, "complete").await;

    for text in [OSLO, BOAT, BEES] {
        eq! { add(text, old).await, None, "{text}" };
    }
    for message in [old, asked] {
        eq! { add(case.fact, message).await, None, "{message}" };
    }
    ok! { add("The kiln is blue.", asked).await.is_some() };
    let (turn, back) = t.say("a", conv, "I moved back to Oslo.").await;
    ok! { add(OSLO, back).await.is_some(), "said again after the correction" };
    t.end(turn, "complete").await;
}

/// The end of the turn lets the next one begin and the exclusion go on at the same moment. Both note the values for it.
#[tokio::test]
async fn an_exclusion_and_the_opening_of_the_next_turn_both_finish() {
    let b = Beside::new("exclusion_beside_next").await;
    let later = b.ask_later().await;
    let opening = owner(&b.db).await;
    batch!(
        opening,
        &format!("BEGIN; SELECT FROM talk.turns WHERE turn_id = '{later}' FOR UPDATE")
    );
    b.end_erased().await;
    let excluding = backend(&b.s).await;
    let mut exclude = std::pin::pin!(b.exclude());
    let early = until_waits(&b.c, excluding, &mut exclude).await;
    ok!(early.is_none(), "the exclusion did not wait for the end");
    batch!(b.ending, "COMMIT");
    let early = until_waits(&b.c, excluding, &mut exclude).await;
    ok!(early.is_none(), "the exclusion did not meet the opening");
    let begin = format!(
        "UPDATE talk.turns SET state = 'running' WHERE turn_id = '{later}';
         SELECT talk.withhold_earlier(ARRAY['{later}']::uuid[]); COMMIT"
    );
    let (began, done) = tokio::join!(opening.batch_execute(&begin), exclude);
    began.unwrap();
    let done = done.unwrap();
    ok!(done["not_finished"].is_null(), "{done}");
    b.answer_later(later).await;
    eq!(b.left().await, Vec::<String>::new());
}

/// The core stops before the turn of a message that was being stored beside an exclusion looks again.
#[tokio::test]
async fn a_start_withholds_what_a_message_stored_beside_an_exclusion_states() {
    let b = Beside::new("exclusion_beside_message_start").await;
    let words = "My studio room number is KX2031.";
    let person = Some("person:owner");
    batch!(b.ending, "BEGIN");
    insert_turn_msg(&b.ending, b.there, "b", "queued", "b:stored", person, words).await;
    b.exclude().await.unwrap();
    batch!(b.ending, "COMMIT");
    let file = b
        .file
        .with_file_name(format!("{}-later.txt", b.there.simple()));
    fs::write(&file, "Room KX2031 is upstairs").unwrap();
    let dsn = b.db.app_dsn();
    let start = CoreLock::take_after(&dsn, async |lock| {
        remove_saved_at_start(lock, &b.home).await
    });
    drop(start.await.unwrap());
    eq!(holders(&b.c, "KX2031").await, Vec::<String>::new());
    ok!(!file.exists());
}

/// Neither the exclusion nor the message that is being stored sees the other, so the turn looks again when it begins.
#[tokio::test]
async fn a_message_stored_beside_an_exclusion_is_withheld_when_its_turn_begins() {
    let b = Beside::new("exclusion_beside_message").await;
    let words = "My studio room number is KX2031.";
    let person = Some("person:owner");
    batch!(b.ending, "BEGIN");
    let (stored, ..) =
        insert_turn_msg(&b.ending, b.there, "b", "queued", "b:stored", person, words).await;
    b.exclude().await.unwrap();
    batch!(b.ending, "COMMIT");
    batch!(b.c, &b.end());
    let began = sc!(&b.s, "b", |tx| {
        let agent = AgentId::new("b");
        let turn = Turn::test_new(
            agent,
            b.there,
            stored,
            "b:stored".into(),
            words.into(),
            false,
        );
        test_begin(tx, &turn).await
    });
    ok!(began);
    batch!(
        b.c,
        &format!("UPDATE talk.turns SET state = 'complete' WHERE turn_id = '{stored}'")
    );
    eq!(holders(&b.c, "KX2031").await, Vec::<String>::new());
}

#[tokio::test]
async fn an_exclusion_and_a_forget_of_the_message_that_ended_beside_it_both_finish() {
    let b = Beside::new("exclusion_beside_forget").await;
    let (holder, forgets) = (owner(&b.db).await, store(&b.db, 1).await);
    let said: String = q1!(
        b.c,
        "SELECT uid FROM talk.messages WHERE turn_id = $1",
        b.other
    );
    let conv = open_conv(&b.c, "b", "agent").await;
    let words = format!("Forget msg:{said}.");
    let (order, ..) = insert_turn_msg(
        &b.c,
        conv,
        "b",
        "running",
        "b:order",
        Some("person:owner"),
        &words,
    )
    .await;
    batch!(
        holder,
        &format!("BEGIN; SELECT FROM talk.messages WHERE uid = '{said}' FOR UPDATE")
    );
    b.end_erased().await;
    let (excluding, forgetting) = (backend(&b.s).await, backend(&forgets).await);
    let mut exclude = std::pin::pin!(b.exclude());
    let early = until_waits(&b.c, excluding, &mut exclude).await;
    ok!(early.is_none(), "the exclusion did not wait for the end");
    let (agent, target) = (AgentId::new("b"), [TargetRef::Message(said)]);
    let mut forget = std::pin::pin!(forget::run(
        &forgets,
        None,
        &agent,
        order,
        &target,
        Scope::Item
    ));
    let early = until_waits(&b.c, forgetting, &mut forget).await;
    ok!(early.is_none(), "the forget did not wait for the message");
    batch!(b.ending, "COMMIT");
    let early = until_waits(&b.c, excluding, &mut exclude).await;
    ok!(early.is_none(), "the exclusion did not meet the forget");
    batch!(holder, "ROLLBACK");
    let both = async { tokio::join!(exclude, forget) };
    let (excluded, forgot) = tokio::time::timeout(std::time::Duration::from_secs(20), both)
        .await
        .expect("the two wait for each other");
    let done = excluded.unwrap();
    ok!(done["not_finished"].is_null(), "{done}");
    forgot.unwrap();
    eq!(b.left().await, Vec::<String>::new());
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

    // Another sentence beside the request, with a number of its own, states nothing of the detail.
    let (turn, _) = t
        .say("a", conv, "Do not remember blue orchids. Buy 3 pots.")
        .await;
    ok!(t
        .change("a", turn, Change::Exclude, "blue orchids")
        .await
        .is_err());
    t.end(turn, "complete").await;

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

    // A value may repeat a word of its kind.
    for (detail, words, value) in [
        (
            "bank",
            "My bank is Deutsche Bank. Don't keep it.",
            "Deutsche",
        ),
        (
            "학교",
            "내 학교는 서울고등학교야. 기억하지 마.",
            "서울고등학교",
        ),
        (
            "home address",
            "My home address is 12 Home Street. Don't keep it.",
            "Home Street",
        ),
    ] {
        let (turn, _) = t.say("a", conv, words).await;
        t.change("a", turn, Change::Exclude, detail).await.unwrap();
        t.end(turn, "complete").await;
        eq!(holders(&c, value).await, Vec::<String>::new(), "{words}");
    }
}

#[tokio::test]
async fn the_app_cannot_call_the_functions_that_erase_or_read_without_checking_the_caller() {
    let db = db_init("exclusion_grants", &["a"]);
    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "SET lina.agent_id = 'a'");
    for call in [
        "SELECT talk.erase_withheld(gen_random_uuid())",
        "SELECT memory.erase_withheld_sources('{1}', '{room}')",
        "SELECT memory.erase_withheld_notes('a', 'owner', '{1}', now(), '{room}', '{NULL}', '{room}')",
        "SELECT memory.erase_withheld_mood('a', '{1}', now(), '{room}', '{NULL}', '{room}')",
        "SELECT memory.corrects_work('a', '{a:x1}')",
        "SELECT goals.erase_withheld_requests(ARRAY[gen_random_uuid()], '{room}', '{QZ4471}', '{NULL}')",
        "SELECT talk.keep_from(1, 'room')",
        "SELECT talk.withhold_open_turns()",
        "SELECT * FROM memory.excluded_values('My room is 12.', 'person:other')",
        "SELECT memory.states_excluded('My room is 12.')",
        "SELECT memory.writes('My room is 12.', '12')",
    ] {
        let refused = app.batch_execute(call).await.expect_err(call);
        eq!(
            refused.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{call}"
        );
    }
}

/// The request ledger cuts a summary at 240 characters, which may leave half of a value or of a sentence at its end.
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
    // Each sign may stand apart, and a sentence may end before it names the scope.
    let gaps = format!("The kiln is blue. y{}Q) Z) 4) 4) 7", "x ".repeat(104));
    let half = format!("The kiln is blue. {}. My studio roo", "x".repeat(207));
    let decision: Uuid = q1!(
        c,
        "INSERT INTO public.intake_decisions (request_key, agent, source, speaker_kind, route, decided_by, reason, timeline_line)
         VALUES ('d', 'a', 'owner', 'owner', 'pass', 'model', 'asks the way to QZ4471', $1) RETURNING decision_id",
        asks
    );
    for (key, summary) in [
        ("cut", cut.as_str()),
        ("gaps", gaps.as_str()),
        ("half", half.as_str()),
        ("whole", asks),
    ] {
        ok!(key == "whole" || summary.chars().count() == 240, "{key}");
        ex!(
            c,
            "INSERT INTO goals.request_ledger (request_key, agent, turn_id, summary, next_action, intake_decision_id)
             VALUES ($1, 'a', $2, $3, 'go to QZ4471', CASE $1 WHEN 'whole' THEN $4::uuid END)",
            key,
            turn,
            summary,
            decision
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
    ok!(!kept[1].contains('Q'), "{kept:?}");
    ok!(
        kept[2].ends_with("x. [not kept: studio room number]"),
        "{kept:?}"
    );
    eq!(kept[3], "[not kept: studio room number]. Don't keep it.");
    let (reason, line): (String, String) = {
        let row = c
            .query_one(
                "SELECT reason, timeline_line FROM public.intake_decisions",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    eq!(reason, "asks the way to [not kept]");
    eq!(line, "[not kept: studio room number]. Don't keep it.");

    // Cut inside the sentence that the first one takes along: its mark stays whole.
    let before = "b".repeat(187);
    let taken = format!("{before}. My studio room number changed. The new one is Dana ");
    eq!(taken.chars().count(), 240);
    let left: String = q1!(
        c,
        "SELECT goals.without_withheld($1, '{studio room number}', '{Dana Hall}', '{NULL}')",
        taken
    );
    eq!(
        left.trim(),
        format!("{before}. [not kept: studio room number]")
    );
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
            "Remind me to check the kiln every hour. My studio room number is QZ4471.",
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
        .contains(&"talk.messages.content".to_owned()));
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
    eq!(holders(&r, "QZ1100").await, ["memory.lines.text"]);
}
