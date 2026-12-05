//! memory.search finds goals, to-dos and decisions of the work record for every agent (lina#1411). A private
//! message stays with its agent.

mod support;

use lina_core::store::{AgentId, Store};
use serde_json::Value;
use support::Database;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

fn database_with_agents(name: &str) -> Database {
    let database = support::database(name);
    for agent in ["a", "b"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    database
}

async fn owner(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hit {
    reference: String,
    kind: String,
    grade: String,
    excerpt: String,
}

async fn hits(store: &Store, agent: &str, query: &str) -> Vec<Hit> {
    store
        .scoped(&AgentId::new(agent), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT ref, kind, grade, text FROM memory.search(ARRAY[$1]::text[], NULL, NULL, 50)",
                    &[&query],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| Hit {
                    reference: row.get(0),
                    kind: row.get(1),
                    grade: row.get(2),
                    excerpt: row.get(3),
                })
                .collect())
        })
        .await
        .unwrap()
}

/// The hits both agents get, in ref order. The work record is shared, so the two reads are the same.
async fn shared(store: &Store, query: &str) -> Vec<Hit> {
    let mut left = hits(store, "a", query).await;
    let mut right = hits(store, "b", query).await;
    left.sort_by(|one, other| one.reference.cmp(&other.reference));
    right.sort_by(|one, other| one.reference.cmp(&other.reference));
    assert_eq!(left, right, "{query}");
    left
}

fn only<'a>(found: &'a [Hit], reference: &str) -> &'a Hit {
    let hits: Vec<_> = found
        .iter()
        .filter(|hit| hit.reference == reference)
        .collect();
    assert_eq!(hits.len(), 1, "{reference} in {found:?}");
    hits[0]
}

async fn goal(owner: &Client, title: &str, direction: &str, state: &str) -> String {
    owner
        .query_one(
            "WITH conversation AS (
                INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), 'a', 'goal', 'x')
                RETURNING conversation_id)
             INSERT INTO work.goals (goal_id, agent, conversation_id, title, direction, state)
             SELECT gen_random_uuid(), 'a', conversation_id, $1, $2, $3 FROM conversation
             RETURNING goal_id::text",
            &[&title, &direction, &state],
        )
        .await
        .unwrap()
        .get(0)
}

async fn todo(owner: &Client, what: &str, opened_by: &str, state: &str) -> String {
    let ended_by: Option<&str> = (state == "done").then_some(opened_by);
    owner
        .query_one(
            "INSERT INTO work.todos (todo_id, keeper, what, opened_by, state, ended_by)
             VALUES (gen_random_uuid(), 'a', $1, $2, $3, $4)
             RETURNING todo_id::text",
            &[&what, &opened_by, &state, &ended_by],
        )
        .await
        .unwrap()
        .get(0)
}

async fn decision(
    owner: &Client,
    goal: &str,
    sentence: Option<&str>,
    data: Option<&str>,
    origin: &str,
) -> i64 {
    let goal = Uuid::parse_str(goal).unwrap();
    let data = data.map(|text| serde_json::from_str::<Value>(text).unwrap());
    owner
        .query_one(
            "INSERT INTO work.decisions (goal_id, agent, sentence, data, origin)
             VALUES ($1, 'a', $2, $3, $4)
             RETURNING decision_id",
            &[&goal, &sentence, &data, &origin],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn work_search_returns_the_work_record_to_every_agent() {
    let database = database_with_agents("search_work_record");
    let owner = owner(&database).await;
    let folded = goal(&owner, "Zephyrquill", "onward", "open").await;
    let compound = goal(&owner, "복숭아통조림", "jar", "stopped").await;
    let by_person = todo(&owner, "quillmoth from the person", "person", "done").await;
    let by_agent = todo(&owner, "quillmoth from the agent", "agent", "open").await;
    let by_person_choice =
        decision(&owner, &folded, Some("mothglass chosen"), None, "person").await;
    let by_agent_choice = decision(&owner, &folded, Some("mothglass assumed"), None, "agent").await;
    let by_default = decision(
        &owner,
        &folded,
        None,
        Some(r#"{"mark":"mothglass"}"#),
        "default",
    )
    .await;
    owner
        .execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
             VALUES ('a:privy', 'agent', 'a', 'user', 'agent', 'privyloom stays here', 'x', now())",
            &[],
        )
        .await
        .unwrap();
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();

    let found = shared(&store, "zephyrquill").await;
    let hit = only(&found, &format!("goal:{folded}"));
    assert_eq!((hit.kind.as_str(), hit.grade.as_str()), ("goal", "agent"));

    let found = shared(&store, "quillmoth").await;
    let person = only(&found, &format!("todo:{by_person}"));
    let agent = only(&found, &format!("todo:{by_agent}"));
    assert_eq!(
        (person.kind.as_str(), person.grade.as_str()),
        ("todo", "owner")
    );
    assert_eq!(
        (agent.kind.as_str(), agent.grade.as_str()),
        ("todo", "agent")
    );

    let found = shared(&store, "mothglass").await;
    let person = only(&found, &format!("decision:{by_person_choice}"));
    let agent = only(&found, &format!("decision:{by_agent_choice}"));
    let default = only(&found, &format!("decision:{by_default}"));
    assert_eq!(
        (
            person.kind.as_str(),
            person.grade.as_str(),
            person.excerpt.as_str()
        ),
        ("decision", "owner", "mothglass chosen")
    );
    assert_eq!(
        (
            agent.kind.as_str(),
            agent.grade.as_str(),
            agent.excerpt.as_str()
        ),
        ("decision", "agent", "mothglass assumed")
    );
    assert_eq!(
        (
            default.kind.as_str(),
            default.grade.as_str(),
            default.excerpt.as_str()
        ),
        ("decision", "default", r#"{"mark": "mothglass"}"#)
    );

    let found = shared(&store, "복숭아를").await;
    let hit = only(&found, &format!("goal:{compound}"));
    assert_eq!((hit.kind.as_str(), hit.grade.as_str()), ("goal", "agent"));

    let as_a = hits(&store, "a", "privyloom").await;
    let as_b = hits(&store, "b", "privyloom").await;
    assert!(as_a.iter().any(|hit| hit.reference == "msg:a:privy"));
    assert!(as_b.iter().all(|hit| hit.reference != "msg:a:privy"));
}
