//! A repeated work correction through the `rule` tool, from the person's message to the prompt (lina#2573).

use super::*;

const FIRST: &str = "The summary for Mina is too long. Keep it under a page.";
const SECOND: &str = "Too long again. Under a page, please.";
const HEADING: &str = "## Habits from repeated corrections";

/// Calls that need an id of an earlier result, which no fixed script can hold.
fn agent_model(req: &Request) -> Reply {
    let last = arr(&req.body["messages"]).last().unwrap();
    let id = last["tool_call_id"].as_str().unwrap_or_default();
    let result = || result_of(&req.body, id);
    match id {
        "" if last.to_string().contains(FIRST) => {
            rcall!("call_first", rule {"action":"correct","recipient":"Mina"})
        }
        "" if last.to_string().contains(SECOND) => {
            rcall!("call_second", rule {"action":"correct"})
        }
        "" if last.to_string().contains("Stop doing that.") => {
            rcall!("call_list", rule {"action":"list"})
        }
        "call_second" => {
            let earlier = result()["earlier"][0]["id"].clone();
            rcalls! {
                "call_same" => rule {"action":"correct","same_as":earlier};
                "call_again" => rule {"action":"correct","same_as":earlier}
            }
        }
        "call_list" => {
            let habit = result()["habits"][0]["id"].clone();
            rcall!("call_end", rule {"action":"end","id":habit})
        }
        _ => says("Understood."),
    }
}

/// The learning calls after a turn carry no tools.
fn learning(req: &Request) -> Option<Reply> {
    source_facts(req).or_else(|| {
        let tools = req.body["tools"].as_array().is_some_and(|t| !t.is_empty());
        (!tools).then(|| says(r#"{"conclusions":[]}"#))
    })
}

#[tokio::test]
async fn the_second_correction_becomes_a_habit_below_the_rules_until_the_person_objects() {
    let db = alpha_db("habit_talk");
    let m = Magpie::answering_with_background(learning, agent_model);
    let core = Core::start(&db, &m);
    db_exec(&db, "INSERT INTO memory.standing_rules(rule_id,version,kind,scope,agent_id,statement,source_uid,said_at,recorded_by,status) VALUES (gen_random_uuid(),1,'conduct','agent','agent:alpha','Keep numbers exact.','old','2026-01-01','agent:alpha','active')", &[]).await;
    let prompt = || m.requests().last().map(|r| sys(r).to_owned()).unwrap();
    let age = async || {
        db_exec(
            &db,
            "UPDATE talk.turns SET ended_at = now() - interval '2 hours'",
            &[],
        )
        .await
    };

    say_ok(&core, FIRST).await;
    assert_eq!(db_cnt(&db, "memory.habits").await, 0);
    say_ok(&core, SECOND).await;
    let sent = m.requests();
    let same = result_of(&sent.last().unwrap().body, "call_same");
    assert!(same["habit"].is_string(), "{same}");
    assert_eq!(same, result_of(&sent.last().unwrap().body, "call_again"));
    assert_eq!(
        q2::<String, String>(
            &db,
            "SELECT m.content, s.habit_id::text FROM memory.habit_sources s JOIN memory.corrections c USING (correction_id)
             JOIN talk.messages m ON m.uid = c.message_uid ORDER BY m.message_id",
            &[]
        )
        .await,
        [FIRST, SECOND].map(|said| (said.to_owned(), vs(&same, "habit").to_owned()))
    );

    // An idle conversation writes its prompt again, as after an hour's pause.
    age().await;
    say_ok(&core, "Hello again.").await;
    let shown = prompt();
    let line = format!("- For Mina: \"{SECOND}\"; \"{FIRST}\"");
    let (rule, heading) = (shown.find("Keep numbers exact."), shown.find(HEADING));
    assert!(rule.is_some() && rule < heading && heading < shown.find(&line), "{shown}");

    // The end shows at the next message, without a pause.
    say_ok(&core, "Stop doing that.").await;
    say_ok(&core, "Hello once more.").await;
    let shown = prompt();
    assert!(shown.contains("Keep numbers exact.") && !shown.contains(HEADING));
    assert_eq!(db_cnt(&db, "memory.corrections").await, 2);
    assert_eq!(db_cnt(&db, "memory.standing_rules").await, 1);
}
