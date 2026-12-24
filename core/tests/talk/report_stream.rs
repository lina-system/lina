use std::sync::mpsc;

use super::*;

const PLAN: &str = r#"{"title":"Plan","line":"Read the plan before moving the calendar this Friday.","summary":"Short.","body":"Document only."}"#;

fn for_call<'a>(frames: &'a [Frame], id: &str) -> Vec<&'a str> {
    frames
        .iter()
        .filter(|f| f.data["call_id"] == id)
        .map(|f| f.event.as_str())
        .collect()
}

#[tokio::test]
async fn report_stream_replaces_or_drops_a_card_seen_before_the_call_finishes() {
    for action in ["save", "stop", "steer", "disconnect"] {
        let (resume, gate) = mpsc::channel();
        let paused = Reply::PausedCall("plan".into(), "report".into(), PLAN.into(), gate);
        let (db, _m, core) = start_alpha(&format!("report_{action}"), vec![paused, says("Done.")]);
        let release = resume;
        let mut response = send(&core, "alpha", "Plan the move.").await;
        let mut body = String::new();
        read_within(
            &mut response,
            &mut body,
            Some("Read the plan"),
            Duration::from_secs(8),
        )
        .await;
        let partial = frames(&body);
        let cards = data(&partial, "report.card");
        assert_eq!(cards.len(), 2, "{}", ev_s(&partial));
        assert_eq!(cards[0]["title"], "");
        assert_eq!(cards[1]["title"], "Plan");
        assert_eq!(cards[1]["line"], "Read the plan before moving the calen");
        assert!(data(&partial, "tool.started").is_empty());
        if action == "disconnect" {
            drop(response);
            release.send(()).unwrap();
            assert_eq!(ended_turns(&db, 1).await, ["complete"]);
            assert_eq!(arr(&get_json(&core, "/reports").await["reports"]).len(), 1);
            let history = hist(&core).await;
            let messages = arr(&history["messages"]);
            assert!(messages.iter().all(|m| m["content"] != cards[1]["line"]));
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m["ref"]["kind"] == "report")
                    .count(),
                1
            );
            continue;
        }
        if action == "stop" {
            assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        } else if action == "steer" {
            let second = say(&core, "Skip the plan.").await;
            assert_eq!(second[0].data["delivery"], "steered");
            read(&mut response, &mut body, Some("event: tool.failed")).await;
            assert_eq!(f0(&frames(&body), "tool.failed")["call_id"], "plan");
        }
        release.send(()).unwrap();
        read(&mut response, &mut body, None).await;
        let all = frames(&body);
        let events = for_call(&all, "plan");
        let reports = get_json(&core, "/reports").await;
        if action == "save" {
            assert_eq!(
                events,
                [
                    "report.card",
                    "report.card",
                    "report.card",
                    "tool.started",
                    "message.started",
                    "tool.completed"
                ]
            );
            let card = data(&all, "report.card")[2];
            assert_eq!(
                card["line"],
                "Read the plan before moving the calendar this Friday."
            );
            assert!(!card.to_string().contains("Document only."));
            assert_eq!(
                f0(&all, "message.started")["message"]["ref"]["kind"],
                "report"
            );
            assert_eq!(arr(&reports["reports"]).len(), 1);
        } else {
            assert_eq!(events.last(), Some(&"tool.failed"), "{events:?}");
            assert_eq!(data(&all, "tool.failed").len(), 1);
            assert!(arr(&reports["reports"]).is_empty());
            if action == "stop" {
                ev_end(&all, "tool.failed run.cancelled done");
            } else {
                assert_eq!(reply_text(&all), "Done.");
            }
        }
    }
}

#[tokio::test]
async fn report_stream_keeps_a_steered_call_cancelled_when_its_id_is_repaired() {
    let (resume, gate) = mpsc::channel();
    let replies = vec![
        call1("plan", "tool_search", json!({"query": "report"})),
        Reply::PausedCall("plan".into(), "report".into(), PLAN.into(), gate),
        says("Skipped the plan."),
    ];
    let (db, m, core) = start_alpha("report_steer_reused_id", replies);
    let mut response = send(&core, "alpha", "Plan the move.").await;
    let mut body = String::new();
    read(&mut response, &mut body, Some("Read the plan")).await;
    assert_eq!(f0(&frames(&body), "report.card")["call_id"], "plan");
    assert_eq!(
        say(&core, "Skip the plan.").await[0].data["delivery"],
        "steered"
    );
    read(&mut response, &mut body, Some("event: tool.failed")).await;
    assert_eq!(f0(&frames(&body), "tool.failed")["call_id"], "plan");
    resume.send(()).unwrap();
    read(&mut response, &mut body, None).await;
    let all = frames(&body);
    done(&all);
    assert!(arr(&get_json(&core, "/reports").await["reports"]).is_empty());
    assert!(for_call(&all, "plan_dup1").is_empty());
    assert_eq!(data(&all, "tool.failed").len(), 1);
    assert!(result(&m, "plan_dup1").contains("interrupted the report"));
    let verdicts = db_col::<String>(
        &db,
        "SELECT evidence ->> 'rule' FROM permissions.decisions WHERE evidence ->> 'call' = 'plan_dup1'",
    )
    .await;
    assert_eq!(verdicts, ["policy.block.interrupted_report"]);
}

#[tokio::test]
async fn report_stream_clears_a_broken_call_before_retry_and_a_refused_repeat() {
    let call = |id: &str| {
        (
            id.to_owned(),
            "report".to_owned(),
            serde_json::from_str::<Value>(PLAN).unwrap(),
        )
    };
    let mut broken = call("broken");
    broken.2["title"] = json!("Interrupted plan");
    let mut replies = vec![Reply::BrokenCalls(vec![broken])];
    for id in ["one", "two", "three", "four"] {
        replies.push(Reply::Calls(vec![call(id)]));
    }
    replies.push(says("Done."));
    let (_db, _m, core, all) = ask("report_retry", replies, "Plan the move.").await;
    done(&all);
    for id in ["broken", "four"] {
        let events = for_call(&all, id);
        assert_eq!(events.first(), Some(&"report.card"));
        assert_eq!(events.last(), Some(&"tool.failed"));
    }
    assert_eq!(data(&all, "tool.failed").len(), 2);
    let failed = all.iter().position(|f| f.event == "tool.failed").unwrap();
    assert!(for_call(&all[..failed], "one").is_empty());
    assert_eq!(arr(&get_json(&core, "/reports").await["reports"]).len(), 3);
}
