//! A subagent of a conversation turn runs on the turn's prompt and tools, and the core answers its calls by the turn's
//! rules, never wider (lina#582).

use lina_core::world::bonds::{self, BondEventInput, EventKind};
use lina_core::world::context::system_clock;

use super::*;
use crate::awaiting::{FEELING_LIVE, judged};

/// The lead hands one look to a subagent and answers when it is back. The subagent makes `steps` calls, one per
/// request, then answers.
fn helper(steps: Vec<(&'static str, Value)>) -> Magpie {
    Magpie::answering(move |req| {
        let n = results(&req.body).len();
        if subagent(req) {
            return match steps.get(n) {
                Some((name, args)) => call1(&format!("call_sub_{n}"), name, args.clone()),
                None => says("Looked."),
            };
        }
        if n == 0 {
            call1(
                "call_task",
                "task",
                json!({"context": "Check the build.", "tasks": [{"task": "Look.", "solutionSpace": "one look", "name": "Looker"}]}),
            )
        } else {
            says("Done.")
        }
    })
}

/// What the subagent's call `n` got back, read from the subagent's request after it.
fn answered(m: &Magpie, n: usize) -> String {
    let sent = m.requests();
    let after = sent
        .iter()
        .filter(|r| subagent(r))
        .find(|r| results(&r.body).len() > n)
        .unwrap_or_else(|| panic!("no subagent request after call {n}"));
    results(&after.body)[n].1.clone()
}

async fn run(name: &str, steps: Vec<(&'static str, Value)>) -> (Database, Magpie) {
    let db = alpha_db(name);
    let m = helper(steps);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    (db, m)
}

#[tokio::test]
async fn a_subagent_sends_the_leads_prompt_and_tools_as_its_prefix() {
    let (_db, m) = run("subagent_rules_prefix", vec![]).await;
    let sent = m.requests();
    let lead = sent.iter().find(|r| !subagent(r)).unwrap();
    let sub = sent.iter().find(|r| subagent(r)).unwrap();
    assert!(sys(sub).starts_with(sys(lead)) && sys(sub).len() > sys(lead).len());
    assert!(sys(lead).contains("How LINA works"));
    assert!(tool_names(&lead.body) == tool_names(&sub.body));
    assert!(lead.body["tools"] == sub.body["tools"]);
}

/// A subagent works and does not talk with the person, so what the agent feels stays with the lead (lina#179).
#[tokio::test]
async fn a_subagent_of_a_social_turn_gets_nothing_of_what_the_agent_feels() {
    let db = alpha_db("subagent_rules_feeling");
    db_batch(&db, FEELING_LIVE).await;
    let now = system_clock()();
    let mut event =
        BondEventInput::deriver_reading(EventKind::RoughWords, "helper-ep", now.date_naive(), now);
    event.about_phrase = Some("a sentinelmood remark".to_owned());
    event.expected_phrase = Some("calm feedback".to_owned());
    store(&db)
        .await
        .scoped(&AgentId::new("alpha"), async |tx| {
            bonds::apply(tx, &event).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let m = Magpie::answering(|request| {
        if let Some((point, _)) = judged(request) {
            let answer = if point == "more_owed" {
                "settled"
            } else {
                "ok"
            };
            return says(&json!({"answer": answer, "reason": "scripted"}).to_string());
        }
        if subagent(request) {
            return says("Looked.");
        }
        if !sys(request).contains("How LINA works") {
            return says("{}");
        }
        if results(&request.body).is_empty() {
            return call1(
                "call_task",
                "task",
                json!({"context": "Check the trains.", "tasks": [{"task": "Look.", "solutionSpace": "one look", "name": "Looker"}]}),
            );
        }
        says("Done.")
    });
    let core = Core::start(&db, &m);
    done(
        &say(
            &core,
            "How was your day? Have a helper look up the trains too.",
        )
        .await,
    );

    let sent = m.requests();
    let of_lead =
        |r: &&Request| judged(r).is_none() && !subagent(r) && sys(r).contains("How LINA works");
    let leads: Vec<&Request> = sent.iter().filter(of_lead).collect();
    assert_eq!(leads.len(), 2);
    has! { sys(leads[0]); "## Private state", "sentinelmood" };
    // The tool call made the turn work, so what follows is written without the feeling (lina#1955).
    lacks! { &leads[1].body.to_string(); "sentinelmood", "calm feedback", "## Private state" };
    let subs: Vec<&Request> = sent.iter().filter(|r| subagent(r)).collect();
    assert_eq!(subs.len(), 1);
    lacks! { &subs[0].body.to_string(); "sentinelmood", "calm feedback", "## Private state" };
    let prompt: String = db_one(
        &db,
        "SELECT system_prompt FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
    )
    .await;
    assert!(sys(subs[0]).starts_with(&format!("{prompt}\n\n{SUBAGENT}")));
}

#[tokio::test]
async fn a_subagents_task_and_writing_host_tool_are_refused_in_one_round_and_search_runs() {
    let steps = vec![
        (
            "task",
            json!({"context": "More.", "tasks": [{"task": "Look again.", "solutionSpace": "one look", "name": "Again"}]}),
        ),
        ("remember", json!({"text": "The build is green."})),
        ("search", json!({"query": "build"})),
    ];
    let (db, m) = run("subagent_rules_refused", steps).await;
    has! { &answered(&m, 0); "This tool is not available to a subagent: a subagent does not start subagents." };
    has! { &answered(&m, 1); "This tool is not available to a subagent." };
    let searched = answered(&m, 2);
    lacks! { &searched; "not available", "\"error\"" };
    // One request after each call, then the answer: nothing was retried or asked of the person.
    assert!(m.requests().iter().filter(|r| subagent(r)).count() == 4);
    let rows: i64 = db_row(
        &db,
        "SELECT count(*) FROM talk.tool_calls WHERE call_id LIKE 'call_sub_%'",
    )
    .await
    .get(0);
    assert!(rows == 0, "{rows} rows for the subagent's calls");
}

#[tokio::test]
async fn a_subagents_outward_act_opens_a_card_and_its_plain_write_follows_the_conversations_rules()
{
    let steps = vec![
        ("bash", json!({"command": "chmod 777 no-such-file"})),
        (
            "write",
            json!({"path": "notes.md", "content": "The build is green.\n"}),
        ),
    ];
    let (_db, m) = run("subagent_rules_card", steps).await;
    has! { &answered(&m, 0); CARD };
    lacks! { &answered(&m, 1); CARD, "did not run", "not available" };
}

#[tokio::test]
async fn a_lookup_keeps_the_subagents_read_and_write_limits() {
    let tell = json!({"goal": "00000000-0000-0000-0000-000000000001"});
    let steps = vec![
        ("goal_tell", tell.clone()),
        ("tool_search", json!({"query":"goal_tell"})),
        ("goal_tell", tell),
        ("tool_search", json!({})),
        ("tool_search", json!({"query":"work_list"})),
        ("work_list", json!({})),
    ];
    let (_db, m) = run("subagent_tool_lookup", steps).await;
    for index in [0, 2] {
        has! { &answered(&m, index); "This tool is not available to a subagent." };
    }
    for (index, name) in [(1, "goal_tell"), (4, "work_list")] {
        let schema: Value = serde_json::from_str(&answered(&m, index)).unwrap();
        assert_eq!(schema["name"], name);
        assert!(schema["parameters"].is_object());
    }
    has! { &answered(&m, 3); "query" };
    lacks! { &answered(&m, 5); "not available", "\"error\"" };
    let sent = m.requests();
    assert!(
        sent.iter()
            .all(|request| request.body["tools"] == sent[0].body["tools"])
    );
}
