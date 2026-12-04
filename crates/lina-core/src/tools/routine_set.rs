//! routine_set: a routine, set from the conversation. The routine runs in the conversation that
//! set it, where the tick queues its prompt as a turn at each due slot.

use std::time::SystemTime;

use serde_json::json;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::work::{self, RoutineChange};

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation) = (
        needs.services.store.clone(),
        needs.turn.agent.clone(),
        needs.conversation,
    );
    tools.register(
        "routine_set",
        Entry {
            description: "Create or change a routine that runs a prompt in this conversation at the times the cron \
                field names. Use it when the person asks for a routine (\"every morning\", \"each Friday at 5\"). A new \
                routine needs cron, zone and prompt; to change one, give its name and only the fields that change. \
                state 'off' pauses it and 'on' resumes it from the next slot."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Short name of the routine, e.g. 'morning-news'; the same name changes the same routine"},
                    "cron": {"type": "string", "description": "Five fields: minute hour day-of-month month day-of-week, e.g. '0 8 * * *' for 08:00 every day"},
                    "zone": {"type": "string", "description": "IANA time zone of the person's wall clock, e.g. 'Asia/Seoul'"},
                    "prompt": {"type": "string", "description": "What to do at each run, written as the instruction the run will read"},
                    "state": {"type": "string", "enum": ["on", "off"], "description": "'off' pauses the routine, 'on' resumes it; a new routine starts on"}
                },
                "required": ["name"]
            }),
            step: Step::Other,
            preview: Box::new(|args| args["name"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(100_000),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let Some(name) = args["name"].as_str() else {
                        return json!({"error": "routine_set needs a name"});
                    };
                    let field = |key: &str| args[key].as_str();
                    let change = RoutineChange {
                        cron: field("cron"),
                        zone: field("zone"),
                        prompt: field("prompt"),
                        on: field("state").map(|state| state == "on"),
                    };
                    let now = SystemTime::now().into();
                    let set = store
                        .scoped(&agent, async |transaction| {
                            work::routine_set(transaction, &agent, conversation, name, change, now).await
                        })
                        .await;
                    match set {
                        Ok(Ok(_)) => json!({"set": name}),
                        Ok(Err(error)) => json!({"error": error.to_string()}),
                        Err(error) => json!({"error": error.to_string()}),
                    }
                })
            }),
        },
    );
}
