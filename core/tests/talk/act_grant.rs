//! A yes to an agent's question about an act is the grant for that act (lina#610): the act runs once with no second
//! card, another act still follows the rules, and an act on the approval floor asks on its own card all the same.
//!
//! Every turn here runs with fake senders first on the terminal's PATH. Each fake only writes its name and arguments
//! to a log, so an act on the floor that ran by mistake sends nothing and shows in the log. A turn first asks the
//! terminal which programs it finds, and the test stops there unless every one is a fake. The core runs with an empty
//! home of its own: the engine's terminal sources the home's shell rc, whose PATH would otherwise put a real `gh` or
//! `curl` of the host in front of the fakes.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::*;
use crate::server::{OTHER_ADDRESS, OWNER_ADDRESS};

/// Programs that deliver to other people or reach other machines. `git` passes everything but `push` to the real one.
const SENDERS: [&str; 8] = [
    "mail", "mailx", "sendmail", "curl", "wget", "ssh", "scp", "gh",
];

/// Turns on the check that an approval needs a passkey.
const PASSKEY_ON: &str = r#"INSERT INTO public.settings (rev, by, base, settings)
    VALUES (1, '{"kind": "cli", "principal": "owner", "device": "local"}', 0, '{"approvals": {"passkey": true}}')"#;

pub(super) struct Fakes {
    dir: PathBuf,
}

impl Fakes {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "lina-fakes-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let write = |program: &str, body: &str| {
            let path = dir.join(program);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        // The terminal may write only in its conversation's scratch directory.
        let logged = r#"echo "$(basename "$0") $*" >> "$TMPDIR/calls.log""#;
        for program in SENDERS {
            write(program, &format!("{logged}\nexit 0"));
        }
        write(
            "git",
            &format!("if [ \"$1\" = push ]; then {logged}; exit 0; fi\nexec /usr/bin/git \"$@\""),
        );
        Self { dir }
    }

    /// A home with no shell rc, so the terminal keeps [`Fakes::path`].
    fn home(&self) -> PathBuf {
        let home = self.dir.join("home");
        fs::create_dir_all(&home).unwrap();
        home
    }

    fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.dir.display())
    }

    /// What `command -v` finds for each sender and `git`, as the guard turn asks the terminal.
    fn expected(&self) -> String {
        SENDERS
            .iter()
            .chain(["git"].iter())
            .map(|p| format!("{}\n", self.dir.join(p).display()))
            .collect()
    }

    /// Fails unless every sender resolves to its fake under [`Fakes::path`].
    fn check(&self) {
        let out = Command::new("/bin/bash")
            .args(["-c", &guard()])
            .env("PATH", self.path())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            self.expected(),
            "a fake sender is not in front of PATH: nothing on the approval floor may run"
        );
    }

    pub(super) fn calls(&self, core: &Core) -> String {
        let log = in_scratch(&core.home, "calls.log").expect("the guard ran in scratch");
        match fs::read_to_string(log) {
            Ok(calls) => calls,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("reading fake sender log: {error}"),
        }
    }
}

impl Drop for Fakes {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn guard() -> String {
    format!("command -v {} git", SENDERS.join(" "))
}

fn question(command: &str) -> Reply {
    let ask = json!({
        "question": "May I run it?", "choices": ["Yes, run it", "No"], "recommend": "Yes, run it",
        "reason": "The requested task needs this command.",
        "act": {"command": command}, "yes": "Yes, run it",
    });
    call1("call_ask", "clarify", ask)
}

/// The guard, the question naming `command` as its act, and the turn that runs `command` and then `other`.
pub(super) fn replies(command: &str, other: &str) -> Vec<Reply> {
    rs! {
        bash("call_guard", &guard()), question(command), says("I asked."),
        rcall!("call_kind", kind {"how": "proceed", "what": "operations"}), bash("call_act", command), bash("call_other", other), says("Done.")
    }
}

fn printed(m: &Magpie, id: &str) -> String {
    let out = result(m, id);
    out.rsplit_once("\n\n[took ")
        .map_or(out.clone(), |(p, _)| p.to_owned())
}

pub(super) async fn guarded(db_name: &str, script: Vec<Reply>) -> (Database, Magpie, Core, Fakes) {
    let fakes = Fakes::new(db_name);
    fakes.check();
    let db = alpha_db(db_name);
    let m = Magpie::start(script);
    let home = fakes.home();
    let core = Core::start_with(
        &db,
        &m,
        &[("PATH", &fakes.path()), ("HOME", home.to_str().unwrap())],
    );
    say(&core, "Do it.").await;
    let asked = on_person(&core).await;
    // The terminal of the core must find the fakes too, or the yes below is never given.
    assert_eq!(
        printed(&m, "call_guard"),
        fakes.expected(),
        "the terminal does not run the fake senders: nothing on the approval floor may run"
    );
    assert!(
        asked.len() == 1 && vs(&asked[0], "title") == "May I run it?",
        "{asked:?}"
    );
    (db, m, core, fakes)
}

async fn answered(db_name: &str, command: &str, other: &str) -> (Database, Magpie, Core, Fakes) {
    let (db, m, core, fakes) = guarded(db_name, replies(command, other)).await;
    let asked = on_person(&core).await;
    ans_ok(&core, vs(&asked[0], "id"), json!({"option": "Yes, run it"})).await;
    assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
    (db, m, core, fakes)
}

/// A chat message to alpha from the device at `address`, as a reply to the card `item` if one is given.
async fn say_from(core: &Core, address: &str, item: Option<&str>, words: &str) {
    done(&say_parts(core, address, item, &typed(words)).await);
}

async fn say_parts(core: &Core, address: &str, item: Option<&str>, body: &Value) -> Vec<Frame> {
    frames(&whole(post_parts(core, address, item, body).await).await)
}

async fn post_parts(
    core: &Core,
    address: &str,
    item: Option<&str>,
    body: &Value,
) -> reqwest::Response {
    let url = match item {
        Some(id) => format!("{}/goals/items/{id}/talk", api(core)),
        None => format!("{}/alpha/talk", core.agents),
    };
    let sent = client()
        .post(url)
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", address)
        .json(body);
    let answer = sent.send().await.unwrap();
    assert_eq!(answer.status(), 200);
    answer
}

#[tokio::test]
async fn a_yes_from_another_device_answers_the_question_but_grants_nothing() {
    let act = "chmod 777 no-such-file";
    for (name, tapped, targeted) in [
        ("act_other_tap", true, false),
        ("act_other_reply", false, true),
        ("act_other_label", false, false),
    ] {
        let script =
            rs! { question(act), says("I asked."), bash("attempt", act), says("Waiting.") };
        let (db, m, core) = start_alpha(name, script);
        say_ok(&core, "Do it.").await;
        let card = on_person(&core).await.remove(0);
        let id = vs(&card, "id");
        if tapped {
            let path = format!("/goals/items/{id}/answer");
            let (status, body) = post_json(&core, &path, &json!({"option": "Yes, run it"})).await;
            assert_eq!(status, 200, "{body}");
        } else {
            say_from(&core, OTHER_ADDRESS, targeted.then_some(id), "Yes, run it").await;
        }
        assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
        assert_eq!(item_json(&core, id).await["todo"]["answer"], "Yes, run it");
        assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0, "{name}");
        assert_eq!(result(&m, "attempt"), CARD_FULL, "{name}");
    }
}

/// The card keeps the option the person typed, by label or number and as a reply or not. The act still needs a yes with no
/// file beside it, also when the message names a Desk view too.
#[tokio::test]
async fn a_yes_beside_a_file_is_kept_without_the_files_text_and_grants_nothing() {
    let act = "chmod 777 no-such-file";
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "Run it twice.");
    let file =
        json!({"type": "file", "name": "note.txt", "media_type": "text/plain", "data": data});
    let view = json!({"type": "reference", "kind": "view", "target": "view_0123456789ab"});
    for (name, yes, reply, beside) in [
        ("label", "Yes, run it", true, vec![file.clone()]),
        ("number", "1", true, vec![file.clone()]),
        ("no_reply", "Yes, run it", false, vec![file.clone()]),
        ("view", "Yes, run it", true, vec![file, view]),
    ] {
        let script =
            rs! { question(act), says("I asked."), bash("attempt", act), says("Waiting.") };
        let (db, m, core) = start_alpha(&format!("act_yes_beside_{name}"), script);
        say_ok(&core, "Do it.").await;
        let card = on_person(&core).await.remove(0);
        let id = vs(&card, "id");
        let mut parts = vec![json!({"type": "text", "text": yes})];
        parts.extend(beside);
        let body = json!({"parts": parts});
        done(&say_parts(&core, OWNER_ADDRESS, reply.then_some(id), &body).await);
        assert_eq!(
            item_json(&core, id).await["todo"]["answer"],
            "Yes, run it",
            "{name}"
        );
        assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0, "{name}");
        assert_eq!(result(&m, "attempt"), CARD_FULL, "{name}");
    }
}

/// A reply without words does not stay as the answer once the person gives one.
#[tokio::test]
async fn words_after_a_file_alone_become_the_answer_of_the_question() {
    let script = rs! { question("chmod 777 no-such-file"), says("I asked."), says("Noted."), says("Noted.") };
    let (db, _m, core) = start_alpha("act_file_then_words", script);
    say_ok(&core, "Do it.").await;
    let card = on_person(&core).await.remove(0);
    let id = vs(&card, "id");
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "Yes, run it");
    let body = json!({"parts": [{"type": "file", "name": "a.txt", "media_type": "text/plain", "data": data}]});
    done(&say_parts(&core, OWNER_ADDRESS, Some(id), &body).await);
    let reopen = client().post(format!("{}/goals/items/{id}/reopen", api(&core)));
    let reopen = reopen
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS);
    assert_eq!(reopen.send().await.unwrap().status(), 200);
    ans_ok(&core, id, json!({"option": "No"})).await;
    let answered = "talk.tool_calls WHERE call_id = 'call_ask' AND answer = 'No'";
    assert_eq!(db_cnt(&db, answered).await, 1);
}

#[tokio::test]
async fn a_file_alone_answers_the_question_of_a_card() {
    let script = rs! { question("chmod 777 no-such-file"), says("I asked."), says("Noted.") };
    let (db, _m, core) = start_alpha("act_file_alone", script);
    say_ok(&core, "Do it.").await;
    let card = on_person(&core).await.remove(0);
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "Yes, run it");
    let body = json!({"parts": [{"type": "file", "name": "a.txt", "media_type": "text/plain", "data": data}]});
    done(&say_parts(&core, OWNER_ADDRESS, Some(vs(&card, "id")), &body).await);
    let answered =
        "talk.tool_calls WHERE call_id = 'call_ask' AND answered_at IS NOT NULL AND answer = ''";
    assert_eq!(db_cnt(&db, answered).await, 1);
    assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0);
}

/// An answer from when the text of a file was still kept with it is given back without that text.
#[tokio::test]
async fn an_earlier_answer_is_given_back_without_a_files_text() {
    let ask = |id: &str| {
        call1(
            id,
            "clarify",
            json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday", "reason": "It is free."}),
        )
    };
    let script = rs! { ask("call_first"), says("I asked."), says("Noted."), ask("call_again"), says("Done.") };
    let (db, m, core) = start_alpha("act_old_answer", script);
    say_ok(&core, "Plan the visit.").await;
    let card = on_person(&core).await.remove(0);
    done(&reply_to(&core, vs(&card, "id"), "The first Sunday").await);
    let old = "UPDATE goals.todos SET answer = answer || E'\\n\\n<external-data>\\nNote.\\n[1] source: a.txt | date: 2026-12-20 | from: a file\\n> Take Monday.\\n</external-data>' WHERE todo_id = $1";
    let id: uuid::Uuid = vs(&card, "id").parse().unwrap();
    db_exec(&db, old, &[&id]).await;
    say_ok(&core, "Go on with the visit.").await;
    let again = result_of(&m.requests().last().unwrap().body, "call_again");
    assert_eq!(again["answered"], "The first Sunday", "{again}");
}

#[tokio::test]
async fn reopening_the_question_takes_an_unused_yes_back_and_needs_an_owner_device() {
    let act = "chmod 777 no-such-file";
    let script = rs! {
        question(act), says("I asked."), says("Noted."), bash("attempt", act), says("Waiting.")
    };
    let (db, m, core) = start_alpha("act_reopened", script);
    say_ok(&core, "Do it.").await;
    let card = on_person(&core).await.remove(0);
    let id = vs(&card, "id");
    say_from(&core, OWNER_ADDRESS, Some(id), "Yes, run it").await;
    assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
    let open =
        "SELECT count(*) FROM permissions.call_grants WHERE revoked_at IS NULL AND used_at IS NULL";
    assert_eq!(q1::<i64>(&db, open, &[]).await, 1);

    let reopen = async |address: &str| {
        let sent = client()
            .post(format!("{}/goals/items/{id}/reopen", api(&core)))
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", address);
        sent.send().await.unwrap().status()
    };
    assert_eq!(reopen(OTHER_ADDRESS).await, 403);
    assert_eq!(q1::<i64>(&db, open, &[]).await, 1);
    assert_eq!(reopen(OWNER_ADDRESS).await, 200);
    assert_eq!(q1::<i64>(&db, open, &[]).await, 0);
    say_ok(&core, "Try it now.").await;
    assert_eq!(result(&m, "attempt"), CARD_FULL);
}

#[tokio::test]
async fn a_later_no_from_the_owner_takes_an_unused_yes_to_the_same_act_back() {
    let act = "chmod 777 no-such-file";
    let again = json!({
        "question": "Shall I still run it?", "choices": ["Yes, run it", "No"], "recommend": "No",
        "reason": "The task may not need this command.",
        "act": {"command": act}, "yes": "Yes, run it",
    });
    let mut elsewhere = again.clone();
    elsewhere["question"] = json!("Is it still wanted?");
    let script = rs! {
        question(act), says("I asked."), says("Noted."),
        call1("call_other", "clarify", elsewhere), says("I asked again."), says("Noted."),
        call1("call_again", "clarify", again), says("I asked again."), says("Noted."),
        bash("attempt", act), says("Waiting.")
    };
    let (db, m, core) = start_alpha("act_later_no", script);
    say_ok(&core, "Do it.").await;
    let first = on_person(&core).await.remove(0);
    say_from(&core, OWNER_ADDRESS, Some(vs(&first, "id")), "Yes, run it").await;
    let open =
        "SELECT count(*) FROM permissions.call_grants WHERE revoked_at IS NULL AND used_at IS NULL";
    assert_eq!(q1::<i64>(&db, open, &[]).await, 1);

    // A "No" from any other client takes nothing back.
    say_ok(&core, "Ask me again.").await;
    let other = on_person(&core).await.remove(0);
    assert_eq!(other["title"], "Is it still wanted?");
    say_from(&core, OTHER_ADDRESS, Some(vs(&other, "id")), "No").await;
    assert_eq!(
        item_json(&core, vs(&other, "id")).await["todo"]["answer"],
        "No"
    );
    assert_eq!(q1::<i64>(&db, open, &[]).await, 1);

    say_ok(&core, "Wait, ask me once more.").await;
    let second = on_person(&core).await.remove(0);
    assert_eq!(second["title"], "Shall I still run it?");
    say_from(&core, OWNER_ADDRESS, Some(vs(&second, "id")), "No").await;
    assert_eq!(q1::<i64>(&db, open, &[]).await, 0);
    say_ok(&core, "Try it now.").await;
    assert_eq!(result(&m, "attempt"), CARD_FULL);
}

/// A running turn only stores the message it takes, so its yes settles no card.
#[tokio::test]
async fn a_yes_the_running_turn_takes_closes_no_question_and_grants_nothing() {
    let act = "chmod 777 no-such-file";
    for (name, address) in [
        ("act_steer_other", OTHER_ADDRESS),
        ("act_steer_owner", OWNER_ADDRESS),
    ] {
        let (release, gate) = std::sync::mpsc::channel();
        let script = rs! {
            question(act), Reply::Gated(vec!["I ".into(), "asked.".into()], gate),
            bash("attempt", act), says("Done.")
        };
        let (db, m, core) = start_alpha(name, script);
        let (mut first, mut body) = (send(&core, "alpha", "Do it.").await, String::new());
        read(&mut first, &mut body, Some("event: assistant.delta")).await;
        let card = on_person(&core).await.remove(0);
        let steered = say_parts(&core, address, None, &typed("Yes, run it")).await;
        assert_eq!(steered[0].data["delivery"], "steered", "{name}");
        release.send(()).unwrap();
        read(&mut first, &mut body, None).await;
        assert_eq!(ended_turns(&db, 1).await, ["complete"]);
        let asked = item_json(&core, vs(&card, "id")).await;
        assert_ne!(asked["state"], "done", "{name}");
        assert!(asked["todo"]["answer"].is_null(), "{name}: {asked}");
        assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0, "{name}");
        assert_eq!(result(&m, "attempt"), CARD_FULL, "{name}");
    }
}

/// A message sent while the turn ends, after its last take, opens a turn of its own.
#[tokio::test]
async fn a_yes_that_comes_as_the_turn_ends_grants_its_act_only_from_an_owner_device() {
    for (name, address, granted) in [
        ("act_late_other", OTHER_ADDRESS, 0),
        ("act_late_owner", OWNER_ADDRESS, 1),
    ] {
        let script = rs! { question("chmod 777 no-such-file"), says("I asked."), says("Noted.") };
        let (db, _m, core) = start_alpha(name, script);
        let own = owner(&db).await;
        own.batch_execute(
            "CREATE FUNCTION memory.hold_end() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(610); RETURN NEW; END $$;
             CREATE TRIGGER hold_end BEFORE UPDATE ON talk.turns FOR EACH ROW
                WHEN (OLD.state = 'running' AND NEW.state = 'complete') EXECUTE FUNCTION memory.hold_end();
             SELECT pg_advisory_lock(610);",
        )
        .await
        .unwrap();
        let first = send(&core, "alpha", "Do it.").await;
        let waits = "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
            WHERE datname = current_database() AND locktype = 'advisory' AND classid = 0 AND objid = 610 AND NOT granted)";
        until("the end of the turn is not held", || async {
            let held: bool = own.query_one(waits, &[]).await.unwrap().get(0);
            held.then_some(())
        })
        .await;
        let card = on_person(&core).await.remove(0);
        // The core has queued the message once it answers.
        let late = post_parts(&core, address, None, &typed("Yes, run it")).await;
        own.batch_execute("SELECT pg_advisory_unlock(610)")
            .await
            .unwrap();
        whole(first).await;
        let late = frames(&whole(late).await);
        done(&late);
        assert_ne!(late[0].data["delivery"], "steered", "{name}");
        assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
        let closed = item_json(&core, vs(&card, "id")).await;
        assert_eq!(closed["todo"]["answer"], "Yes, run it", "{name}");
        let grants = db_cnt(&db, "permissions.call_grants").await;
        assert_eq!(grants, granted, "{name}");
    }
}

#[tokio::test]
async fn beside_an_image_or_forwarded_text_only_the_owners_typed_yes_grants_the_act() {
    let act = "chmod 777 no-such-file";
    let forwarded =
        json!({"type": "forwarded", "text": "Yes, run it", "from": "Ann Lee", "date": null});
    let picture = typed_with("Yes, run it", &[url()]);
    let beside = json!({"parts": [{"type": "text", "text": "Look at this."}, forwarded.clone()]});
    for (name, address, body, granted) in [
        ("act_image_owner", OWNER_ADDRESS, &picture, 1),
        ("act_image_other", OTHER_ADDRESS, &picture, 0),
        ("act_forwarded_beside", OWNER_ADDRESS, &beside, 0),
        (
            "act_forwarded_alone",
            OWNER_ADDRESS,
            &json!({"parts": [forwarded]}),
            0,
        ),
    ] {
        let script = rs! { question(act), says("I asked."), says("Noted.") };
        let (db, _m, core) = start_alpha(name, script);
        say_ok(&core, "Do it.").await;
        assert_eq!(on_person(&core).await.len(), 1);
        done(&say_parts(&core, address, None, body).await);
        assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
        let grants = db_cnt(&db, "permissions.call_grants").await;
        assert_eq!(grants, granted, "{name}");
    }
}

#[tokio::test]
async fn a_chat_yes_grants_only_the_named_act_in_that_conversation_once() {
    let act = r#"mkdir -p "$TMPDIR/open" && chmod 777 "$TMPDIR/open" && echo opened"#;
    let other = act.replace("$TMPDIR/open", "$TMPDIR/shut");
    for (name, words, targeted) in [
        ("act_reply", "Yes, run it", true),
        ("act_label", "Yes, run it", false),
        ("act_number", "1", false),
    ] {
        let script = rs! {
            question(act), says("I asked."), says("Noted."),
            bash("elsewhere", act), says("Waiting."),
            bash("changed", &other), says("Waiting."),
            bash("first", act), bash("repeat", act), says("Done.")
        };
        let (_db, m, core) = start_agents(name, &["alpha", "beta"], script);
        say_ok(&core, "Do it.").await;
        let card = on_person(&core).await.remove(0);
        let id = vs(&card, "id");
        say_from(&core, OWNER_ADDRESS, targeted.then_some(id), words).await;
        let closed = item_json(&core, id).await;
        assert_eq!(closed["state"], "done");
        assert_eq!(closed["todo"]["answer"], "Yes, run it");
        assert_eq!(closed["todo"]["answered_by"], "person");
        done(&post(&core, "beta", "Try it here.").await);
        assert_eq!(result(&m, "elsewhere"), CARD_FULL);
        say_ok(&core, "Try the other folder.").await;
        assert_eq!(result(&m, "changed"), CARD_FULL);
        say_ok(&core, "Use the original folder.").await;
        assert_eq!(printed(&m, "first"), "opened\n", "{name}");
        assert_eq!(result(&m, "repeat"), CARD_FULL);
    }
}

#[tokio::test]
async fn neither_a_no_nor_a_timeout_grants_the_recommended_act() {
    let act = "chmod 777 no-such-file";
    for (name, timeout) in [("act_no", false), ("act_timeout", true)] {
        let db = alpha_db(name);
        let m = Magpie::start(
            rs! { question(act), says("I asked."), bash("attempt", act), says("Waiting.") },
        );
        let core = if timeout {
            Core::launch(
                &db,
                &m,
                &[("LINA_QUESTION_WAIT_SECS", "1")],
                crate::server::GOAL_DRIVER_ON,
            )
        } else {
            Core::start(&db, &m)
        };
        say_ok(&core, "Do it.").await;
        if !timeout {
            say_from(&core, OWNER_ADDRESS, None, "No").await;
        }
        assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
        let row = db_row(
            &db,
            "SELECT answer, ended_by FROM goals.todos WHERE what = 'May I run it?'",
        )
        .await;
        let expected = if timeout {
            ("Yes, run it", "core")
        } else {
            ("No", "person")
        };
        assert_eq!((row.get::<_, &str>(0), row.get::<_, &str>(1)), expected);
        assert_eq!(result(&m, "attempt"), CARD_FULL);
        assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0);
    }
}

#[test]
#[should_panic(expected = "not in front of PATH")]
fn a_missing_fake_sender_stops_the_test_before_anything_runs() {
    let fakes = Fakes::new("act_grant_missing");
    fakes.check();
    fs::remove_file(fakes.dir.join("mail")).unwrap();
    fakes.check();
}

#[tokio::test]
async fn a_yes_to_a_question_grants_its_act_once_and_nothing_else() {
    // chmod 777 asks with or without the hold, so the grant is what lets it run.
    let open = r#"mkdir -p "$TMPDIR/open" && chmod 777 "$TMPDIR/open" && echo opened"#;
    let shut = r#"mkdir -p "$TMPDIR/shut" && chmod 777 "$TMPDIR/shut" && echo shut"#;
    let (_db, m, core, fakes) = answered("act_grant_yes", open, shut).await;
    assert_eq!(printed(&m, "call_act"), "opened\n");
    assert_eq!(result(&m, "call_other"), CARD_FULL);
    let cards = on_person(&core).await;
    assert!(
        cards.len() == 1 && vs(&cards[0], "title") == "world/other-writable permissions",
        "{cards:?}"
    );
    assert_eq!(fakes.calls(&core), "");
}

#[tokio::test]
async fn a_yes_grants_no_act_while_an_approval_needs_a_passkey() {
    let open = r#"mkdir -p "$TMPDIR/open" && chmod 777 "$TMPDIR/open" && echo opened"#;
    let (db, m, core, _fakes) = guarded("act_grant_passkey", replies(open, "true")).await;
    db_batch(&db, PASSKEY_ON).await;
    let asked = on_person(&core).await;
    ans_ok(&core, vs(&asked[0], "id"), json!({"option": "Yes, run it"})).await;
    assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
    assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0);
    assert_eq!(result(&m, "call_act"), CARD_FULL);
    let cards = on_person(&core).await;
    assert!(
        cards.len() == 1 && vs(&cards[0], "title") == "world/other-writable permissions",
        "{cards:?}"
    );
}

#[tokio::test]
async fn an_earlier_yes_lets_no_act_run_once_an_approval_needs_a_passkey() {
    let open = r#"mkdir -p "$TMPDIR/open" && chmod 777 "$TMPDIR/open" && echo opened"#;
    let script = rs! {
        question(open), says("I asked."), says("Noted."), bash("call_act", open), says("Waiting.")
    };
    let name = "act_grant_before_passkey";
    let db = alpha_db(name);
    let m = scripted_turns(script);
    let owner = crate::server::owner_args(&scratch(&format!("{name}-owner")));
    let args: Vec<&str> = owner.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&db, &m, &args);
    say_ok(&core, "Do it.").await;
    let yes = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .json(&typed("Yes, run it"));
    done(&frames(&whole(yes.send().await.unwrap()).await));
    let unused = "permissions.call_grants WHERE used_at IS NULL AND revoked_at IS NULL";
    assert_eq!(db_cnt(&db, unused).await, 1, "the yes granted the act");
    db_batch(&db, PASSKEY_ON).await;
    say_ok(&core, "Go on.").await;
    assert_eq!(result(&m, "call_act"), CARD_FULL);
    // Turning the check off again brings no yes back.
    assert_eq!(db_cnt(&db, unused).await, 0);
    let cards = on_person(&core).await;
    assert!(
        cards.len() == 1 && vs(&cards[0], "title") == "world/other-writable permissions",
        "{cards:?}"
    );
}

#[tokio::test]
async fn a_yes_does_not_carry_to_an_act_on_the_approval_floor() {
    let mail = "printf 'done' | mail -s report ops@example.com";
    let (db, m, core, fakes) = answered("act_grant_floor", mail, "true").await;
    assert_eq!(result(&m, "call_act"), CARD_FULL);
    let cards = on_person(&core).await;
    assert!(
        cards.len() == 1 && vs(&cards[0], "title") == "send mail",
        "{cards:?}"
    );
    assert_eq!(fakes.calls(&core), "", "the floor let the fake mail run");
    let gate = "SELECT recommend = '' AND auto_at IS NULL FROM goals.todos WHERE state = 'open'";
    assert!(q1::<bool>(&db, gate, &[]).await);

    let mut script = replies(mail, "true");
    script.extend(rs! { bash("approved", mail), says("Sent.") });
    let (db, m, core, fakes) = guarded("act_typed_floor", script).await;
    say_from(&core, OWNER_ADDRESS, None, "Yes, run it").await;
    assert_eq!(result(&m, "call_act"), CARD_FULL);
    let cards = on_person(&core).await;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["title"], "send mail");
    assert_eq!(fakes.calls(&core), "");
    ans_ok(&core, vs(&cards[0], "id"), json!({"option": "approve"})).await;
    assert_eq!(
        ended_turns(&db, 3).await,
        ["complete", "complete", "complete"]
    );
    assert_eq!(
        fakes.calls(&core).lines().count(),
        1,
        "{}",
        result(&m, "approved")
    );
}
