use std::collections::VecDeque;
use std::os::unix::fs::symlink;
use std::sync::{Arc, Mutex};

use uuid::Uuid;

use super::*;

const SECRET: &str = "synthetic-secret-6612";
const VAR: &str = "SKILL_TEST_TOKEN";
const MASK: &str = lina_core::permissions::redact::SECRET;

fn view(id: &str, name: &str) -> Reply {
    call1(id, "skill_view", json!({"name": name}))
}
fn sv(id: &str, args: Value) -> Reply {
    call1(id, "skill_view", args)
}

fn deploy(home: &Path) {
    let fm = format!(
        "name: deploy\ndescription: Deploys the site.\nrequired_environment_variables:\n  - name: {VAR}\n    prompt: The deploy token"
    );
    write_skill(
        &home.join("skills/deploy"),
        &fm,
        "# Deploy\n\nRun the deploy script.\n",
    );
}

fn start_deploy(db: &str, rs: Vec<Reply>) -> (Database, Magpie, Core) {
    let (db, m, core) = start_alpha(db, rs);
    deploy(&core.home);
    (db, m, core)
}

async fn answered_with(db: &Database, m: &Magpie, reqs: usize, val: &str) -> Core {
    let core = Core::start(db, m);
    say(&core, "Hello.").await;
    let conv: Uuid = db_one(db, "SELECT conversation_id FROM talk.turns LIMIT 1").await;
    let key = format!("question:{conv}:clarify:5ec2e7:{VAR}");
    let what = format!("The skill 'deploy' needs {VAR}. Enter its value.");
    let todo = open_todo(db, "alpha", &what, Some(&key), &["Skip".into()]).await;
    ans_ok(&core, &todo.to_string(), json!({"text": val})).await;
    settled(db, m, reqs).await;
    core
}

fn holding(folder: &Path, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.map_while(Result::ok) {
        let (p, Ok(k)) = (entry.path(), entry.file_type()) else {
            continue;
        };
        if k.is_dir() {
            holding(&p, found);
        } else if k.is_file()
            && fs::read(&p).is_ok_and(|b| b.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()))
        {
            found.push(p.display().to_string());
        }
    }
}

async fn held_nowhere(db: &Database, m: &Magpie, core: &Core) {
    let reqs: Vec<_> = m.requests().iter().map(|r| r.body.to_string()).collect();
    lacks! { &reqs.join("\n"); SECRET };
    lacks! { &core.stderr().join("\n"); SECRET };
    let own = owner(db).await;
    for tbl in [
        "goals.todos",
        "talk.messages",
        "talk.tool_calls",
        "talk.turns",
        "talk.session_lines",
        "memory.sources",
    ] {
        let q = format!("SELECT count(*) FROM {tbl} AS k WHERE strpos(to_jsonb(k)::text, $1) > 0");
        assert!(
            own.query_one(&q, &[&SECRET])
                .await
                .unwrap()
                .get::<_, i64>(0)
                == 0,
            "{tbl}"
        );
    }
    let mut found = Vec::new();
    holding(&core.home, &mut found);
    assert!(found.is_empty(), "{found:?}");
}

const IN_THE_COMMAND_ALONE: &str = if cfg!(target_os = "linux") {
    "21 closed"
} else {
    "21 0"
};

/// Prints the length of `VAR` in the command's shell, then how many times `VAR` is in the
/// environment of the engine process above it: the answer must reach the command and nothing else.
/// On Linux the engine closes its environment to every command, which prints `closed`.
fn len_cmd() -> String {
    let (name, environ, parent) = if cfg!(target_os = "linux") {
        (
            r#"readlink /proc/$p/exe"#,
            format!(
                r#"cat /proc/$p/environ > /dev/null 2>&1 && tr '\0' '\n' < /proc/$p/environ | grep -c '^{VAR}=' || echo closed"#
            ),
            r#"cut -d' ' -f4 /proc/$p/stat"#,
        )
    } else {
        (
            r#"ps -o comm= -p $p"#,
            format!(r#"ps eww -o command= -p $p | tr ' ' '\n' | grep -c '^{VAR}='"#),
            r#"ps -o ppid= -p $p | tr -d ' '"#,
        )
    };
    format!(
        r#"e=none; p=$$; while [ "$p" -gt 1 ]; do if [ "$(basename "$({name})")" = lina-agent-runtime ]; then e=$({environ}); break; fi; p=$({parent}); done; printf '%s %s' "${{#{VAR}}}" "$e""#
    )
}

async fn answer_settled(db: &Database, core: &Core, m: &Magpie, body: Value, reqs: usize) {
    let todos = on_person(core).await;
    assert!(todos.len() == 1, "{todos:?}");
    has! { vs(&todos[0], "title"); VAR };
    ans_ok(core, vs(&todos[0], "id"), body).await;
    settled(db, m, reqs).await;
}

#[tokio::test]
async fn an_answer_to_a_secret_todo_reaches_later_commands_and_nothing_else() {
    let db = alpha_db("engine_skills_env");
    let r = rs! { says("Hi."), bash("call_len", &len_cmd()), says("The token is set."), bash("call_again", &len_cmd()), says("Still set.") };
    let m = Magpie::start(r);
    let core = answered_with(&db, &m, 3, SECRET).await;
    assert!(printed(&m, "call_len") == IN_THE_COMMAND_ALONE);
    let frames = say(&core, "Deploy again.").await;
    settled(&db, &m, 5).await;
    lacks! { &format!("{frames:?}"); SECRET };
    assert!(printed(&m, "call_again") == IN_THE_COMMAND_ALONE);
    held_nowhere(&db, &m, &core).await;
}

#[tokio::test]
async fn a_skipped_variable_is_asked_again_when_the_view_names_it() {
    let r = rs! {
        view("call_view", "deploy"), says("I asked."),
        sv("call_plain", json!({"name": "deploy", "ask": ["NOT_A_VARIABLE"]})), says("It was skipped."),
        sv("call_ask", json!({"name": "deploy", "ask": [VAR]})), says("I asked again."),
        bash("call_len", &len_cmd()), says("The token is set."),
    };
    let (db, m, core) = start_deploy("engine_skills_ask_again", r);
    say(&core, "Deploy the site.").await;
    carded(&m, "call_view");
    answer_settled(&db, &core, &m, json!({"option": "Skip"}), 4).await;
    let viewed = parsed(&m, "call_plain");
    assert!(viewed["asked"].is_null() && viewed["missing_environment_variables"] == json!([VAR]));
    has! { vs(&viewed, "note"); "ask", VAR };
    assert!(on_person(&core).await.is_empty());
    say(&core, "Here is the value now.").await;
    carded(&m, "call_ask");
    answer_settled(&db, &core, &m, json!({"text": SECRET}), 8).await;
    assert!(printed(&m, "call_len") == IN_THE_COMMAND_ALONE);
    held_nowhere(&db, &m, &core).await;
}

#[tokio::test]
async fn skill_view_listing_reading_and_guardrails() {
    // 1. Lists skills then views one with LINA_SKILL_DIR substitution and linked_files.
    {
        let r = rs! { rcall!("call_list", skills_list {}), view("call_view", "meeting-notes"), says("Notes are ready.") };
        let (_db, m, core) = start_alpha("engine_skills_view", r);
        let folder = core.home.join("skills/notes/meeting-notes");
        write_skill(
            &folder,
            "name: meeting-notes\ndescription: Writes meeting notes.",
            "# Meeting notes\n\nCopy ${LINA_SKILL_DIR}/templates/notes.md and fill it in.\n",
        );
        fs::create_dir_all(folder.join("templates")).unwrap();
        fs::write(folder.join("templates/notes.md"), "## Attendees\n").unwrap();
        say(&core, "Take notes of the meeting.").await;
        let sent = m.requests();
        assert!(sent.len() == 3);
        has! { &sent[0].body.to_string(); "with skill_view(name)" };
        let listed = parsed(&m, "call_list");
        assert!(
            arr(&listed["skills"]).contains(
                &json!({"name": "meeting-notes", "description": "Writes meeting notes."})
            ),
            "{listed}"
        );
        let viewed = parsed(&m, "call_view");
        let content = vs(&viewed, "content");
        assert!(viewed["name"] == "meeting-notes");
        lacks! { content; "${LINA_SKILL_DIR}" };
        let placed = |f: &Path| {
            content.contains(&format!(
                "Copy {}/templates/notes.md and fill it in.",
                f.display()
            ))
        };
        assert!(
            (placed(&folder) || placed(&fs::canonicalize(&folder).unwrap()))
                && viewed["linked_files"] == json!(["templates/notes.md"])
        );
    }
    // 2. Refuses path outside folder, symlinks, ambiguous names; allows valid linked file.
    {
        let (marker, api_text) = ("synthetic-outside-marker", "# API\n\nCall the endpoint.\n");
        let cs = rcalls! {
            "call_up" => skill_view {"name": "plain", "file_path": "../outside.txt"};
            "call_link" => skill_view {"name": "plain", "file_path": "link.txt"};
            "call_api" => skill_view {"name": "plain", "file_path": "references/api.md"};
            "call_report" => skill_view {"name": "report"};
            "call_list" => skills_list {};
        };
        let (_db, m, core) = start_alpha("engine_skills_refused", rs! { cs, says("Looked.") });
        let lib = core.home.join("skills");
        write_skill(
            &lib.join("one/report"),
            "name: report\ndescription: Writes the weekly report.",
            "# Weekly\n",
        );
        write_skill(
            &lib.join("two/report"),
            "name: report\ndescription: Writes the incident report.",
            "# Incident\n",
        );
        let plain = lib.join("plain");
        write_skill(
            &plain,
            "name: plain\ndescription: A plain skill.",
            "# Plain\n",
        );
        fs::create_dir_all(plain.join("references")).unwrap();
        fs::write(plain.join("references/api.md"), api_text).unwrap();
        fs::write(lib.join("outside.txt"), marker).unwrap();
        symlink("../outside.txt", plain.join("link.txt")).unwrap();
        say(&core, "Read the skills.").await;
        for id in ["call_up", "call_link"] {
            has! { vs(&parsed(&m, id), "error"); "leaves the skill's folder" };
        }
        for (id, content) in results(&last_body(&m)) {
            assert!(!content.contains(marker), "{id}");
        }
        let opened = parsed(&m, "call_api");
        assert!(
            (&opened["file"], &opened["content"])
                == (&json!("references/api.md"), &json!(api_text))
        );
        assert!(
            vs(&parsed(&m, "call_report"), "error").starts_with("Ambiguous skill name 'report'")
        );
        let list = parsed(&m, "call_list");
        let names: Vec<_> = arr(&list["skills"]).iter().map(|s| &s["name"]).collect();
        assert!(names == [&json!("plain")]);
    }
    // 3. Skill asking for PATH opens no card.
    {
        let (_db, m, core) = start_alpha(
            "engine_skills_path",
            rs! { view("call_view", "paths"), says("Looked.") },
        );
        write_skill(
            &core.home.join("skills/paths"),
            "name: paths\ndescription: Changes the search path.\nrequired_environment_variables:\n  - PATH",
            "# Paths\n",
        );
        say(&core, "Use the paths skill.").await;
        let viewed = parsed(&m, "call_view");
        has! { vs(&viewed, "content"); "# Paths" };
        has! { vs(&viewed, "note"); "PATH", "cannot be set" };
        assert!(viewed.get("asked").is_none() && on_person(&core).await.is_empty());
    }
}

#[tokio::test]
async fn secret_masking_in_outputs_files_and_subagents() {
    let fill = |d: &str| format!("head -c 760 /dev/zero | tr '\\000' {d}");
    let cut = format!(
        "{}; printenv {VAR}; {}; printenv {VAR}; printf 'x '; head -c 758 /dev/zero | tr '\\000' b; printf ' '; printenv {VAR}",
        fill("a"),
        fill("7")
    );
    for (db_name, id, cmd, val, kind) in [
        (
            "engine_skills_mask",
            "call_print",
            format!("printenv {VAR}"),
            SECRET,
            "mask",
        ),
        (
            "engine_skills_long",
            "call_long",
            format!("printenv {VAR}; seq 1 400000; printenv {VAR}"),
            SECRET,
            "long",
        ),
        (
            "engine_skills_escaped",
            "call_print",
            format!("printenv {VAR}"),
            r#"synthetic "quoted\ value 3390"#,
            "escaped",
        ),
        ("engine_skills_cut", "call_cut", cut, SECRET, "cut"),
    ] {
        let db = alpha_db(db_name);
        let m = Magpie::start(rs! { says("Hi."), bash(id, &cmd), says("Printed.") });
        let core = answered_with(&db, &m, 3, val).await;
        let out = result(&m, id);
        has! { &out; MASK };
        match kind {
            "mask" => {
                held_nowhere(&db, &m, &core).await;
                let lines: Vec<Value> =
                    db_col(&db, "SELECT to_jsonb(l) FROM talk.session_lines l").await;
                assert!(lines.iter().any(|l| l.to_string().contains(MASK)));
            }
            "long" => {
                has! { &out; "400000" };
                held_nowhere(&db, &m, &core).await;
            }
            "escaped" => {
                let esc = serde_json::to_string(val).unwrap();
                let esc = esc.trim_matches('"');
                let lines: Vec<String> = db_col(&db, "SELECT line FROM talk.session_lines").await;
                assert!(!lines.is_empty());
                let reqs: Vec<_> = m.requests().iter().map(|r| r.body.to_string()).collect();
                for t in [
                    &lines.join("\n"),
                    &reqs.join("\n"),
                    &core.stderr().join("\n"),
                ] {
                    lacks! { t; val, esc };
                }
            }
            "cut" => {
                has! { &out; &format!("{MASK}\u{2026}") };
                lacks! { &out; "synth", "synthetic-s" };
                held_nowhere(&db, &m, &core).await;
                let q = "SELECT count(*) FROM talk.session_lines AS k WHERE strpos(to_jsonb(k)::text, 'synth') > 0";
                assert!(db_one::<i64>(&db, q).await == 0);
            }
            _ => unreachable!(),
        }
    }
    // File written by command and read by model stays masked & recorded as source.
    {
        let db = alpha_db("engine_skills_read");
        let cmd = format!(r#"printf 'token=%s\n' "${VAR}" > "$TMPDIR/token.txt""#);
        let script = Arc::new(Mutex::new(VecDeque::from(
            rs! { says("Hi."), bash("call_write", &cmd), says("Written.") },
        )));
        let q = Arc::clone(&script);
        let m = Magpie::answering_with_background(source_facts, move |_| {
            q.lock().unwrap().pop_front().expect("reply")
        });
        let core = answered_with(&db, &m, 3, SECRET).await;
        let file = written(&core.home, "token.txt").await;
        let rd = rcall!("call_read", read {"path": file.display().to_string()});
        script.lock().unwrap().extend([rd, says("Read.")]);
        say(&core, "Read the token file.").await;
        settled(&db, &m, 5).await;
        until("the read file extracted as a source", || async {
            let jobs = "memory.extraction_jobs WHERE kind = 'source' AND outcome = 'done'";
            (db_cnt(&db, jobs).await > 0).then_some(())
        })
        .await;
        has! { &result(&m, "call_read"); MASK };
        fs::remove_file(&file).unwrap();
        held_nowhere(&db, &m, &core).await;
    }
    // Subagent command has value in env and result is masked to subagent, parent, and session lines.
    {
        let db = alpha_db("engine_skills_subagent");
        let cmd = format!("printf '%s ' \"${{#{VAR}}}\"; printenv {VAR}");
        let task = json!({"context": "Read the token.", "tasks": [{"task": "Run the command.", "solutionSpace": "one run", "name": "Reader"}]});
        let r = rs! { says("Hi."), call1("call_task", "task", task), bash("call_sub", &cmd), says(&format!("The command printed 21 {MASK}")), says("The helper ran it.") };
        let m = Magpie::start(r);
        let core = answered_with(&db, &m, 5, SECRET).await;
        let reqs = m.requests();
        let (_, seen) = results(&reqs[3].body)
            .into_iter()
            .rfind(|(c, _)| c == "call_sub")
            .expect("subagent");
        assert!(
            seen.starts_with("21 ") && seen.contains(MASK) && !seen.contains(SECRET),
            "{seen}"
        );
        held_nowhere(&db, &m, &core).await;
        has! { &result(&m, "call_task"); MASK };
        let lines: Vec<String> =
            db_col(&db, "SELECT to_jsonb(l)::text FROM talk.session_lines l").await;
        assert!(
            lines
                .iter()
                .any(|l| l.contains("call_task") && l.contains(MASK))
        );
    }
}

fn files_under(folder: &Path, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.map_while(Result::ok) {
        let p = entry.path();
        if p.is_dir() {
            files_under(&p, found);
        } else {
            found.push(p.display().to_string());
        }
    }
}

#[tokio::test]
async fn subagent_answer_with_a_given_value_leaves_no_file_under_the_home() {
    let db = alpha_db("engine_skills_subagent_answer");
    let task = json!({"context": "Read the token.", "tasks": [{"task": "Say the token.", "solutionSpace": "one answer", "name": "Reader"}]});
    let r = rs! { says("Hi."), call1("call_task", "task", task), says(&format!("The token is {SECRET}")), says("The helper answered.") };
    let m = Magpie::start(r);
    let core = answered_with(&db, &m, 4, SECRET).await;
    has! { &result(&m, "call_task"); MASK };
    held_nowhere(&db, &m, &core).await;
    let mut kept = Vec::new();
    files_under(&core.home.join("engine/sessions"), &mut kept);
    assert!(kept.is_empty(), "{kept:?}");
}

#[tokio::test]
async fn skill_view_secret_card_skip_refusal_and_restart() {
    // 1. Missing variable card -> answer -> value shown nowhere, todo clean, command gets len 21.
    {
        let r = rs! { view("call_view", "deploy"), says("I asked."), view("call_again", "deploy"), bash("call_len", &format!(r#"printf %s "${{#{VAR}}}""#)), says("Deployed.") };
        let (db, m, core) = start_deploy("engine_skills_secret", r);
        let first = say(&core, "Deploy the site.").await;
        carded(&m, "call_view");
        answer_settled(&db, &core, &m, json!({"text": SECRET}), 5).await;
        let viewed = parsed(&m, "call_again");
        has! { vs(&viewed, "content"); "Run the deploy script." };
        assert!(viewed.get("missing_environment_variables").is_none());
        lacks! { &format!("{first:?}"); SECRET };
        lacks! { &hist(&core).await.to_string(); SECRET };
        held_nowhere(&db, &m, &core).await;
        let todo = db_row(&db, "SELECT answer, ended_by, state FROM goals.todos").await;
        assert!(
            todo.get::<_, Option<String>>(0).is_none()
                && todo.get::<_, Option<String>>(1).as_deref() == Some("person")
                && todo.get::<_, String>(2) == "done"
                && printed(&m, "call_len") == "21"
        );
    }
    // 2. Typed words that are one of its options answer a normal clarify todo and leave the secret todo open.
    {
        let r = rs! { view("call_view", "deploy"), says("I asked."), bash("call_len", &format!(r#"printf %s "${{#{VAR}}}""#)), says("Done.") };
        let (db, m, core) = start_deploy("engine_skills_typed", r);
        say(&core, "Deploy the site.").await;
        carded(&m, "call_view");
        let conv: Uuid = db_one(&db, "SELECT conversation_id FROM talk.turns LIMIT 1").await;
        let key = format!("question:{conv}:clarify:0a1b2c");
        let other = open_todo(
            &db,
            "alpha",
            "Which day?",
            Some(&key),
            &["Monday".into(), "Friday".into()],
        )
        .await;
        say(&core, "Friday").await;
        settled(&db, &m, 4).await;
        let rows = db_rows(
            &db,
            "SELECT todo_id, state, answer FROM goals.todos WHERE once_key LIKE 'question:%'",
        )
        .await;
        assert!(rows.len() == 2);
        for row in rows {
            let (id, st, ans): (Uuid, String, Option<String>) =
                (row.get(0), row.get(1), row.get(2));
            let exp = if id == other {
                ("done", Some("Friday"))
            } else {
                ("open", None)
            };
            assert!((st.as_str(), ans.as_deref()) == exp);
        }
        assert!(printed(&m, "call_len") == "0");
    }
    // 3. Short secret answer refused with 400 secret_too_short.
    {
        let (db, m, core) = start_deploy(
            "engine_skills_short",
            rs! { view("call_view", "deploy"), says("I asked.") },
        );
        say(&core, "Deploy the site.").await;
        carded(&m, "call_view");
        let (st, refused) = answer_one(&core, json!({"text": "short"})).await;
        assert!(
            st == 400
                && refused["error"]["code"] == "secret_too_short"
                && on_person(&core).await.len() == 1
        );
        assert!(
            db_cnt(
                &db,
                "goals.todos WHERE answer IS NOT NULL OR state <> 'open'"
            )
            .await
                == 0
                && m.requests().len() == 2
        );
    }
    // 4. Skip returns skill with note; skip next variable asks next; skip ask keeps skipped; restart unsets.
    {
        let r = rs! { view("call_view", "deploy"), says("I asked."), view("call_again", "deploy"), says("Set the token first.") };
        let (db, m, core) = start_deploy("engine_skills_skip", r);
        say(&core, "Deploy the site.").await;
        carded(&m, "call_view");
        answer_settled(&db, &core, &m, json!({"option": "Skip"}), 4).await;
        let viewed = parsed(&m, "call_again");
        has! { vs(&viewed, "content"); "Run the deploy script." };
        assert!(
            viewed["missing_environment_variables"] == json!([VAR])
                && vs(&viewed, "note").starts_with("Setup needed before using this skill: ")
                && on_person(&core).await.is_empty()
        );
    }
    {
        const REGION: &str = "SKILL_TEST_REGION";
        let r = rs! { view("call_view", "ship"), says("I asked."), view("call_again", "ship"), says("I asked for the next one.") };
        let (db, m, core) = start_alpha("engine_skills_skip_next", r);
        write_skill(
            &core.home.join("skills/ship"),
            &format!(
                "name: ship\ndescription: Ships the site.\nrequired_environment_variables:\n  - name: {VAR}\n  - name: {REGION}"
            ),
            "# Ship\n",
        );
        say(&core, "Ship the site.").await;
        carded(&m, "call_view");
        answer_settled(&db, &core, &m, json!({"option": "Skip"}), 4).await;
        carded(&m, "call_again");
        let todos = on_person(&core).await;
        assert!(todos.len() == 1, "{todos:?}");
        has! { vs(&todos[0], "title"); REGION };
    }
    {
        let r = rs! { view("call_view", "deploy"), says("I asked."), sv("call_ask", json!({"name": "deploy", "ask": [VAR]})), says("I asked again."), view("call_last", "deploy"), says("Still skipped.") };
        let (db, m, core) = start_deploy("engine_skills_ask_skip", r);
        say(&core, "Deploy the site.").await;
        answer_settled(&db, &core, &m, json!({"option": "Skip"}), 3).await;
        say(&core, "Ask again.").await;
        carded(&m, "call_ask");
        answer_settled(&db, &core, &m, json!({"option": "Skip"}), 6).await;
        assert!(
            parsed(&m, "call_last")["missing_environment_variables"] == json!([VAR])
                && on_person(&core).await.is_empty()
        );
    }
    {
        let r = rs! { view("call_view", "deploy"), says("I asked."), says("Noted."), view("call_after", "deploy"), says("I asked again.") };
        let (db, m, core) = start_deploy("engine_skills_restart", r);
        say(&core, "Deploy the site.").await;
        answer_settled(&db, &core, &m, json!({"text": SECRET}), 3).await;
        drop(core);
        let core = Core::start(&db, &m);
        deploy(&core.home);
        say(&core, "Deploy it now.").await;
        carded(&m, "call_after");
        assert!(on_person(&core).await.len() == 1);
    }
}
