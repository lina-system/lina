//! End-to-end channel search and open through the engine tool loop (lina#135):
//! Apart, Confirm, and Split.

use super::*;

const EXPORT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/channels/two-channels.jsonl"
);

async fn chan_id(db: &Database, channel: &str, room: &str, key: &str) -> i64 {
    q1(
        db,
        "SELECT m.message_id FROM channels.messages AS m
         JOIN channels.rooms AS r USING (room_id)
         JOIN channels.accounts AS own ON own.account_id = r.account_id
         WHERE own.channel = $1 AND r.key = $2 AND m.key = $3",
        &[&channel, &room, &key],
    )
    .await
}

#[tokio::test]
async fn channel_search_is_quoted_apart_links_on_confirm_and_drops_on_split() {
    let db = alpha_db("talk_channel_search");
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    db.lina_core(&["keep", "channels", EXPORT]);
    // The refiner is done with this backlog, so the requests below come from the new messages alone.
    owner(&db)
        .await
        .execute("UPDATE channels.messages SET history_read = true", &[])
        .await
        .unwrap();

    let talk_msgs: i64 = q1(&db, "SELECT count(*) FROM talk.messages", &[]).await;
    assert_eq!(talk_msgs, 0);

    let m1 = chan_id(&db, "talk", "r-mira", "m1").await;
    let h3 = chan_id(&db, "talk", "r-hike", "h3").await;
    let m3 = chan_id(&db, "talk", "r-mira", "m3").await;
    let s1 = chan_id(&db, "sms", "+15550111", "s1").await;

    // 1. Apart: plain turn holds no channel text; search and open return channel text only in <external-data>.
    {
        let calls = rcalls! {
            "call_search" => search {"channel": "talk", "query": "jacket"};
            "call_open" => open {"ref": format!("chan:{m3}")};
        };
        let (m, core) = run(&db, rs! { says("Hello."), calls, says("Checked.") });
        done(&say(&core, "Hi there.").await);
        let first_req = m.requests()[0].body.to_string();
        lacks! { &first_req; "Bring a warm jacket", "I'm at the station." };

        done(&say(&core, "Check talk messages about a jacket.").await);
        let reqs = m.requests();
        let search_res = result_of(&reqs[2].body, "call_search");
        assert_eq!(search_res["hits"], json!([]));
        let search_ext = vs(&search_res, "external");
        has! {
            search_ext;
            "<external-data>",
            "</external-data>",
            &format!("source: chan:{m3} |"),
            "> Bring a warm jacket, it gets cold up there."
        };
        let open_res = result_of(&reqs[2].body, "call_open");
        assert!(open_res.get("text").is_none());
        assert_eq!(open_res["kind"], "chan");
        assert_eq!(open_res["grade"], "external");
        let open_ext = vs(&open_res, "external");
        has! {
            open_ext;
            "<external-data>",
            "</external-data>",
            &format!("source: chan:{m3} |"),
            "> Bring a warm jacket, it gets cold up there."
        };
    }

    // 2. Confirm: answer "same" on the to-do; search by person returns both channels in time order,
    //    and a conclusion citing both opens with both chan: refs.
    assert_eq!(
        db.lina_core(&["roster", "answer", "1", "same"]).trim(),
        "lina-core: pair 1: the same person"
    );
    let store = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let both_line: i64 = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let page: String = tx
                .query_one(
                    "SELECT memory.page_for('person', 'Mira Solen', '{}', false, true)",
                    &[],
                )
                .await?
                .get(0);
            Ok(tx
                .query_one(
                    "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-15', 'Mira suggested a warm jacket and met at the station.', $2)",
                    &[&page, &vec![m3, s1]],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    drop(store);
    {
        let calls = rcalls! {
            "call_person" => search {"person": "Mira Solen"};
            "call_line" => open {"ref": format!("line:{both_line}")};
        };
        let (m, core) = run(&db, rs! { calls, says("Found both.") });
        done(&say(&core, "What did Mira say across channels?").await);
        let reqs = m.requests();
        let person_res = result_of(&reqs[1].body, "call_person");
        assert_eq!(person_res["hits"], json!([]));
        let ext = vs(&person_res, "external");
        let p_m1 = ext.find(&format!("source: chan:{m1} |")).expect("m1");
        let p_h3 = ext.find(&format!("source: chan:{h3} |")).expect("h3");
        let p_m3 = ext.find(&format!("source: chan:{m3} |")).expect("m3");
        let p_s1 = ext.find(&format!("source: chan:{s1} |")).expect("s1");
        assert!(p_m1 < p_h3 && p_h3 < p_m3 && p_m3 < p_s1, "{ext}");
        has! { ext; "talk:Mira Solen", "sms:Mira S.", "> I'm at the station." };

        let line_res = result_of(&reqs[1].body, "call_line");
        assert_eq!(
            line_res["sources"],
            json!([format!("chan:{m3}"), format!("chan:{s1}")])
        );
    }

    // 3. Split: separates the accounts; search by person returns one channel only and cross conclusion is gone.
    assert_eq!(
        db.lina_core(&["roster", "split", "talk", "t-mira"]).trim(),
        "lina-core: split the account from its person"
    );
    {
        let calls = rcalls! {
            "call_after" => search {"person": "Mira Solen"};
            "call_gone" => open {"ref": format!("line:{both_line}")};
        };
        let (m, core) = run(&db, rs! { calls, says("Separated.") });
        done(&say(&core, "Check Mira Solen again.").await);
        let reqs = m.requests();
        let after_res = result_of(&reqs[1].body, "call_after");
        let ext = vs(&after_res, "external");
        has! { ext; &format!("source: chan:{m1} |"), &format!("source: chan:{m3} |") };
        lacks! { ext; &format!("source: chan:{s1} |"), "I'm at the station." };

        let gone_res = result_of(&reqs[1].body, "call_gone");
        has! { vs(&gone_res, "error"); "is not readable" };
    }
}
