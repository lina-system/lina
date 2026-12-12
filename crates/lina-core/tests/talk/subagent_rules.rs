//! A subagent of a conversation turn runs on the turn's prompt and tools, and the core answers its calls by the turn's
//! rules, never wider (lina#582).

use super::*;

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
