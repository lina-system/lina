//! A conversation the agent opens (a routine fires and the agent speaks first, lina#646): the agent's message is
//! stored as the agent's, the routine's prompt as the gateway's, and neither is read as the person's words.

use std::time::SystemTime;

use chrono::{DateTime, TimeDelta, Utc};
use lina_core::goals::{RoutineChange, cron};

use super::*;

const TEA: &str = "My favorite tea is smoked lapsang souchong.";
const ROUTINE: &str = "Draft the weekly review.";
const SUMMARY: &str = "The agent opened with its weekly review; the person answered briefly.";
const OWNER: [&str; 4] = [
    "Thanks, I am off to the dentist at noon.",
    "I will read the notes tomorrow.",
    "Please skip the Friday review.",
    "Good night.",
];
const SIZE: usize = 30_000;

fn bulk(lead: &str) -> String {
    let line = " Here is more of it.";
    format!("{lead}{}", line.repeat((SIZE - lead.len()) / line.len()))
}

fn answer(req: &Request) -> Reply {
    let system = sys(req);
    if system.contains("You summarise one part") {
        says(SUMMARY)
    } else if system.contains("explicit atomic facts") {
        let said = json!({"text": "The person has a dentist appointment at noon.", "messages": [1], "about": "person"});
        says(&json!({"conclusions": [said]}).to_string())
    } else if system.contains("You check conclusions") {
        says(&json!({"supported": [1]}).to_string())
    } else if last_said(req).contains("[LINA routine]") {
        says(&bulk(TEA))
    } else {
        says(&bulk("Noted."))
    }
}

/// The routine fires at once, the agent speaks first, the person answers four times, and an hour later the refiners
/// have read it all.
async fn opened(name: &str) -> (Database, Magpie) {
    let db = alpha_db(name);
    let routine = RoutineChange {
        cron: Some("0 0 1 1 *"),
        zone: Some("UTC"),
        prompt: Some(ROUTINE),
        on: None,
    };
    let set_at = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(3 * 366);
    let s = Store::connect(&db.app_dsn(), 2).await.unwrap();
    cron::set(&s, &AgentId::new("alpha"), "weekly", routine, set_at)
        .await
        .unwrap()
        .unwrap();
    let m = Magpie::answering(answer);
    let core = Core::start(&db, &m);
    ended_turns(&db, 1).await;
    for words in OWNER {
        say_ok(&core, words).await;
    }
    until("a summary", || async {
        (db_cnt(&db, "talk.summaries").await > 0).then_some(())
    })
    .await;
    drop(core);
    db_exec(&db, "UPDATE talk.messages SET ts = now() - interval '2 hours', observed_at = now() - interval '2 hours'", &[]).await;
    let core = Core::start(&db, &m);
    until("the person refiner", || async {
        let q = "SELECT count(*) FROM memory.refine_marks WHERE refiner = 'person'";
        (db_one::<i64>(&db, q).await > 0).then_some(())
    })
    .await;
    drop(core);
    (db, m)
}

/// The person and agent texts of each `<message>` a person-refiner request lists.
fn listed(text: &str) -> Vec<(String, String)> {
    let inside = |block: &str, open: &str, close: &str| {
        let (_, rest) = block.split_once(open).unwrap();
        rest.split_once(close).unwrap().0.to_owned()
    };
    text.split("<message n=")
        .skip(1)
        .map(|b| {
            (
                inside(b, "<person>", "</person>"),
                inside(b, "<agent>", "</agent>"),
            )
        })
        .collect()
}

/// What a summary request prints at the start of the line that holds `needle`.
fn label<'a>(input: &'a str, needle: &str) -> &'a str {
    let at = input
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {input:?}"));
    &input[input[..at].rfind('\n').map_or(0, |n| n + 1)..at]
}

#[tokio::test]
async fn the_agents_first_message_is_never_read_as_the_persons_words() {
    let (db, m) = opened("talk_agent_first_person").await;

    let q = "SELECT m.role, m.speaker, m.content FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id) ORDER BY t.seq, m.message_id";
    let rows: Vec<(String, String, String)> = db_rows(&db, q)
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let [
        (role, speaker, prompt),
        (reply_role, reply_speaker, reply),
        ..,
    ] = &rows[..]
    else {
        panic!("{rows:?}")
    };
    assert!(
        (role.as_str(), speaker.as_str()) == ("user", "gateway")
            && prompt.starts_with("[LINA routine] ")
            && prompt.ends_with(ROUTINE),
        "{rows:?}"
    );
    assert!(
        (reply_role.as_str(), reply_speaker.as_str()) == ("assistant", "agent")
            && reply.starts_with(TEA),
        "{rows:?}"
    );
    let owner: Vec<_> = rows.iter().filter(|(_, s, _)| s == "owner").collect();
    assert!(owner.len() == OWNER.len(), "{rows:?}");

    let sent: Vec<_> = m
        .requests()
        .into_iter()
        .filter(|r| {
            sys(r).contains("explicit atomic facts") || sys(r).contains("You check conclusions")
        })
        .collect();
    assert!(sent.len() == 2, "{sent:?}");
    for r in &sent {
        let said = listed(&text_of(&r.body["messages"][1]));
        let persons: Vec<_> = said.iter().map(|(p, _)| p.as_str()).collect();
        assert!(
            persons.len() == OWNER.len()
                && persons
                    .iter()
                    .zip(OWNER)
                    .all(|(p, words)| p.starts_with("[LINA app] ") && p.ends_with(words)),
            "{persons:?}"
        );
        assert!(said[0].1.contains(TEA) && !persons.iter().any(|p| p.contains(TEA)));
    }

    let q = "SELECT l.line_id, m.role, m.speaker, m.content FROM memory.lines AS l
        JOIN memory.line_sources AS s USING (line_id) JOIN talk.messages AS m USING (message_id)
        WHERE l.page_slug = 'person:owner'";
    let sources: Vec<(String, String, String)> = db_rows(&db, q)
        .await
        .iter()
        .map(|r| (r.get(1), r.get(2), r.get(3)))
        .collect();
    assert!(
        !sources.is_empty()
            && sources.iter().all(|(role, speaker, content)| {
                (role.as_str(), speaker.as_str()) == ("user", "owner")
                    && !content.contains(TEA)
                    && !content.contains(ROUTINE)
            }),
        "{sources:?}"
    );
}

#[tokio::test]
async fn a_summary_does_not_print_the_agents_opening_as_the_persons() {
    let (_db, m) = opened("talk_agent_first_summary").await;
    let sent: Vec<_> = m
        .requests()
        .into_iter()
        .filter(|r| sys(r).contains("You summarise one part"))
        .collect();
    let [r] = &sent[..] else {
        panic!("{} summary requests", sent.len())
    };
    let input = text_of(&r.body["messages"][1]);

    let routine = label(&input, "[LINA routine]");
    assert!(
        !routine.starts_with("user") && !routine.starts_with("person"),
        "the routine's prompt is printed as {routine:?}"
    );
    assert!(label(&input, TEA) == "assistant: ");
    assert!(label(&input, "[LINA app]") == "user: ");
}
