//! The corrections a person made of how an agent read or did something (0224): each agent keeps its own rows, a
//! row holds what it was given or the defaults, and a value outside a column's set is refused.

use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const INSERT: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, reason, \"check\") VALUES ($1, public.lina_current_agent(), $2, 'agent:a:7', 'no, that was a question', $3, '{\"from\": null, \"to\": \"question\"}', $4, $5)";
const INSERT_BARE: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about) VALUES ($1, public.lina_current_agent(), $2, 'agent:a:8', 'not like that', 'work')";

#[tokio::test]
async fn an_agent_keeps_its_own_corrections_and_a_row_holds_what_it_was_given() {
    let db = support::database("corrections_rows");
    let (a, b) = (agent(&db, "a").await, agent(&db, "b").await);
    let (given, bare, conversation) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

    run(
        &a,
        INSERT,
        &[
            &given,
            &conversation,
            &"sorting",
            &"I asked, not told",
            &"judge",
        ],
    )
    .await;
    run(&a, INSERT_BARE, &[&bare, &conversation]).await;

    let q = "SELECT about, reason, \"check\", detail->>'to' FROM memory.corrections WHERE correction_id = $1";
    check! {
        r4::<String, String, String, Option<String>>(&a, q, &[&given]).await => ("sorting".into(), "I asked, not told".into(), "judge".into(), Some("question".into()));
        r4::<String, String, String, Option<String>>(&a, q, &[&bare]).await => ("work".into(), String::new(), "prompt".into(), None);
        count_of(&a, "SELECT count(*) FROM memory.corrections", &[]).await => 2i64;
        count_of(&b, "SELECT count(*) FROM memory.corrections", &[]).await => 0i64;
    }
    assert_eq!(
        run(&b, "UPDATE memory.corrections SET reason = 'x'", &[]).await,
        0
    );
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE => "DELETE FROM memory.corrections"; }
}

#[tokio::test]
async fn a_correction_outside_the_allowed_values_is_refused() {
    let db = support::database("corrections_checks");
    let a = agent(&db, "a").await;
    let conversation = Uuid::new_v4();

    table! { |(about, check, said)| {
        let q = INSERT.replace("'no, that was a question'", &format!("'{said}'"));
        let res = a.execute(&q, &[&Uuid::new_v4(), &conversation, &about, &"", &check]).await;
        assert_eq!(err_code(res), SqlState::CHECK_VIOLATION, "{about} {check} {said:?}");
    };
        ("tone", "prompt", "words");
        ("sorting", "ask", "words");
        ("sorting", "prompt", "  ");
    }
    let q = INSERT.replace("'{\"from\": null, \"to\": \"question\"}'", "'[]'");
    let res = a
        .execute(
            &q,
            &[&Uuid::new_v4(), &conversation, &"sorting", &"", &"auto"],
        )
        .await;
    assert_eq!(
        err_code(res),
        SqlState::CHECK_VIOLATION,
        "a detail that is not an object"
    );
}
