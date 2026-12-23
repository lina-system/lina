//! Forgetting a message scrubs what `record` returned about it, in every conversation and on its way (lina#10). Every type
//! and value here is invented.

use lina_core::memory::records::{self, Contract, RecordType};

use super::*;

const GONE: &str = "This item was forgotten.";
const LIST: &str = r#"{"action": "list", "record_type": "snack", "day": "2026-12-05"}"#;

async fn declare(db: &Database) {
    let contract = json!({"title": "Snack", "fields": [
        {"name": "name", "type": "text", "required": true},
        {"name": "energy", "type": "number", "required": true, "unit": "kcal", "total": true},
    ]});
    let store = Store::connect(&db.app_dsn(), 1).await.unwrap();
    store
        .shared(async |tx| {
            let name = RecordType::parse("snack").unwrap();
            records::declare(tx, &name, &Contract::parse(contract).unwrap()).await
        })
        .await
        .unwrap();
}

fn snack(name: &str, energy: i64) -> Value {
    json!({"action": "add", "record_type": "snack", "day": "2026-12-05", "fields": {"name": name, "energy": energy}})
}

fn list() -> Value {
    serde_json::from_str(LIST).unwrap()
}

fn answer(req: &Request, id: &str) -> String {
    results(&req.body)
        .into_iter()
        .find(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result for {id}"))
        .1
}

#[tokio::test]
async fn forgetting_a_message_scrubs_the_record_results_that_rest_on_it() {
    let (db, _, _) = start_agents("talk_records_forget", &["alpha", "beta"], vec![]);
    declare(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            call1("add_gone", "record", snack("Quince tart", 731)), says("Noted."),
            call1("add_kept", "record", snack("Barley broth", 215)), says("Noted."),
            call1("list_alpha", "record", list()), says("Two snacks."),
            call1("list_beta", "record", list()), says("Two snacks."),
        },
    );
    say_ok(&core, "I had a quince tart, 731 kcal.").await;
    say_ok(&core, "I had barley broth, 215 kcal.").await;
    say_ok(&core, "What did I eat?").await;
    done(&post(&core, "beta", "What did I eat?").await);
    let sent = m.requests();
    for (at, id) in [(5, "list_alpha"), (7, "list_beta")] {
        let read = result_of(&sent[at].body, id);
        assert_eq!(read["totals"][0]["value"], 946, "{read}");
    }
    let message = vs(
        &result_of(&sent[1].body, "add_gone")["entry"]["sources"][0],
        "message",
    )
    .to_owned();
    let listed: String = q1(
        &db,
        "SELECT 'msg:' || uid FROM talk.messages WHERE tool_call_id = 'list_alpha' AND role = 'tool'",
        &[],
    )
    .await;
    drop(core);

    let (m, core) = run(
        &db,
        rs! {
            rcall!("reopen", open {"ref": &listed}), says("Read again."),
            rcall!("forget", forget {"refs": [&message]}),
            call1("list_after", "record", list()), says("One snack."),
            says("Beta goes on."),
        },
    );
    say_ok(&core, &format!("Open {listed}.")).await;
    has! { &answer(&m.requests()[1], "reopen"); "Quince tart" };
    say_ok(&core, &format!("Forget {message}.")).await;
    done(&post(&core, "beta", "Go on.").await);

    let sent = m.requests();
    let next = &sent[3];
    assert_eq!(
        result_of(&next.body, "forget")["forgotten"],
        json!([message])
    );
    for id in ["add_gone", "list_alpha"] {
        assert_eq!(answer(next, id), GONE, "{id}");
    }
    lacks! { &answer(next, "reopen"); "Quince tart", "731", "946" };
    has! { &answer(next, "add_kept"); "Barley broth" };
    let after = result_of(&sent[4].body, "list_after");
    assert_eq!(after["totals"][0]["value"], 215, "{after}");
    assert_eq!(answer(sent.last().unwrap(), "list_beta"), GONE);
}

#[tokio::test]
async fn a_record_result_on_its_way_is_read_again_when_its_message_is_forgotten() {
    let (db, _, _) = start_agents("talk_records_inflight", &["alpha", "beta"], vec![]);
    declare(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            call1("add_gone", "record", snack("Quince tart", 731)), says("Noted."),
            call1("list_inflight", "record", list()), says("Nothing."),
        },
    );
    say_ok(&core, "I had a quince tart, 731 kcal.").await;

    // Holds beta after it read the entry and before its result leaves.
    let holder = owner(&db).await;
    holder
        .batch_execute(
            "CREATE FUNCTION talk.hold_inflight_done() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.call_id = 'list_inflight' AND NEW.state = 'done' THEN
                     PERFORM pg_advisory_xact_lock(1010);
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_inflight_done BEFORE UPDATE ON talk.tool_calls
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_inflight_done();
             SELECT pg_advisory_lock(1010);",
        )
        .await
        .unwrap();
    let other = owner(&db).await;
    let forget = async {
        until("beta to hold its result", || async {
            let waiting: i64 = other
                .query_one(
                    "SELECT count(*) FROM pg_locks JOIN pg_database d ON d.oid = pg_locks.database
                     WHERE d.datname = current_database() AND locktype = 'advisory' AND NOT granted",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting > 0).then_some(())
        })
        .await;
        other
            .execute(
                "UPDATE talk.messages SET forgotten_at = now() WHERE message_id IN (SELECT message_id FROM memory.record_sources)",
                &[],
            )
            .await
            .unwrap();
        holder
            .batch_execute("SELECT pg_advisory_unlock(1010)")
            .await
            .unwrap();
    };
    let (frames, ()) = tokio::join!(post(&core, "beta", "What did I eat?"), forget);
    done(&frames);
    let sent = m.requests();
    assert_eq!(
        result_of(&sent.last().unwrap().body, "list_inflight"),
        json!({"entries": [], "totals": []})
    );
}
