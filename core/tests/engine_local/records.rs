//! Typed records on the served path (lina#10): the owner's message, the agent's `record` call at the engine boundary, and
//! the owner's reads over HTTP. Every type, value and picture here is invented.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use lina_core::memory::records::{self, Contract, RecordType};
use lina_core::store::Store;
use sha2::{Digest as _, Sha256};

use super::*;

const DAY: &str = "2026-12-05";

async fn declare(c: &TurnCtx) {
    let snack = json!({"title": "Snack", "fields": [
        {"name": "name", "type": "text", "required": true},
        {"name": "energy", "type": "number", "required": true, "unit": "kcal", "total": true},
        {"name": "shared", "type": "boolean"},
    ]});
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let version = store
        .shared(async |tx| {
            let name = RecordType::parse("snack").unwrap();
            records::declare(tx, &name, &Contract::parse(snack).unwrap()).await
        })
        .await
        .unwrap();
    assert_eq!(version, 1);
}

fn text(words: &str) -> Value {
    json!({"type": "text", "text": words})
}

fn snack(fields: Value) -> Value {
    json!({"action": "add", "record_type": "snack", "day": DAY, "fields": fields})
}

/// One message of the owner's and the tool calls the agent makes in its turn, with each call's result.
async fn turn(c: &TurnCtx, name: &str, parts: Value, calls: &[(&str, Value)]) -> Vec<Value> {
    let ids: Vec<String> = (0..calls.len()).map(|n| format!("{name}-{n}")).collect();
    let mut frames = Vec::new();
    for (id, (tool, arguments)) in ids.iter().zip(calls) {
        frames.push(tool_call(id, tool, arguments.clone()));
        frames.push(json!({"type": "wait", "for": "tool_result"}));
    }
    frames.push(answer_frame(&format!("end-{name}"), None, "Noted."));
    c.stand_in.next(&frames);
    post_body(c.core.agents.clone(), json!({"parts": parts})).await;
    ids.iter()
        .map(|id| serde_json::from_str(c.answer(id)["text"].as_str().unwrap()).unwrap())
        .collect()
}

async fn get(c: &TurnCtx, path: &str) -> reqwest::Response {
    client()
        .get(format!("{}{path}", api(&c.core)))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
}

async fn day(c: &TurnCtx) -> Value {
    let path = format!("/memory/records?record_type=snack&from={DAY}&to={DAY}");
    let answer = get(c, &path).await;
    assert_eq!(answer.status(), 200);
    answer.json().await.unwrap()
}

/// The one line a refused call answers with.
fn refused(result: &Value) -> &str {
    let line = result["error"]
        .as_str()
        .unwrap_or_else(|| panic!("not refused: {result}"));
    assert!(!line.contains('\n'), "{line}");
    line
}

#[tokio::test]
async fn a_line_becomes_one_entry_in_its_turn_and_the_day_total_is_read_from_the_entries() {
    let c = TurnCtx::new("records_line").await;
    declare(&c).await;
    let soup = json!({"name": "Leek soup", "energy": 210.5});
    let made = turn(
        &c,
        "line",
        json!([text("Leek soup, 210.5 kcal, and a pear I cannot judge.")]),
        &[
            ("record", snack(soup.clone())),
            ("record", snack(soup)),
            ("record", snack(json!({"name": "Pear"}))),
            (
                "record",
                snack(json!({"name": "Pear", "energy_total": 300})),
            ),
            (
                "record",
                snack(json!({"name": "Pear", "energy": "300 kcal"})),
            ),
        ],
    )
    .await;

    let entry = &made[0]["entry"];
    assert_eq!(
        (&entry["grade"], &entry["day"]),
        (&json!("owner"), &json!(DAY))
    );
    assert_eq!(entry["unknown"], json!([]));
    assert_eq!(
        made[1],
        json!({"entry": entry, "known": true}),
        "the same call again"
    );
    let pear = &made[2]["entry"];
    assert_eq!(pear["unknown"], json!(["energy"]));
    assert_eq!(
        pear["fields"][1],
        json!({"name": "energy", "value": null, "unit": "kcal"})
    );
    assert!(refused(&made[3]).contains("energy_total"));
    assert!(refused(&made[4]).contains("energy must be a number in kcal"));

    let read = day(&c).await;
    assert_eq!(
        read["entries"],
        json!([entry, pear]),
        "a refused call writes nothing"
    );
    let total = json!([{"day": DAY, "field": "energy", "unit": "kcal", "value": 210.5, "entries": 1, "unknown": [pear["id"]]}]);
    assert_eq!(read["totals"], total);

    let listed = turn(
        &c,
        "list",
        json!([text("What did I eat?")]),
        &[(
            "record",
            json!({"action": "list", "record_type": "snack", "day": DAY}),
        )],
    )
    .await;
    assert_eq!(listed[0], read);

    let open = client()
        .get(format!(
            "{}/memory/records/{}",
            api(&c.core),
            entry["id"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(open.status(), 401, "a record is served to the owner only");
}

#[tokio::test]
async fn a_photo_becomes_one_entry_that_shows_it_until_its_message_is_forgotten() {
    let c = TurnCtx::new("records_photo").await;
    declare(&c).await;
    let photos: [&[u8]; 3] = [b"first picture", b"second picture", b"picture file"];
    let picture = |bytes: &[u8]| json!({"type": "image", "url": format!("data:image/png;base64,{}", STANDARD.encode(bytes))});
    let file = json!({"type": "file", "name": "plate.jpg", "media_type": "image/jpeg", "data": STANDARD.encode(photos[2])});
    let with = |photo: usize| {
        let mut call = snack(json!({"name": "Toast", "energy": null}));
        call["photo"] = json!(photo);
        ("record", call)
    };
    let made = turn(
        &c,
        "photo",
        json!([
            text("My toast."),
            picture(photos[0]),
            file,
            picture(photos[1])
        ]),
        &[with(0), with(1), with(2), with(3)],
    )
    .await;

    // Photos count in the order they were sent, the image file among them.
    for (result, (bytes, media)) in made.iter().zip([
        (photos[0], "image/png"),
        (photos[2], "image/jpeg"),
        (photos[1], "image/png"),
    ]) {
        let id = result["entry"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{result}"));
        assert_eq!(result["entry"]["unknown"], json!(["energy"]));
        let shown = get(&c, &format!("/memory/records/{id}/photo")).await;
        assert_eq!(
            (shown.status().as_u16(), &shown.headers()["content-type"]),
            (200, &media.parse().unwrap())
        );
        assert_eq!(shown.bytes().await.unwrap(), bytes);
    }
    assert!(refused(&made[3]).contains("it has 3"));
    let kept: i64 = c
        .scalar("SELECT count(*) FROM memory.record_entries", &[])
        .await;
    assert_eq!(kept, 3);

    let source = made[0]["entry"]["sources"][0]["message"].as_str().unwrap();
    let forgotten = turn(
        &c,
        "forget",
        json!([text(&format!("Forget {source}"))]),
        &[("forget", json!({"refs": [source]}))],
    )
    .await;
    assert_eq!(forgotten[0]["forgotten"], json!([source]));
    let id = made[0]["entry"]["id"].as_str().unwrap();
    for path in ["", "/photo"] {
        assert_eq!(
            get(&c, &format!("/memory/records/{id}{path}"))
                .await
                .status(),
            404
        );
    }
    assert_eq!(day(&c).await, json!({"entries": [], "totals": []}));
}

#[tokio::test]
async fn a_photo_above_the_large_file_threshold_is_kept_by_its_content_hash() {
    let c = TurnCtx::new("records_large_photo").await;
    declare(&c).await;
    let bytes: Vec<u8> = (0..9 * 1024 * 1024).map(|i| (i * 7 % 251) as u8).collect();
    let sha256 = base16ct::lower::encode_string(&Sha256::digest(&bytes));
    let ask = json!({"sha256": sha256, "size": bytes.len()});
    let (status, upload) = exchange(
        client()
            .post(format!("{}/talk/files", api(&c.core)))
            .json(&ask),
    )
    .await;
    assert_eq!(status, 202, "{upload}");
    let origin = api(&c.core).strip_suffix("/api/lina").unwrap();
    let put = format!("{origin}{}", upload["url"].as_str().unwrap());
    let put = client().put(put).body(bytes.clone()).send().await.unwrap();
    assert_eq!(put.status(), 204);

    let part = json!({"type": "file", "name": "plate.png", "media_type": "image/png", "sha256": sha256, "size": bytes.len()});
    let mut call = snack(json!({"name": "Rice", "energy": 400}));
    call["photo"] = json!(0);
    let made = turn(
        &c,
        "large",
        json!([text("Rice."), part]),
        &[("record", call)],
    )
    .await;
    let entry = &made[0]["entry"];
    assert_eq!(
        entry["sources"][0]["sha256"],
        sha256.as_str(),
        "{}",
        made[0]
    );

    let path = format!("/memory/records/{}/photo", entry["id"].as_str().unwrap());
    let (status, address) = exchange(client().get(format!("{}{path}", api(&c.core)))).await;
    assert_eq!((status, &address["sha256"]), (200, &json!(sha256)));
    let object = client()
        .get(format!("{origin}{}", address["url"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(object.headers()["content-type"], "image/png");
    assert!(object.bytes().await.unwrap() == bytes);
}

#[tokio::test]
async fn text_from_outside_never_becomes_an_entry_of_the_person() {
    let c = TurnCtx::new("records_outside").await;
    declare(&c).await;
    let passed =
        json!({"type": "forwarded", "from": "Ann", "text": "Ate a Walnut cake, 640 kcal."});
    let cake = snack(json!({"name": "Walnut cake", "energy": 640}));
    let only = turn(&c, "only", json!([passed]), &[("record", cake.clone())]).await;
    assert!(refused(&only[0]).contains("no message of the person's own"));
    let mixed = turn(
        &c,
        "mixed",
        json!([text("Look what Ann had."), passed]),
        &[("record", cake)],
    )
    .await;
    assert!(refused(&mixed[0]).starts_with("name appears only in forwarded or pasted text"));
    assert_eq!(day(&c).await["entries"], json!([]));
    assert_eq!(
        c.scalar::<i64>("SELECT count(*) FROM memory.record_entries", &[])
            .await,
        0
    );
}
