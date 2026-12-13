//! Pictures and references in the write field (lina#91): the history gives back what was typed and each part of a
//! message in the order sent, a picture is fetched by its place in the message, and `@` lists what an agent's work
//! folder holds.

use std::os::unix::fs::symlink;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::*;
use crate::input::session;

const FIRST: &[u8] = b"\x89PNG\r\n\x1a\nthe first picture";
const SECOND: &[u8] = b"\xff\xd8\xff\xe0the second picture";
const SECRET: &str = "sk-aB3dE5gH7jK9mN1pQaB3dE5gH7jK9m";

fn data_url(media: &str, bytes: &[u8]) -> String {
    format!("data:{media};base64,{}", STANDARD.encode(bytes))
}

async fn get(core: &Core, path: &str) -> reqwest::Response {
    client()
        .get(format!("{}{path}", api(core)))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
}

/// A message with one of every part the history shows, and a secret in its text.
fn every_part() -> Value {
    json!({"parts": [
        {"type": "text", "text": format!("Look at these, my key is {SECRET}.")},
        {"type": "image", "url": data_url("image/png", FIRST)},
        {"type": "screen_capture", "url": data_url("image/jpeg", SECOND)},
        {"type": "file", "name": "todo.txt", "media_type": "text/plain", "data": STANDARD.encode("buy milk\n")},
        {"type": "reference", "kind": "file", "target": "notes.txt"},
    ]})
}

fn shown_parts() -> Value {
    json!([
        {"type": "image"},
        {"type": "screen_capture"},
        {"type": "file", "name": "todo.txt", "media_type": "text/plain", "size": 9},
        {"type": "reference", "kind": "file", "target": "notes.txt"},
    ])
}

fn owner_message(history: &Value) -> &Value {
    arr(&history["messages"])
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()
}

async fn say_every_part(name: &str) -> (Database, Magpie, Core) {
    let db = alpha_db(name);
    fs::write(workdir(&db, name).join("notes.txt"), "Read me.\n").unwrap();
    let (m, core) = run(&db, rs! { says("Noted.") });
    done(&frames(
        &whole(talk(&core, "alpha", every_part()).await).await,
    ));
    (db, m, core)
}

#[tokio::test]
async fn the_history_gives_back_what_was_typed_and_each_part_in_the_order_sent() {
    let (db, _m, core) = say_every_part("write_field_history").await;
    let history = hist(&core).await;
    let sent = owner_message(&history);

    let typed =
        lina_core::permissions::redact::stored(&format!("Look at these, my key is {SECRET}."));
    assert!(
        !typed.contains(SECRET) && typed.starts_with("Look at these"),
        "{typed}"
    );
    assert_eq!(sent["text"], typed.as_str());
    assert_eq!(sent["parts"], shown_parts());

    let stored: String = db_one(
        &db,
        "SELECT content FROM talk.messages WHERE role = 'user' AND speaker = 'owner'",
    )
    .await;
    assert_eq!(
        sent["content"],
        stored.as_str(),
        "the content is what it was"
    );
    let (first, words) = stored.split_once("\n\n").unwrap();
    assert!(first.ends_with("UTC"), "{first:?}");
    for line in [
        "Look at these",
        "] source: todo.txt",
        "> buy milk",
        "> Read me.",
        "\n[image]\n[image]",
    ] {
        assert!(words.contains(line), "{line:?} is not in {words:?}");
    }
    let answer = arr(&history["messages"])
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap();
    assert!(
        answer.get("text").is_none() && answer.get("parts").is_none(),
        "{answer}"
    );
}

#[tokio::test]
async fn a_message_stored_before_its_text_was_kept_shows_neither_text_nor_parts() {
    let (db, _m, core) = say_every_part("write_field_legacy").await;
    db_exec(
        &db,
        "UPDATE talk.messages SET native = jsonb_set(native, '{input,parts}', '[{\"type\": \"text\"}, {\"type\": \"image\"}]')
         WHERE role = 'user'",
        &[],
    )
    .await;
    let history = hist(&core).await;
    let sent = owner_message(&history);
    assert!(
        sent.get("text").is_none() && sent.get("parts").is_none(),
        "{sent}"
    );
}

#[tokio::test]
async fn a_picture_is_given_back_as_it_was_sent_by_its_place_among_the_pictures() {
    let (_db, _m, core) = say_every_part("write_field_picture").await;
    let id = vs(owner_message(&hist(&core).await), "id").to_owned();
    let at = |agent: &str, id: &str, position: &str| {
        format!("/agents/{agent}/talk/messages/{id}/images/{position}")
    };

    for (position, media, bytes) in [("0", "image/png", FIRST), ("1", "image/jpeg", SECOND)] {
        let r = get(&core, &at("alpha", &id, position)).await;
        assert_eq!(r.status(), 200, "{position}");
        assert_eq!(r.headers()["content-type"], media);
        assert_eq!(r.headers()["cache-control"], "private, max-age=3600");
        let etag = r.headers()["etag"].to_str().unwrap().to_owned();
        assert_eq!(r.bytes().await.unwrap().as_ref(), bytes);
        let again = client()
            .get(format!("{}{}", api(&core), at("alpha", &id, position)))
            .header("x-lina-token", TOKEN)
            .header("if-none-match", etag)
            .send()
            .await
            .unwrap();
        assert_eq!(again.status(), 304);
    }

    let answer = vs(
        arr(&hist(&core).await["messages"])
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap(),
        "id",
    )
    .to_owned();
    for (what, path) in [
        ("a position past the pictures", at("alpha", &id, "2")),
        ("a position that is no number", at("alpha", &id, "first")),
        ("a negative position", at("alpha", &id, "-1")),
        ("a message that is not there", at("alpha", "nobody", "0")),
        (
            "a path out of the folder",
            at("alpha", "..%2F..%2Fetc%2Fhosts", "0"),
        ),
        ("an agent that is not there", at("nobody", &id, "0")),
        (
            "a message of the agent, not the owner's",
            at("alpha", &answer, "0"),
        ),
    ] {
        let r = get(&core, &path).await;
        assert_eq!(r.status(), 404, "{what}");
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["error"]["code"], "unknown_image", "{what}");
    }

    let text_only: String = {
        let r = talk(&core, "alpha", typed("No picture here.")).await;
        done(&frames(&whole(r).await));
        let history = hist(&core).await;
        vs(
            arr(&history["messages"])
                .iter()
                .rfind(|m| m["role"] == "user")
                .unwrap(),
            "id",
        )
        .to_owned()
    };
    assert_eq!(
        get(&core, &at("alpha", &text_only, "0")).await.status(),
        404
    );
}

#[tokio::test]
async fn another_agents_message_has_no_picture_to_fetch() {
    let db = database("write_field_other_agent");
    for agent in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    let (_m, core) = run(&db, rs! { says("Noted.") });
    done(&frames(
        &whole(talk(&core, "alpha", every_part()).await).await,
    ));
    let id = vs(owner_message(&hist(&core).await), "id").to_owned();
    let path = |agent: &str| format!("/agents/{agent}/talk/messages/{id}/images/0");
    assert_eq!(get(&core, &path("alpha")).await.status(), 200);
    assert_eq!(get(&core, &path("beta")).await.status(), 404);
}

#[tokio::test]
async fn a_picture_that_could_run_in_the_page_is_given_as_opaque_bytes() {
    let db = alpha_db("write_field_svg");
    let (_m, core) = run(&db, rs! { says("Noted.") });
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
    let body = typed_with("A drawing.", &[data_url("image/svg+xml", svg)]);
    done(&frames(&whole(talk(&core, "alpha", body).await).await));
    let id = vs(owner_message(&hist(&core).await), "id").to_owned();
    let r = get(&core, &format!("/agents/alpha/talk/messages/{id}/images/0")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "application/octet-stream");
    assert_eq!(r.bytes().await.unwrap().as_ref(), svg);
}

#[tokio::test]
async fn a_message_told_to_a_goal_shows_the_same_text_and_parts_in_the_items_history() {
    let db = alpha_db("write_field_goal");
    fs::write(
        workdir(&db, "write_field_goal").join("notes.txt"),
        "Read me.\n",
    )
    .unwrap();
    let open = call1(
        "open",
        "goal_open",
        json!({"title": "Plan the harvest", "purpose": "Honey to sell", "direction": "A date for the honey.", "expected": "A harvest date in June, named on the calendar."}),
    );
    let replies = rs! { ("app", open), ("app", says("Opened.")), ("goal", says("Planning.")), ("goal", says("Planning.")), ("goal", says("Planning.")) };
    let m = Magpie::keyed(session, replies);
    let core = Core::start(&db, &m);
    done(&say(&core, "Plan the harvest.").await);
    let goal: String = db_one(&db, "SELECT goal_id::text FROM goals.goals").await;

    let told = client()
        .post(format!("{}/goals/items/{goal}/talk", api(&core)))
        .header("x-lina-token", TOKEN)
        .json(&every_part())
        .send()
        .await
        .unwrap();
    assert_eq!(told.status(), 200);
    assert!(told.text().await.unwrap().contains("event: run.completed"));

    let history = get_json(&core, &format!("/goals/items/{goal}/talk")).await;
    let sent = owner_message(&history);
    let typed =
        lina_core::permissions::redact::stored(&format!("Look at these, my key is {SECRET}."));
    assert_eq!(sent["text"], typed.as_str());
    assert_eq!(sent["parts"], shown_parts());
    let id = vs(sent, "id");
    let r = get(&core, &format!("/agents/alpha/talk/messages/{id}/images/1")).await;
    assert_eq!(r.bytes().await.unwrap().as_ref(), SECOND);
}

async fn listed(core: &Core, agent: &str, q: &str) -> Vec<String> {
    let r = get(core, &format!("/agents/{agent}/talk/references?q={q}")).await;
    assert_eq!(r.status(), 200, "{q}");
    let body: Value = r.json().await.unwrap();
    arr(&body["files"])
        .iter()
        .map(|f| vs(f, "path").to_owned())
        .collect()
}

fn put(folder: &Path, path: &str, text: &str) {
    let path = folder.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[tokio::test]
async fn at_lists_the_files_of_the_work_folder_that_a_reference_would_read() {
    let _ = fs::remove_dir_all(tmp().join("write_field_listing"));
    let _ = fs::remove_dir_all(tmp().join("write_field_listing_outside"));
    let db = alpha_db("write_field_listing");
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let folder = workdir(&db, "write_field_listing");
    let outside = tmp().join("write_field_listing_outside");
    fs::create_dir_all(&outside).unwrap();
    put(&outside, "secret.txt", "Not for the list.\n");
    put(&folder, "a.txt", "The a file.\n");
    put(&folder, ".gitignore", "Ignored build output.\n");
    put(&folder, "docs/guide.md", "The guide.\n");
    put(&folder, "docs/deep/Notes.TXT", "The notes.\n");
    put(&folder, ".hidden/x.txt", "In a dot folder.\n");
    put(&folder, "node_modules/pkg/index.js", "A package.\n");
    put(&folder, "target/out.txt", "A build.\n");
    put(&folder, ".env", "TOKEN=abc\n");
    symlink(outside.join("secret.txt"), folder.join("linked.txt")).unwrap();
    symlink(&outside, folder.join("linked_dir")).unwrap();
    let (m, core) = run(&db, rs! { says("Noted.") });

    let all = [
        ".gitignore",
        "a.txt",
        "docs/deep/Notes.TXT",
        "docs/guide.md",
    ];
    assert_eq!(listed(&core, "alpha", "").await, all);
    assert_eq!(
        listed(&core, "alpha", "NOTES").await,
        ["docs/deep/Notes.TXT"]
    );
    assert_eq!(listed(&core, "alpha", "docs%2F").await, &all[2..]);
    assert!(listed(&core, "alpha", "zzz").await.is_empty());
    assert!(
        listed(&core, "beta", "").await.is_empty(),
        "no work folder, no files"
    );
    assert_eq!(
        get(&core, "/agents/nobody/talk/references").await.status(),
        404
    );

    let parts: Vec<Value> = all
        .iter()
        .map(|path| json!({"type": "reference", "kind": "file", "target": path}))
        .collect();
    let body = json!({"parts": parts});
    done(&frames(&whole(talk(&core, "alpha", body).await).await));
    let said = last_said(m.requests().last().unwrap());
    assert!(!said.contains("References not expanded"), "{said}");
    for read in [
        "Ignored build output.",
        "The a file.",
        "The guide.",
        "The notes.",
    ] {
        assert!(said.contains(read), "{read:?} is not in {said:?}");
    }
}

#[tokio::test]
async fn a_listing_gives_the_first_fifty_paths_and_reads_five_thousand_entries_at_most() {
    let _ = fs::remove_dir_all(tmp().join("write_field_cap"));
    let db = alpha_db("write_field_cap");
    let folder = workdir(&db, "write_field_cap");
    for n in 0..120 {
        put(&folder, &format!("few/f{n:04}.txt"), "");
    }
    let (_m, core) = run(&db, rs! { says("Noted.") });
    let want: Vec<String> = (0..50).map(|n| format!("few/f{n:04}.txt")).collect();
    assert_eq!(listed(&core, "alpha", "").await, want);
    put(&folder, "zz/last.txt", "");
    assert_eq!(listed(&core, "alpha", "last").await, ["zz/last.txt"]);

    // A folder that holds the whole budget is read first, in path order: nothing is left for the one after it.
    for n in 0..5000 {
        put(&folder, &format!("many/m{n:04}.txt"), "");
    }
    assert!(
        listed(&core, "alpha", "last").await.is_empty(),
        "the walk had no entry left to read zz"
    );
    assert_eq!(listed(&core, "alpha", "f0119").await, ["few/f0119.txt"]);
}
