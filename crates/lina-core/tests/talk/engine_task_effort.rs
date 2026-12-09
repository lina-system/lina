//! A `task` call on the talk route (lina#456): its subagent runs at the turn's effort, and the engine asks no model
//! which level to run it at.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, events, post, results};

/// The model and effort of each request of one turn whose model calls `task` once, for an agent set with `flags`.
async fn asked(name: &str, flags: &[&str]) -> Vec<(Value, Value)> {
    let database = support::database(name);
    alpha(&database);
    if !flags.is_empty() {
        database.lina_core(&[&["agent", "set", "alpha"], flags].concat());
    }
    // The session's requests carry LINA's base texts and the subagent's do not. A request that asks which level to run
    // the subagent at is answered as the engine expects, so the answer would set the subagent's level.
    let magpie = Magpie::answering(|request| {
        let body = request.body.to_string();
        if body.contains("<solution_space>") {
            Reply::Stream(vec!["low".into()], None)
        } else if !body.contains("How LINA works") {
            Reply::Stream(vec!["Looked.".into()], None)
        } else if results(&request.body).is_empty() {
            Reply::Calls(vec![(
                "call_task".into(),
                "task".into(),
                json!({"context": "Check the build.", "tasks": [
                    {"task": "Look.", "solutionSpace": "one look", "name": "Looker"}
                ]}),
            )])
        } else {
            Reply::Stream(vec!["Done.".into()], None)
        }
    });
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Have a helper look.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    magpie
        .requests()
        .iter()
        .map(|request| {
            (
                request.body["model"].clone(),
                request.body["reasoning_effort"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_task_call_adds_no_request_of_the_engines_own_and_its_subagent_runs_at_the_turns_effort()
{
    // The turn's call, the subagent's answer, and the turn's answer, each on the turn's model at the turn's effort.
    assert_eq!(
        asked("engine_task_effort", &[]).await,
        vec![(json!("test-model"), json!("medium")); 3]
    );
}

/// A model id with a route before it and a colon in it, as a gateway names one, and an effort that is not the default.
#[tokio::test]
async fn a_subagent_of_a_routed_model_runs_on_it_at_the_turns_effort() {
    let model = "hub/route/test:model";
    assert_eq!(
        asked(
            "engine_task_effort_routed",
            &["--model", model, "--reasoning-effort", "high"]
        )
        .await,
        vec![(json!(model), json!("high")); 3]
    );
}
