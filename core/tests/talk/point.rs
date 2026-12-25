use std::sync::OnceLock;

use lina_core::goals;
use lina_core::store::StoreError;
use lina_core::talk::point;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::*;

fn nullable(node: Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.into_iter().map(nullable).collect()),
        Value::Object(members) => {
            let null = members.get("nullable") == Some(&json!(true));
            let mut out: serde_json::Map<String, Value> = members
                .into_iter()
                .filter(|(k, _)| k != "nullable")
                .map(|(k, v)| (k, nullable(v)))
                .collect();
            if let Some(kind) = out.get_mut("type").filter(|_| null) {
                *kind = json!([kind.clone(), "null"]);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn report_validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value = serde_norway::from_str(include_str!("../../../contracts/openapi/goals.yaml")).unwrap();
        let schema = json!({"$ref": "#/components/schemas/CoreReport", "components": nullable(contract["components"].clone())});
        jsonschema::draft7::new(&schema).unwrap()
    })
}

fn pos(frames: &[Frame], event: &str, msg: &Value) -> usize {
    frames
        .iter()
        .position(|f| {
            f.event == event && (f.data["message_id"] == *msg || f.data["message"]["id"] == *msg)
        })
        .unwrap()
}

#[tokio::test]
async fn report_documents_cards_and_invalid_calls() {
    // 1. Report created, pointed at in stream & history, validated against CoreReport schema.
    {
        let plan = json!({"title": "Plan for the calendar move", "summary": "Three steps move the calendar to the new server without a lost event.", "body": "# Plan\n\n1. Copy the events.\n2. Check the copy.\n3. Switch the address.", "line": "Read the plan and tell me yes or no."});
        let r = rs! { Reply::Said(vec!["I wrote the plan.".into()], vec![("call_report".into(), "report".into(), plan.to_string())]), says("Tell me when you have read it.") };
        let (_db, _m, core, f) = ask("talk_report", r, "Plan the calendar move.").await;
        let started = data(&f, "message.started");
        let pointing: Vec<_> = started
            .iter()
            .map(|s| &s["message"])
            .filter(|m| m.get("ref").is_some())
            .collect();
        assert!(pointing.len() == 1);
        let rep = vs(
            pointing[0]["ref"]
                .as_object()
                .map(|_| &pointing[0]["ref"])
                .unwrap(),
            "id",
        )
        .to_owned();
        assert!(pointing[0]["ref"] == json!({"kind": "report", "id": rep}));
        let hex = rep.strip_prefix("rep_").unwrap();
        assert!(hex.len() == 12 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        let (pointed, short, last) = (
            &pointing[0]["id"],
            &started[0]["message"]["id"],
            &f0(&f, "run.completed")["message_id"],
        );
        let (at_s, at_c) = (
            pos(&f, "message.started", pointed),
            pos(&f, "assistant.completed", pointed),
        );
        assert!(
            f[at_c].data["content"] == plan["line"]
                && at_c == at_s + 1
                && at_c < pos(&f, "message.started", last)
        );
        let h = hist(&core).await;
        let exp = [
            (
                f[0].data["message_id"].clone(),
                json!("user"),
                f[1].data["user_message"]["content"].clone(),
            ),
            (
                short.clone(),
                json!("assistant"),
                json!("I wrote the plan."),
            ),
            (pointed.clone(), json!("assistant"), plan["line"].clone()),
            (
                last.clone(),
                json!("assistant"),
                json!("Tell me when you have read it."),
            ),
        ];
        assert!(said(&h) == exp);
        let msgs = h["messages"].as_array().unwrap();
        assert!(
            msgs[2]["ref"] == json!({"kind": "report", "id": rep})
                && msgs[1].get("ref").is_none()
                && msgs[3].get("ref").is_none()
        );
        let served = get_json(&core, &format!("/reports/{rep}")).await;
        if let Err(e) = report_validator().validate(&served) {
            panic!("{served}: {e}");
        }
        assert!(
            served["id"] == rep
                && served["title"] == plan["title"]
                && served["summary"] == plan["summary"]
                && served["body"] == plan["body"]
                && served["agent"] == "alpha"
                && served["item_id"].is_null()
                && served["version"] == 1
        );
    }
    // 2. Report pointed at by line when said alone and served.
    {
        const LINE: &str =
            "Read the plan carefully and tell me whether the calendar move can wait until Friday.";
        let args = format!(r#"{{"title":"Plan","summary":"Short.","body":"Hi.","line":"{LINE}"}}"#);
        let r = rs! { Reply::Said(vec![], vec![("call_report".into(), "report".into(), args)]), says("Tell me when you have read it.") };
        let (_db, _m, core, f) = ask("talk_report_card", r, "Plan the calendar move.").await;
        let pointing = data(&f, "message.started")
            .into_iter()
            .find(|s| s["message"].get("ref").is_some())
            .unwrap();
        assert!(pointing["message"]["ref"]["kind"] == "report");
        let at_s = pos(&f, "message.started", &pointing["message"]["id"]);
        assert!(f[at_s + 1].event == "assistant.completed" && f[at_s + 1].data["content"] == LINE);
        let h = hist(&core).await;
        let reps: Vec<_> = h["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["ref"]["kind"] == "report")
            .collect();
        assert!(reps.len() == 1 && reps[0]["content"] == LINE);
        let served = get_json(
            &core,
            &format!("/reports/{}", vs(&pointing["message"]["ref"], "id")),
        )
        .await;
        assert!(
            served["title"] == "Plan" && served["summary"] == "Short." && served["body"] == "Hi."
        );
    }
    // 3. Invalid JSON or discarded report call stores no report.
    let bad = |id: &str| Reply::Said(vec![], vec![(id.into(), "report".into(), "{".into())]);
    for (db_name, replies, exp_failed, exp_call) in [
        (
            "talk_report_invalid",
            rs! { bad("call_1"), bad("call_2"), bad("call_3"), says("Done.") },
            3,
            "call_3",
        ),
        (
            "talk_report_discarded",
            rs! { bad("call_bad"), says("No report.") },
            1,
            "call_bad",
        ),
    ] {
        let (_db, _m, core, f) = ask(db_name, replies, "Plan the calendar move.").await;
        let failed: Vec<_> = data(&f, "tool.failed")
            .iter()
            .filter_map(|f| f["call_id"].as_str())
            .collect();
        assert!(
            failed.len() >= exp_failed
                && failed.contains(&exp_call)
                && data(&f, "error").is_empty()
        );
        assert!(
            data(&f, "message.started")
                .iter()
                .all(|s| s["message"].get("ref").is_none())
        );
        assert!(
            get_json(&core, "/reports").await["reports"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn a_card_is_written_once_and_its_item_changes_without_it() {
    let (db, _m, core, _) = ask("talk_card", rs! { says("Hello.") }, "Hi.").await;
    let conv: Uuid = vs(&hist(&core).await, "session_id").parse().unwrap();
    let (st, own) = (store(&db).await, AgentId::new("alpha"));
    let goal = st.scoped(&own, async |tx| {
        let q = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.') RETURNING conversation_id";
        let place: Uuid = tx.query_one(q, &[]).await?.get(0);
        goals::goal_open(tx, &own, place, "Move the calendar", "do it", None, None).await
    }).await.unwrap();
    let card = async || {
        st.scoped(&own, async |tx| point::card(tx, conv, goal.0, None).await)
            .await
            .unwrap()
    };
    let text = async || {
        client()
            .get(format!("{}/alpha/talk", core.agents))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let uid = card().await.expect("first card");
    let src: String = q1(
        &db,
        "SELECT source FROM talk.messages WHERE uid = $1",
        &[&uid],
    )
    .await;
    assert!(src == "core" && uid.starts_with("core:alpha:"));
    let before = text().await;
    let mut last = serde_json::from_str::<Value>(&before).unwrap()["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(
        last.as_object_mut()
            .unwrap()
            .remove("timestamp")
            .unwrap()
            .is_number()
    );
    assert!(
        last == json!({"id": uid, "role": "assistant", "content": "", "ref": {"kind": "item", "id": goal.0.to_string()}})
    );
    assert!(
        card().await.is_none()
            && text().await == before
            && item_json(&core, &goal.0.to_string()).await["state"] == "running"
    );
    assert!(
        st.scoped(&own, async |tx| goals::goal_stop(
            tx,
            goal,
            "person said stop"
        )
        .await)
            .await
            .unwrap()
    );
    assert!(
        text().await == before && item_json(&core, &goal.0.to_string()).await["state"] == "stopped"
    );
    let refused = st.scoped(&own, async |tx| {
        let sql = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, native) VALUES ('agent:alpha:second-card', 'agent', 'alpha', $1, $1, 'assistant', 'agent', '', '', jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', $2::text)))";
        tx.execute(sql, &[&conv.to_string(), &goal.0.to_string()]).await?;
        Ok(())
    }).await;
    let Err(StoreError::Postgres(err)) = refused else {
        panic!("{refused:?}")
    };
    let db_err = err.as_db_error().unwrap();
    assert!(
        *db_err.code() == SqlState::UNIQUE_VIOLATION
            && db_err.constraint() == Some("messages_one_card")
    );
}

#[tokio::test]
async fn report_pictures_are_saved_together_from_the_working_folder() {
    let db = alpha_db("talk_report_pictures");
    let (folder, outside) = folders(&db, "report_pictures");
    fs::create_dir_all(&outside).unwrap();
    let pixel = image::RgbImage::from_pixel(2, 1, image::Rgb([32, 64, 128]));
    let formats = [
        ("png", "png"),
        ("jpg", "jpeg"),
        ("gif", "gif"),
        ("webp", "webp"),
    ];
    let mut originals = Vec::new();
    for (suffix, _) in formats {
        let path = folder.join(format!("map.{suffix}"));
        image::DynamicImage::ImageRgb8(pixel.clone())
            .save(&path)
            .unwrap();
        originals.push(fs::read(&path).unwrap());
    }
    fs::write(outside.join("other.png"), &originals[0]).unwrap();
    std::os::unix::fs::symlink(outside.join("other.png"), folder.join("link.png")).unwrap();
    fs::write(folder.join("bad.png"), b"<svg/>").unwrap();
    fs::write(folder.join("wrong.jpg"), &originals[0]).unwrap();
    fs::write(folder.join("other.svg"), &originals[0]).unwrap();
    fs::File::create(folder.join("large.png"))
        .unwrap()
        .set_len(21 * 1024 * 1024)
        .unwrap();
    let report = |id: &str, body: &str| {
        call(
            id,
            "report",
            json!({"title":"Map", "summary":"Routes", "line":"Read it.", "body":body}),
        )
    };
    let invalid = [
        "link.png",
        "../report_pictures_home/other.png",
        "bad.png",
        "wrong.jpg",
        "other.svg",
        "large.png",
    ];
    let mut calls = invalid
        .iter()
        .enumerate()
        .map(|(i, target)| {
            report(
                &format!("bad_{i}"),
                &format!("![ok](map.png) ![bad]({target})"),
            )
        })
        .collect::<Vec<_>>();
    calls.push(report("maps", "![A](map.png \"Start\") ![B](map.jpg) ![C](map.gif) ![D](map.webp)\n\n`![example](missing.png)`"));
    let (model, core) = run(&db, vec![Reply::Calls(calls), says("Done.")]);
    say_ok(&core, "Prepare the map.").await;
    for i in 0..invalid.len() {
        assert!(res_in(&model.requests(), &format!("bad_{i}"))["error"].is_string());
    }
    let listed = get_json(&core, "/reports").await;
    let reports = listed["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    let path = format!("/reports/{}", vs(&reports[0], "id"));
    assert_eq!(
        get_json(&core, &path).await["body"],
        "![A](images/0 \"Start\") ![B](images/1) ![C](images/2) ![D](images/3)\n\n`![example](missing.png)`"
    );
    for (i, (suffix, mime)) in formats.iter().enumerate() {
        fs::remove_file(folder.join(format!("map.{suffix}"))).unwrap();
        let response = client()
            .get(format!("{}{path}/images/{i}", api(&core)))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()["content-type"], format!("image/{mime}"));
        assert_eq!(response.bytes().await.unwrap().as_ref(), originals[i]);
    }
}

#[tokio::test]
async fn a_report_over_the_phone_read_is_refused_unsaved_until_its_detail_is_folded() {
    let db = alpha_db("report_length");
    let make = |id: &str, body: String| {
        call1(
            id,
            "report",
            json!({"title":"Plan", "summary":"Steps", "line":"Read it.", "body":body}),
        )
    };
    let (shown, detail) = ("가".repeat(8_000), "나".repeat(4_000));
    // The fold title is always shown, so the open text leaves room for 부록.
    let folded = format!("{}\n\n```lina:fold 부록\n{detail}\n```", "가".repeat(7_998));
    let (model, core) = run(
        &db,
        vec![
            call1("guide", "report_guide", json!({})),
            make("long", format!("{shown}{detail}")),
            make("folded", folded.clone()),
            says("Saved."),
        ],
    );
    say_ok(&core, "Write the plan.").await;
    let guide = res_in(&model.requests(), "guide");
    let guide = guide["guide"].as_str().unwrap();
    assert!(guide.contains("8,000") && guide.contains("\n# Korean Protocol\n"));
    let refused = res_in(&model.requests(), "long");
    let refused = refused["error"].as_str().unwrap();
    assert!(
        refused.contains("12000") && refused.contains("lina:fold"),
        "{refused}"
    );
    let listed = get_json(&core, "/reports").await;
    let reports = listed["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    let path = format!("/reports/{}", vs(&reports[0], "id"));
    assert_eq!(get_json(&core, &path).await["body"], folded);
}

#[tokio::test]
async fn a_report_is_refused_when_only_the_fold_title_is_over_the_limit() {
    let db = alpha_db("report_fold_title");
    let make = |id: &str, body: String| {
        call1(
            id,
            "report",
            json!({"title":"Plan", "summary":"Steps", "line":"Read it.", "body":body}),
        )
    };
    let title = "가".repeat(8_001);
    let body = format!("```lina:fold {title}\n나\n```");
    let (model, core) = run(
        &db,
        vec![make("long_title", body), says("Saved.")],
    );
    say_ok(&core, "Write the plan.").await;
    let refused = res_in(&model.requests(), "long_title");
    let refused = refused["error"].as_str().unwrap();
    assert!(
        refused.contains("8001") && refused.contains("lina:fold"),
        "{refused}"
    );
    let listed = get_json(&core, "/reports").await;
    assert_eq!(listed["reports"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn report_picture_limits_are_inclusive_and_rejections_leave_no_report_or_pointer() {
    let db = alpha_db("report_limits");
    let folder = workdir(&db, "report_limits");
    let path = folder.join("small.jpg");
    image::RgbImage::new(1, 1).save(&path).unwrap();
    let jpeg = fs::read(path).unwrap();
    let limit = 20 * 1024 * 1024;
    for (name, size) in [("part.jpg", limit / 16), ("extra.jpg", limit / 16 + 1)] {
        let mut file = jpeg[..2].to_vec();
        while file.len() + jpeg.len() - 2 < size {
            let segment = (size - file.len() - jpeg.len() + 2).min(32768);
            file.extend([0xff, 0xfe]);
            file.extend(u16::try_from(segment - 2).unwrap().to_be_bytes());
            file.resize(file.len() + segment - 4, b'x');
        }
        file.extend(&jpeg[2..]);
        fs::write(folder.join(name), file).unwrap();
    }
    let make = |id: &str, body: String| {
        call1(
            id,
            "report",
            json!({"title":"Map", "summary":"Routes", "line":"Read it.", "body":body}),
        )
    };
    let part = "![map](part.jpg) ";
    let (model, core) = run(
        &db,
        vec![
            make("count", "![map](small.jpg) ".repeat(17)),
            says("Too many."),
            make("bytes", part.repeat(15) + "![map](extra.jpg)"),
            says("Too large."),
            make("exact", part.repeat(16)),
            says("Saved."),
        ],
    );
    for id in ["count", "bytes"] {
        say_ok(&core, id).await;
        assert!(res_in(&model.requests(), id)["error"].is_string());
        for table in [
            "goals.reports",
            "goals.report_versions",
            "goals.report_images",
            "talk.messages WHERE native->'ref'->>'kind' = 'report'",
            "public.events WHERE source = 'reports'",
        ] {
            assert_eq!(db_cnt(&db, table).await, 0, "{id}: {table}");
        }
    }
    say_ok(&core, "exact").await;
    assert_eq!(db_cnt(&db, "goals.report_images").await, 16);
    assert_eq!(
        db_one::<i64>(
            &db,
            "SELECT sum(octet_length(bytes)) FROM goals.report_images"
        )
        .await,
        limit as i64
    );
}
