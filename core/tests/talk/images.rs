use std::sync::mpsc;

use super::*;

fn image() -> Value {
    json!({"type": "image_url", "image_url": {"url": url()}})
}

async fn show(core: &Core, msg: &str) -> Vec<Frame> {
    frames(&whole(talk(core, "alpha", typed_with(msg, &[url()])).await).await)
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![];
    };
    entries
        .flatten()
        .flat_map(|e| {
            let p = e.path();
            if p.is_dir() { files_under(&p) } else { vec![p] }
        })
        .collect()
}

#[tokio::test]
async fn images_validation_storage_and_replay() {
    let empty_db =
        "SELECT (SELECT count(*) FROM talk.turns) + (SELECT count(*) FROM talk.messages)";
    // 1. Over 20 MiB rejected with 413 image_too_large; invalid image URLs rejected with 400 invalid_image.
    {
        let (db, m, core) = start_alpha("images_too_large", vec![]);
        let large = format!(
            "data:image/png;base64,{}",
            "A".repeat(20 * 1024 * 1024 - 21)
        );
        let (st, body) = post_json(
            &core,
            "/agents/alpha/talk",
            &typed_with("Look at this.", &[large]),
        )
        .await;
        assert!(
            st == 413
                && body["error"]["code"] == "image_too_large"
                && m.requests().is_empty()
                && db_one::<i64>(&db, empty_db).await == 0
        );
    }
    {
        let (db, m, core) = start_alpha("engine_images_invalid", vec![]);
        for entry in [
            "https://example.com/dot.png",
            "data:text/plain;base64,aGVsbG8=",
            "data:image/png,aGVsbG8=",
            "data:image/png;base64,",
        ] {
            let (st, body) = post_json(
                &core,
                "/agents/alpha/talk",
                &typed_with("What is this?", &[url(), entry.to_owned()]),
            )
            .await;
            assert!(
                st == 400 && body["error"]["code"] == "invalid_image",
                "{entry}"
            );
        }
        assert!(m.requests().is_empty() && db_one::<i64>(&db, empty_db).await == 0);
    }
    // 2. Stored as parts in native, streamed/history as [image], replayed in next turn.
    {
        let (db, m, core) = start_alpha("images_sent", rs! { says("A red dot.") });
        let f = show(&core, "What is this?").await;
        assert!(events(&f) == TURN_EVENTS);
        let summary = vs(&f[1].data["user_message"], "content");
        let text = summary.strip_suffix("\n[image]").unwrap();
        assert!(text.ends_with(" UTC\n\nWhat is this?"));
        let parts = json!([{"type": "text", "text": text}, image()]);
        let sent = requests(&m);
        let first = sent[0].last().unwrap();
        assert!(first["role"] == "user");
        let notes = vs(&first["content"][0], "text").strip_suffix(text).unwrap();
        assert!(notes.starts_with("Today is ") && notes.ends_with("\n\n"));
        assert!(first["content"].as_array().unwrap().len() == 2 && first["content"][1] == image());
        let row = db_row(
            &db,
            "SELECT content, native->'parts' FROM talk.messages WHERE role = 'user'",
        )
        .await;
        assert!(
            row.get::<_, String>(0) == summary && row.get::<_, Option<Value>>(1) == Some(parts)
        );
        let ans = f0(&f, "run.completed")["message_id"].clone();
        assert!(
            said(&hist(&core).await)
                == [
                    (
                        f[0].data["message_id"].clone(),
                        json!("user"),
                        json!(summary)
                    ),
                    (ans, json!("assistant"), json!("A red dot."))
                ]
        );
    }
    {
        let (_db, m, core) = start_alpha(
            "images_again",
            rs! { says("A red dot."), says("Still a red dot.") },
        );
        show(&core, "What is this?").await;
        say(&core, "And now?").await;
        let sent = requests(&m);
        assert!(sent.len() == 2);
        let (first, second) = (&sent[0], &sent[1]);
        assert!(
            first.last().unwrap()["content"][1] == image()
                && second.len() == first.len() + 2
                && second[..first.len()] == first[..]
        );
        assert!(
            second[first.len()] == json!({"role": "assistant", "content": "A red dot."})
                && second[first.len() + 1]["role"] == "user"
        );
        assert!(text_of(&second[first.len() + 1]).ends_with(" UTC\n\nAnd now?"));
    }
}

#[tokio::test]
async fn engine_images_blobs_steers_refusals_and_lines() {
    // 1. Opening image replayed; engine blobs removed or ignored; line rebuild keeps images.
    for (db_name, remove_blobs, rebuild_lines) in [
        ("engine_images_opening", false, false),
        ("engine_images_stored", true, false),
        ("engine_images_no_files", false, false),
        ("engine_images_lines", false, true),
    ] {
        let (db, m, core) = start_alpha(
            db_name,
            rs! { says("A red dot."), says("Still a red dot.") },
        );
        show(&core, "What is this?").await;
        if remove_blobs {
            fs::remove_dir_all(core.home.join("engine/blobs")).unwrap();
        }
        if rebuild_lines {
            assert!(db_exec(&db, "DELETE FROM talk.session_lines", &[]).await > 0);
            db.lina_core(&["data", "lines"]);
        }
        say(&core, "And now?").await;
        let sent = requests(&m);
        assert!(images(&sent[1]) == [url()]);
        if db_name == "engine_images_opening" {
            let first = sent[0].last().unwrap();
            assert!(
                first["role"] == "user"
                    && first["content"][1]["type"] == "image_url"
                    && first["content"][1]["image_url"]["url"] == url()
            );
            assert!(
                vs(&first["content"][0], "text").ends_with(" UTC\n\nWhat is this?")
                    && sent[1][..sent[0].len()] == sent[0][..]
            );
        } else if remove_blobs {
            let lines: Vec<String> = db_col(&db, "SELECT line FROM talk.session_lines").await;
            let data = url().split_once(',').unwrap().1.to_owned();
            assert!(
                lines.iter().any(|l| l.contains(&data))
                    && !lines.iter().any(|l| l.contains("blob:sha256:"))
            );
        } else if db_name == "engine_images_no_files" {
            let blobs = core.home.join("engine/blobs");
            until("blobs cleared", || async {
                files_under(&blobs).is_empty().then_some(())
            })
            .await;
        }
    }
    // 2. Steer carries image.
    {
        let (release, gate) = mpsc::channel();
        let (_db, m, core) = start_alpha(
            "engine_images_steer",
            rs! { Reply::Gated(vec!["Looking.".into()], gate), says("A red dot.") },
        );
        let (mut first, mut body) = (send(&core, "alpha", "Wait for it.").await, String::new());
        read(&mut first, &mut body, Some("event: assistant.delta")).await;
        show(&core, "What is this?").await;
        release.send(()).unwrap();
        read(&mut first, &mut body, None).await;
        let sent = requests(&m);
        assert!(sent.len() == 2 && images(&sent[0]).is_empty() && images(&sent[1]) == [url()]);
        has! { &sent[1].last().unwrap()["content"].to_string(); "What is this?" };
    }
    // 3. Model refusing images retried without them and remembered; stopped retry does not mark model.
    {
        let no_img = Reply::Status(
            400,
            json!({"error": {"message": "image input is not supported"}}).to_string(),
        );
        let r = rs! { no_img, says("I cannot see it."), says("Still not."), says("Now I see it.") };
        let db = alpha_db("engine_images_refused");
        let m = scripted_turns(r);
        m.models(["test-model", "another-model"]);
        let args = crate::server::owner_args(&scratch("engine_images_refused"));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let core = Core::start_with_args(&db, &m, &args);
        let turn = show(&core, "What is this?").await;
        say(&core, "And now?").await;
        let switched = switch_model(&core, "another-model", "medium").await;
        assert_eq!(switched.status(), 200);
        say(&core, "Try again.").await;
        assert!(events(&turn).contains(&"run.completed"));
        let sent = requests(&m);
        assert!(
            sent.len() == 4
                && images(&sent[0]) == [url()]
                && images(&sent[3]) == [url()]
                && images(&sent[1]).is_empty()
                && images(&sent[2]).is_empty()
        );
        let asked = sent[1].last().unwrap();
        assert!(
            text_of(asked).contains("What is this?")
                && asked["content"].to_string().contains("mage")
        );
    }
    {
        let (release, gate) = mpsc::channel();
        let bad = Reply::Status(
            400,
            json!({"error": {"message": "bad request"}}).to_string(),
        );
        let (_db, m, core) = start_alpha(
            "engine_images_stopped",
            rs! { bad, Reply::Gated(vec!["I cannot".into()], gate), says("A red dot.") },
        );
        let (mut turn, mut body) = (
            talk(&core, "alpha", typed_with("What is this?", &[url()])).await,
            String::new(),
        );
        read(&mut turn, &mut body, Some("event: assistant.delta")).await;
        assert!(stop(&core, "alpha", Some(TOKEN)).await.status() == 204);
        read(&mut turn, &mut body, None).await;
        drop(release);
        say(&core, "And now?").await;
        assert!(images(&requests(&m)[2]) == [url()]);
    }
}
