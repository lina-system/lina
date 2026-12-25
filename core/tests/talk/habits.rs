//! A repeated work correction through the `rule` tool, from the person's message to the prompt (lina#2573).

use super::*;

const FIRST: &str = "The summary for Mina is too long. Keep it under a page.";
const SECOND: &str = "Too long again. Under a page, please.";
const FOR_MINA: &str = "Put the date first in the file name for Mina.";
const FOR_JUNO: &str = "The date goes first in the file for Juno too.";
const HEADING: &str = "## Habits from repeated corrections";
const WARMER: &str = "Warmer to this one, please.";
const WARMER_AGAIN: &str = "Warmer again.";
const FOR_SENA: &str = "The date first for Sena as well.";
const FOR_NOBODY: &str = "Shorter titles, please.";
const ALWAYS: &str = "Always under a page for Mina.";
const ALWAYS_AGAIN: &str = "Under a page for Mina, always.";
/// The calls that join two corrections. Which result comes last is not fixed.
const JOINED: &[&str] = &["call_same", "call_again"];
const RECIPIENTS: &str =
    "SELECT detail #>> '{reach,recipient}' FROM memory.corrections ORDER BY at";
const KINDS: &str = "SELECT detail #>> '{reach,kind}' FROM memory.corrections ORDER BY at";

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
        "" if last.to_string().contains(FOR_MINA) => {
            rcall!("call_first", rule {"action":"correct","recipient":"Mina","reach":"general"})
        }
        "" if last.to_string().contains(FOR_JUNO) => {
            rcall!("call_second", rule {"action":"correct","recipient":"Juno","reach":"general"})
        }
        "" if last.to_string().contains(WARMER) => {
            rcall!("call_first", rule {"action":"correct","reach":"recipient"})
        }
        "" if last.to_string().contains(WARMER_AGAIN) => {
            rcall!("call_second", rule {"action":"correct","reach":"recipient"})
        }
        "" if last.to_string().contains(FOR_SENA) => {
            rcall!("call_third", rule {"action":"correct"})
        }
        "" if last.to_string().contains(FOR_NOBODY) => {
            rcall!("call_blank", rule {"action":"correct","recipient":"  "})
        }
        "" if last.to_string().contains(ALWAYS) => {
            rcall!("call_always", rule {"action":"correct","recipient":"Mina","reach":"general"})
        }
        "" if last.to_string().contains(ALWAYS_AGAIN) => {
            rcall!("call_always_again", rule {"action":"correct","recipient":"Mina","reach":"general"})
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
        "call_always" | "call_always_again" => {
            let earlier = result()["earlier"][0]["id"].clone();
            rcall!(&format!("{id}_same"), rule {"action":"correct","same_as":earlier})
        }
        "call_list" => {
            let habit = result()["habits"][0]["id"].clone();
            rcall!("call_end", rule {"action":"end","id":habit})
        }
        _ => says("Understood."),
    }
}

/// The same, with `more` calls for the message after the result of one of `calls`.
fn then(
    calls: &'static [&'static str],
    more: impl Fn() -> Reply + Send + 'static,
) -> impl FnMut(&Request) -> Reply + Send + 'static {
    move |req| {
        let last = arr(&req.body["messages"]).last().unwrap();
        match last["tool_call_id"].as_str() {
            Some(id) if calls.contains(&id) => more(),
            _ => agent_model(req),
        }
    }
}

/// The learning calls after a turn carry no tools.
pub(super) fn learning(req: &Request) -> Option<Reply> {
    source_facts(req).or_else(|| {
        let tools = req.body["tools"].as_array().is_some_and(|t| !t.is_empty());
        (!tools).then(|| says(r#"{"conclusions":[]}"#))
    })
}

/// An idle conversation writes its prompt again, as after an hour's pause.
async fn age(db: &Database) {
    let sql = "UPDATE talk.turns SET ended_at = now() - interval '2 hours'";
    db_exec(db, sql, &[]).await;
}

#[tokio::test]
async fn the_second_correction_becomes_a_habit_below_the_rules_until_the_person_objects() {
    let db = alpha_db("habit_talk");
    let m = Magpie::answering_with_background(learning, agent_model);
    let core = Core::start(&db, &m);
    db_exec(&db, "INSERT INTO memory.standing_rules(rule_id,version,kind,scope,agent_id,statement,source_uid,said_at,recorded_by,status) VALUES (gen_random_uuid(),1,'conduct','agent','agent:alpha','Keep numbers exact.','old','2026-01-01','agent:alpha','active')", &[]).await;
    let prompt = || m.requests().last().map(|r| sys(r).to_owned()).unwrap();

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
            "SELECT c.said, s.habit_id::text FROM memory.habit_sources s JOIN memory.corrections c USING (correction_id)
             JOIN talk.messages m ON m.uid = c.message_uid ORDER BY m.message_id",
            &[]
        )
        .await,
        [FIRST, SECOND].map(|said| (said.to_owned(), vs(&same, "habit").to_owned()))
    );

    age(&db).await;
    say_ok(&core, "Hello again.").await;
    let shown = prompt();
    let line = format!("- For Mina: \"{SECOND}\"; \"{FIRST}\"");
    let (rule, heading) = (shown.find("Keep numbers exact."), shown.find(HEADING));
    assert!(
        rule.is_some() && rule < heading && heading < shown.find(&line),
        "{shown}"
    );

    // The end shows at the next message, without a pause.
    say_ok(&core, "Stop doing that.").await;
    say_ok(&core, "Hello once more.").await;
    let shown = prompt();
    assert!(shown.contains("Keep numbers exact.") && !shown.contains(HEADING));
    assert_eq!(db_cnt(&db, "memory.corrections").await, 2);
    assert_eq!(db_cnt(&db, "memory.standing_rules").await, 1);
}

#[tokio::test]
async fn general_corrections_for_two_recipients_become_a_habit_for_every_recipient() {
    let db = alpha_db("habit_general_talk");
    let m = Magpie::answering_with_background(learning, agent_model);
    let core = Core::start(&db, &m);
    say_ok(&core, FOR_MINA).await;
    say_ok(&core, FOR_JUNO).await;
    let same = result_of(&m.requests().last().unwrap().body, "call_same");
    assert!(same["habit"].is_string(), "{same}");
    // The recipients stay recorded, and the call with `same_as` keeps the reach the first one gave.
    let reach = "SELECT detail #>> '{reach,recipient}', detail #>> '{reach,kind}' FROM memory.corrections ORDER BY at";
    assert_eq!(
        q2::<String, String>(&db, reach, &[]).await,
        ["Mina", "Juno"].map(|name| (name.to_owned(), "general".to_owned()))
    );

    age(&db).await;
    say_ok(&core, "Hello again.").await;
    let shown = m.requests().last().map(|r| sys(r).to_owned()).unwrap();
    let line = format!("- For every recipient: \"{FOR_JUNO}\"; \"{FOR_MINA}\"");
    assert!(shown.contains(&line), "{shown}");
}

#[tokio::test]
async fn a_source_of_a_habit_keeps_its_reach_and_the_earlier_list_names_the_habit() {
    let db = alpha_db("habit_reach_talk");
    let change = then(
        JOINED,
        || rcall!("call_more", rule {"action":"correct","reach":"recipient"}),
    );
    let m = Magpie::answering_with_background(learning, change);
    let core = Core::start(&db, &m);
    say_ok(&core, FOR_MINA).await;
    say_ok(&core, FOR_JUNO).await;
    let body = m.requests().last().unwrap().body.clone();
    let more = result_of(&body, "call_more");
    assert!(more["reach_kept"].is_string(), "changed: {more}");
    assert_eq!(db_col::<String>(&db, KINDS).await, ["general", "general"]);

    say_ok(&core, FOR_SENA).await;
    let habit = result_of(&body, "call_same")["habit"].clone();
    let third = result_of(&m.requests().last().unwrap().body, "call_third");
    let named: Vec<&Value> = arr(&third["earlier"]).iter().map(|e| &e["habit"]).collect();
    assert_eq!(named, [&habit]);
}

#[tokio::test]
async fn a_source_of_unknown_reach_can_become_dependent_and_is_then_not_widened() {
    let db = alpha_db("habit_narrowed_talk");
    let narrow = then(
        JOINED,
        || rcall!("call_more", rule {"action":"correct","reach":"recipient","recipient":"Mina"}),
    );
    let m = Magpie::answering_with_background(learning, narrow);
    let core = Core::start(&db, &m);
    say_ok(&core, FIRST).await;
    say_ok(&core, SECOND).await;
    let more = result_of(&m.requests().last().unwrap().body, "call_more");
    assert!(more["reach_kept"].is_null(), "not narrowed: {more}");
    assert_eq!(
        db_col::<Option<String>>(&db, KINDS).await,
        [None, Some("recipient".to_owned())]
    );

    // General corrections for the same recipient do not join it, one or two.
    for (said, call) in [
        (ALWAYS, "call_always_same"),
        (ALWAYS_AGAIN, "call_always_again_same"),
    ] {
        say_ok(&core, said).await;
        let joined = result_of(&m.requests().last().unwrap().body, call);
        assert!(joined["no_habit"].is_string(), "{joined}");
    }
    age(&db).await;
    say_ok(&core, "Hello again.").await;
    let shown = m.requests().last().map(|r| sys(r).to_owned()).unwrap();
    let line = format!("- For Mina: \"{SECOND}\"; \"{FIRST}\"");
    assert!(shown.contains(&line), "{shown}");
    assert!(!shown.contains("- For every recipient: "), "{shown}");
}

#[tokio::test]
async fn a_source_beside_a_general_one_does_not_become_dependent() {
    let db = alpha_db("habit_beside_talk");
    let narrow = then(
        JOINED,
        || rcall!("call_more", rule {"action":"correct","reach":"recipient"}),
    );
    let m = Magpie::answering_with_background(learning, narrow);
    let core = Core::start(&db, &m);
    say_ok(&core, FOR_MINA).await;
    say_ok(&core, SECOND).await;
    let body = m.requests().last().unwrap().body.clone();
    assert!(result_of(&body, "call_same")["habit"].is_string());
    let more = result_of(&body, "call_more");
    assert!(more["reach_kept"].is_string(), "beside a general: {more}");
    assert_eq!(
        db_col::<Option<String>>(&db, KINDS).await,
        [Some("general".to_owned()), None]
    );
}

#[tokio::test]
async fn a_nameless_source_takes_no_name_that_another_source_contradicts() {
    let db = alpha_db("habit_second_name_talk");
    let name = then(JOINED, || {
        rcalls! {
            "call_more" => rule {"action":"correct","recipient":"Juno"};
            "call_wider" => rule {"action":"correct","reach":"general"}
        }
    });
    let m = Magpie::answering_with_background(learning, name);
    let core = Core::start(&db, &m);
    say_ok(&core, FIRST).await;
    say_ok(&core, SECOND).await;
    let body = m.requests().last().unwrap().body.clone();
    assert!(result_of(&body, "call_same")["habit"].is_string());
    let more = result_of(&body, "call_more");
    assert!(more["reach_kept"].is_string(), "a second name: {more}");
    let wider = result_of(&body, "call_wider");
    assert!(wider["reach_kept"].is_string(), "{wider}");
    let stored = "SELECT detail -> 'reach' FROM memory.corrections ORDER BY at";
    assert_eq!(
        db_col::<Value>(&db, stored).await,
        [json!({"recipient":"Mina"}), json!({})]
    );
}

#[tokio::test]
async fn the_earlier_list_reaches_the_agent_whole_at_its_largest() {
    let db = alpha_db("habit_earlier_talk");
    // Long names and words full of quotation marks take the most characters.
    let old = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, holder)
        SELECT gen_random_uuid(), 'alpha', gen_random_uuid(), 'old:' || n, repeat('a \"b\" ', 40), 'work',
            jsonb_build_object('reach', jsonb_build_object('kind', 'recipient', 'recipient', repeat('N', 80))), 'owner'
        FROM generate_series(1, 30) AS n";
    db_exec(&db, old, &[]).await;
    let m = Magpie::answering_with_background(learning, agent_model);
    let core = Core::start(&db, &m);
    say_ok(&core, FOR_SENA).await;
    // A result above the tool's limit would be a preview, which is no JSON.
    let third = result_of(&m.requests().last().unwrap().body, "call_third");
    assert!(arr(&third["earlier"]).len() > 1, "{third}");
}

#[tokio::test]
async fn the_agent_is_told_that_the_recipient_is_missing_and_can_name_it() {
    let db = alpha_db("habit_unnamed_talk");
    let name = then(
        JOINED,
        || rcall!("call_more", rule {"action":"correct","recipient":"Mina"}),
    );
    let m = Magpie::answering_with_background(learning, name);
    let core = Core::start(&db, &m);
    say_ok(&core, WARMER).await;
    say_ok(&core, WARMER_AGAIN).await;
    let body = m.requests().last().unwrap().body.clone();
    let same = result_of(&body, "call_same");
    assert!(
        same["habit"].is_string() && same["recipient_missing"].is_string(),
        "not told: {same}"
    );
    assert!(result_of(&body, "call_more")["reach_kept"].is_null());

    age(&db).await;
    say_ok(&core, "Hello again.").await;
    let shown = m.requests().last().map(|r| sys(r).to_owned()).unwrap();
    let line = format!("- For Mina: \"{WARMER_AGAIN}\"; \"{WARMER}\"");
    assert!(shown.contains(&line), "{shown}");
}

#[tokio::test]
async fn a_correction_takes_another_name_before_a_habit_rests_on_it() {
    let db = alpha_db("habit_rename_talk");
    let rename = then(
        &["call_first"],
        || rcall!("call_more", rule {"action":"correct","recipient":"Sena"}),
    );
    let m = Magpie::answering_with_background(learning, rename);
    let core = Core::start(&db, &m);
    say_ok(&core, FOR_MINA).await;
    assert_eq!(db_col::<String>(&db, RECIPIENTS).await, ["Sena"]);
    let more = result_of(&m.requests().last().unwrap().body, "call_more");
    assert!(more["reach_kept"].is_null(), "{more}");
}

#[tokio::test]
async fn a_named_source_keeps_its_recipient_and_the_agent_is_told_of_another() {
    let db = alpha_db("habit_named_talk");
    let name = then(JOINED, || {
        rcalls! {
            "call_more" => rule {"action":"correct","recipient":"Mina"};
            "call_spelled" => rule {"action":"correct","recipient":" JUNO "}
        }
    });
    let m = Magpie::answering_with_background(learning, name);
    let core = Core::start(&db, &m);
    say_ok(&core, FOR_MINA).await;
    say_ok(&core, FOR_JUNO).await;
    let body = m.requests().last().unwrap().body.clone();
    assert!(result_of(&body, "call_same")["habit"].is_string());
    let more = result_of(&body, "call_more");
    assert!(more["reach_kept"].is_string(), "another name: {more}");
    let spelled = result_of(&body, "call_spelled");
    assert!(spelled["reach_kept"].is_null(), "the same name: {spelled}");
    assert_eq!(db_col::<String>(&db, RECIPIENTS).await, ["Mina", "Juno"]);
}

#[tokio::test]
async fn a_blank_recipient_names_nobody_and_the_correction_is_recorded() {
    let db = alpha_db("habit_blank_talk");
    let m = Magpie::answering_with_background(learning, agent_model);
    let core = Core::start(&db, &m);
    say_ok(&core, FOR_NOBODY).await;
    let blank = result_of(&m.requests().last().unwrap().body, "call_blank");
    assert_eq!(blank["corrected"], true, "refused: {blank}");
    let stored = "SELECT detail -> 'reach' FROM memory.corrections";
    assert_eq!(db_col::<Value>(&db, stored).await, [json!({})]);
}

#[tokio::test]
async fn the_agent_is_told_why_a_general_and_a_dependent_correction_make_no_habit() {
    let db = alpha_db("habit_opposed_talk");
    let unknown = then(
        JOINED,
        || rcall!("call_more", rule {"action":"correct","same_as":"00000000-0000-0000-0000-000000000000"}),
    );
    let m = Magpie::answering_with_background(learning, unknown);
    let core = Core::start(&db, &m);
    say_ok(&core, WARMER).await;
    say_ok(&core, FOR_JUNO).await;
    let body = m.requests().last().unwrap().body.clone();
    let same = result_of(&body, "call_same");
    assert!(same["no_habit"].is_string(), "{same}");
    // It is not the answer for an id that does not exist.
    let more = result_of(&body, "call_more");
    assert_ne!(same["no_habit"], more["no_habit"], "no reason of its own");
    assert_eq!(db_cnt(&db, "memory.habits").await, 0);
    assert_eq!(db_cnt(&db, "memory.corrections").await, 2);
}
