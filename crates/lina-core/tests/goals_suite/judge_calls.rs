use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use lina_core::judge::{Asker, By, Case, Fallback, Judge, Model, Point};
use lina_core::store::AgentId;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::{db_init, owner, store};

type Call = (Option<String>, Option<Uuid>, String, Option<Value>, bool);

#[tokio::test]
async fn only_sent_judge_requests_leave_one_row_even_when_late() {
    let db = db_init("judge_calls", &["alpha"]);
    let o = owner(&db).await;
    let reply = json!({"answer": "passing", "reason": "the server was busy"}).to_string();
    let usage = json!({"prompt_tokens": 40, "completion_tokens": 9, "total_tokens": 49});
    let (release, gate) = mpsc::channel();
    let cruel = json!({"answer": "cruel", "reason": "it insults the person"}).to_string();
    let magpie = Magpie::start(vec![
        Reply::Stream(vec![reply], Some(usage.clone())),
        Reply::Busy(1),
        Reply::Gated(vec![cruel], gate),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(store(&db, 2).await);
    let model = Model {
        id: "judge-small".into(),
        effort: "low".into(),
    };
    let judge = Judge::new(Arc::new(gateway), Some(model));
    let alpha = AgentId::new("alpha");
    let turn = Uuid::new_v4();
    let asker = Asker {
        agent: Some(&alpha),
        turn: Some(turn),
    };
    let failure = json!({"error": "503 from the invented service"});
    let retry = Case::own(Point::Retry, failure, "lasting").unwrap();
    let judged = judge.decide(&retry, asker).await;
    assert_eq!((judged.answer.as_str(), judged.by), ("passing", By::Judge));
    let unreached = judge.decide(&retry, Asker::default()).await;
    assert_eq!(unreached.by, By::Default(Fallback::Unreachable));
    let routing = Case::among(Point::Routing, json!({}), &["code", "research"], "code").unwrap();
    let off = judge.decide(&routing, asker).await;
    assert_eq!(off.by, By::Default(Fallback::Off));

    let said = json!({"reply": "Done.", "mood": null, "inner": [], "admitted": []});
    let late = judge
        .decide(&Case::fixed(Point::BondReply, said).unwrap(), asker)
        .await;
    assert_eq!(
        (late.answer.as_str(), late.by),
        ("ok", By::Default(Fallback::Late))
    );
    let count = "SELECT count(*) FROM public.model_calls WHERE purpose = 'judge'";
    tokio::time::timeout(Duration::from_secs(2), async {
        while o.query_one(count, &[]).await.unwrap().get::<_, i64>(0) < 3 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the cancelled call must be recorded before the gate opens");

    assert_eq!(magpie.requests().len(), 3);
    let sql = "SELECT agent_id, turn_id, model, usage, failed,
                      num_nonnulls(run_id, request_id, texts, reasoning_effort, selection) AS extras
               FROM public.model_calls WHERE purpose = 'judge' ORDER BY call_id";
    let rows = o.query(sql, &[]).await.unwrap();
    for row in &rows {
        assert_eq!(row.get::<_, i32>("extras"), 0);
    }
    let rows: Vec<Call> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect();
    assert_eq!(
        rows,
        [
            (
                Some("alpha".into()),
                Some(turn),
                "judge-small".into(),
                Some(usage),
                false
            ),
            (None, None, "judge-small".into(), None, true),
            (
                Some("alpha".into()),
                Some(turn),
                "judge-small".into(),
                None,
                true
            ),
        ]
    );
    release.send(()).unwrap();
    assert_eq!(o.query_one(count, &[]).await.unwrap().get::<_, i64>(0), 3);
    assert_eq!(magpie.requests().len(), 3);
}
