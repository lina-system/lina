//! What `open` says holds today for a line corrected more than once (lina#2322).

use super::*;
use crate::{AgentId, Store};

const MONDAY: &str = "The delivery is on Monday.";
const TUESDAY: &str = "The delivery is on Tuesday.";
const WEDNESDAY: &str = "The delivery is on Wednesday.";
const PAGE: &str = "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES
    ('delivery', '*', 'concept', 'Delivery', ''), ('beta-notes', 'beta', 'concept', 'Notes', '')";

pub(super) fn parsed(stand_in: &StandIn, id: &str) -> Value {
    let answer = stand_in.answer(id);
    let text = answer["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{id}: {e}: {text}"))
}

/// One turn of `agent` that makes `calls`, and their results. The core runs the calls of a turn at the same time, so a
/// change and a read that depends on it belong in separate turns.
pub(super) async fn turn(
    core: &Core,
    stand_in: &StandIn,
    agent: &str,
    message: &str,
    calls: &[(&str, &str, Value)],
) -> Vec<Value> {
    let mut frames: Vec<Value> = calls
        .iter()
        .map(|(id, tool, args)| tool_call(id, tool, args.clone()))
        .collect();
    let answer = format!("answer-{}", calls[0].0);
    frames.push(answer_frame(&answer, None, "Done."));
    stand_in.next(&frames);
    let sent = client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": message}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(sent.status(), 200);
    let stream = tokio::time::timeout(WAIT, sent.text())
        .await
        .expect("the stream ended")
        .unwrap();
    assert!(stream.contains("event: run.completed"), "{stream}");
    calls.iter().map(|c| parsed(stand_in, c.0)).collect()
}

/// The calls that open each of `lines`, with ids of their own per `round`.
fn opens(round: &str, lines: &[String]) -> Vec<(&'static str, &'static str, Value)> {
    lines
        .iter()
        .map(|line| {
            let id: &str = format!("{round}-{line}").leak();
            (id, "open", json!({"ref": line}))
        })
        .collect()
}

/// The facts of a line that no later correction may change.
fn own(opened: &Value) -> Value {
    json!([
        opened["text"],
        opened["date"],
        opened["grade"],
        opened["page"],
        opened["sources"]
    ])
}

/// Keeps `result` as the stored result of an `open` call.
pub(super) async fn keep_result(c: &TurnCtx, uid: &str, result: &Value) {
    c.owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, tool_call_id, tool_name, grade, content, content_sha256, ts)
             SELECT $1, 'agent', 'alpha', conversation_id::text, conversation_id::text, turn_id, 'tool', $1, 'open', 'agent', $2, encode(sha256(convert_to($2, 'UTF8')), 'hex'), now()
             FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq LIMIT 1",
            &[&uid, &result.to_string()],
        )
        .await
        .unwrap();
}

async fn kept_result(c: &TurnCtx, uid: &str) -> Value {
    let content: String = c
        .scalar("SELECT content FROM talk.messages WHERE uid = $1", &[&uid])
        .await;
    serde_json::from_str(&content).unwrap()
}

#[tokio::test]
async fn every_older_line_leads_to_the_value_that_holds_today() {
    let c = TurnCtx::new("line_chain").await;
    c.database
        .lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let alpha = async |message: &str, calls: &[(&str, &str, Value)]| {
        turn(&c.core, &c.stand_in, "alpha", message, calls).await
    };

    let kept = alpha(MONDAY, &[("keep-mon", "remember", json!({"text": MONDAY}))]).await;
    let monday = kept[0]["kept"].as_str().unwrap().to_owned();
    let first = alpha("When is it?", &[("mon-1", "open", json!({"ref": monday}))])
        .await
        .remove(0);
    assert_eq!(
        (&first["state"], &first["text"]),
        (&json!("current"), &json!(MONDAY))
    );
    assert!(!first["sources"].as_array().unwrap().is_empty(), "{first}");
    let change = json!({"text": TUESDAY, "replaces": monday});
    let kept = alpha(TUESDAY, &[("keep-tue", "remember", change)]).await;
    let tuesday = kept[0]["kept"].as_str().unwrap().to_owned();

    let once = alpha(
        "When is it?",
        &[
            ("mon-2", "open", json!({"ref": monday})),
            ("tue-2", "open", json!({"ref": tuesday})),
        ],
    )
    .await;
    assert_eq!(own(&once[0]), own(&first));
    assert_eq!(
        (&once[0]["replaced_by"], &once[0]["now"]),
        (&json!(tuesday), &json!(TUESDAY))
    );
    let second = once[1].clone();
    assert_eq!(second["state"], "current");
    let change = json!({"text": WEDNESDAY, "replaces": tuesday});
    let kept = alpha(WEDNESDAY, &[("keep-wed", "remember", change)]).await;
    let wednesday = kept[0]["kept"].as_str().unwrap().to_owned();

    let all = [monday.clone(), tuesday.clone(), wednesday.clone()];
    let settled = alpha("When is it?", &opens("third", &all)).await;
    for (old, before, next) in [(0, &first, &tuesday), (1, &second, &wednesday)] {
        assert_eq!(own(&settled[old]), own(before));
        assert_eq!(settled[old]["state"], "replaced");
        assert_eq!(settled[old]["replaced_by"], *next);
        assert_eq!(settled[old]["now"], WEDNESDAY);
        assert_eq!(settled[old]["current"], wednesday);
    }
    assert_eq!(once[0]["current"], tuesday);
    assert_eq!(settled[2]["state"], "current");
    assert_eq!(settled[2]["text"], WEDNESDAY);

    // After a restart, and for another agent in a conversation of its own, which may not read alpha's messages.
    let mut c = c;
    c.core.terminate();
    c.core = c.stand_in.core_default(&c.database, &c.magpie);
    let calls = opens("restart", &all);
    let again = turn(&c.core, &c.stand_in, "alpha", "And now?", &calls).await;
    assert_eq!(again, settled);
    let calls = opens("fresh", &all);
    let fresh = turn(&c.core, &c.stand_in, "beta", "When is it?", &calls).await;
    for (seen, mut known) in fresh.into_iter().zip(settled.clone()) {
        known["sources"] = json!([]);
        assert_eq!(seen, known);
    }

    // The quoted value belongs to Wednesday's line: forgetting Tuesday's leaves it, forgetting its own takes it.
    keep_result(&c, "kept-mon", &settled[0]).await;
    // A result stored before `current` existed quotes the immediate replacement.
    let mut earlier = once[0].clone();
    earlier.as_object_mut().unwrap().remove("current");
    keep_result(&c, "kept-earlier", &earlier).await;
    let forget = async |line: &str, id: &str, then: &str| {
        let asked = format!("Forget {line}.");
        let calls = [(id, "forget", json!({"refs": [line]}))];
        let got = turn(&c.core, &c.stand_in, "alpha", &asked, &calls).await;
        assert_eq!(got[0]["forgotten"], json!([line]), "{}", got[0]);
        let calls = [(then, "open", json!({"ref": monday}))];
        turn(&c.core, &c.stand_in, "alpha", "When is it?", &calls)
            .await
            .remove(0)
    };
    let broken = forget(&tuesday, "forget-tue", "mon-no-tue").await;
    assert_eq!(kept_result(&c, "kept-mon").await["now"], WEDNESDAY);
    let scrubbed = kept_result(&c, "kept-earlier").await;
    assert!(!scrubbed.to_string().contains("Tuesday"), "{scrubbed}");
    assert_eq!(scrubbed["text"], MONDAY);
    assert_eq!(
        (&broken["state"], &broken["current"]),
        (&json!("replaced"), &Value::Null)
    );
    assert!(!broken.to_string().contains("Wednesday"), "{broken}");
    forget(&wednesday, "forget-wed", "mon-no-wed").await;
    let scrubbed = kept_result(&c, "kept-mon").await;
    assert!(!scrubbed.to_string().contains("Wednesday"), "{scrubbed}");
    assert_eq!(scrubbed["text"], MONDAY);
}

#[tokio::test]
async fn a_chain_that_ends_in_no_standing_value_revives_none_and_quotes_none() {
    let c = TurnCtx::new("line_chain_ends").await;
    c.database
        .lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    c.owner.batch_execute(PAGE).await.unwrap();
    c.stand_in.next(&[answer_frame("hello", None, "Noted.")]);
    c.post("Keep the notes.").await;
    let (said, talk_turn): (i64, Uuid) = {
        let row = c
            .owner
            .query_one(
                "SELECT message_id, turn_id FROM talk.messages WHERE speaker = 'owner'",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    let line = async |text: &str, page: &str, grade: &str| -> i64 {
        c.scalar(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             SELECT agent_id, slug, '2026-11-20', $2, $3 FROM memory.pages WHERE slug = $1 RETURNING line_id",
            &[&page, &grade, &text],
        )
        .await
    };
    let shared = async |text: &str| line(text, "delivery", "agent").await;
    let replace = async |old: i64, new: i64| {
        let sql = "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1";
        c.owner.execute(sql, &[&old, &new]).await.unwrap();
    };
    // A passage of a page at `origin` that `line` cites.
    let cite = async |line: i64, origin: &str, body: &str| {
        c.owner
            .execute(
                "WITH source AS (
                    INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body)
                    VALUES ('alpha', $1, $2, 'web_page', 'secondary', $4, encode(sha256(convert_to($5, 'UTF8')), 'hex'), octet_length($5), $5)
                    RETURNING source_id
                 ), span AS (
                    INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
                    SELECT source_id, 'alpha', 0, char_length($5), encode(sha256(convert_to($5, 'UTF8')), 'hex') FROM source
                    RETURNING span_id
                 )
                 INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id)
                 SELECT $3, $2, span_id, '*' FROM span",
                &[&talk_turn, &said, &line, &origin, &body],
            )
            .await
            .unwrap();
    };

    // Three lines each: the last ended, and the last disputed.
    let mut chains = Vec::new();
    for name in ["ended", "disputed"] {
        let chain = [
            shared(&format!("The {name} parcel is red.")).await,
            shared(&format!("The {name} parcel is green.")).await,
            shared(&format!("The {name} parcel is blue.")).await,
        ];
        replace(chain[0], chain[1]).await;
        replace(chain[1], chain[2]).await;
        chains.push(chain);
    }
    let rival = shared("The disputed parcel is black.").await;
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            tx.execute(
                "SELECT memory.end_line($1, 'gave_up', '{}')",
                &[&chains[0][2]],
            )
            .await?;
            tx.execute(
                "SELECT memory.contest_lines($1, $2, '{}')",
                &[&chains[1][2], &rival],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    // A correction on another agent's page, with a shared line behind it; and one whose source was forgotten.
    let (known, middle) = (
        shared("The van is old.").await,
        shared("The van is new.").await,
    );
    let private = line("The van is SECRET.", "beta-notes", "agent").await;
    let behind = shared("The van is BEHIND.").await;
    let withdrawn = shared("The van is WITHDRAWN.").await;
    let before_withdrawn = shared("The van is parked.").await;
    let gone: i64 = c
        .scalar(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
             VALUES ('alpha:gone', 'agent', 'alpha', 'user', 'agent', 'a note', 'x', now()) RETURNING message_id",
            &[],
        )
        .await;
    c.owner
        .execute(
            "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
            &[&withdrawn, &gone],
        )
        .await
        .unwrap();
    c.owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&gone],
        )
        .await
        .unwrap();
    for (old, new) in [
        (known, middle),
        (middle, private),
        (private, behind),
        (before_withdrawn, withdrawn),
    ] {
        replace(old, new).await;
    }
    // Corrections that point back at each other.
    let round = [
        shared("Loop one.").await,
        shared("Loop two.").await,
        shared("Loop three.").await,
    ];
    for (old, new) in [(0, 1), (1, 2), (2, 1)] {
        replace(round[old], round[new]).await;
    }
    // A correction taken from a notice someone else wrote, and a rival notice.
    let before_notice = shared("The depot opens at nine.").await;
    let notice = line("The depot opens at NOTICE.", "delivery", "external").await;
    let other_notice = line("The depot opens at RIVAL.", "delivery", "external").await;
    replace(before_notice, notice).await;
    cite(
        notice,
        "https://one.example.org",
        "The depot opens at NOTICE.",
    )
    .await;
    cite(
        other_notice,
        "https://two.example.org",
        "The depot opens at RIVAL.",
    )
    .await;

    let refer = |id: i64| format!("line:{id}");
    let open = async |id: &str, line: i64| -> Value {
        let calls = [(id, "open", json!({"ref": refer(line)}))];
        turn(&c.core, &c.stand_in, "alpha", "Look it up.", &calls)
            .await
            .remove(0)
    };
    let mut seen = Vec::new();
    for (id, line, last, words) in [
        (
            "ended",
            chains[0][0],
            Some((chains[0][2], "ended")),
            &["green", "blue"][..],
        ),
        (
            "disputed",
            chains[1][0],
            Some((chains[1][2], "contested")),
            &["green", "blue", "black"],
        ),
        (
            "private",
            known,
            Some((middle, "replaced")),
            &["new", "SECRET", "BEHIND"],
        ),
        ("withdrawn", before_withdrawn, None, &["WITHDRAWN"]),
        (
            "loop",
            round[0],
            Some((round[1], "replaced")),
            &["two", "three"],
        ),
    ] {
        let mut opened = open(id, line).await;
        seen.push((line, opened.clone()));
        assert_eq!(opened["state"], "replaced", "{opened}");
        assert!(opened.get("now").is_none(), "{id}: {opened}");
        assert_eq!(
            opened.as_object_mut().unwrap().remove("current"),
            Some(Value::Null),
            "{id}"
        );
        let said = opened.to_string();
        assert!(words.iter().all(|w| !said.contains(w)), "{id}: {opened}");
        assert_eq!(
            opened.get("replaced_by").is_none(),
            id == "withdrawn",
            "{opened}"
        );
        if id == "loop" {
            assert_eq!(opened["last_state"], "replaced");
            continue;
        }
        assert_eq!(
            opened.get("last"),
            last.map(|(l, _)| json!(refer(l))).as_ref(),
            "{id}"
        );
        assert_eq!(
            opened.get("last_state"),
            last.map(|(_, s)| json!(s)).as_ref(),
            "{id}"
        );
    }

    // A last line disputed only by a line of another agent reads as current, and that line is not named.
    let before_shown = shared("The bus is late.").await;
    let shown = shared("The bus is on time.").await;
    let unseen = line("The bus is UNSEEN.", "beta-notes", "agent").await;
    replace(before_shown, shown).await;
    let contest =
        "UPDATE memory.lines SET state = 'contested', contested_with = $2 WHERE line_id = $1";
    c.owner.execute(contest, &[&shown, &unseen]).await.unwrap();
    let opened = open("unseen-rival", before_shown).await;
    assert_eq!(
        (&opened["current"], &opened["now"]),
        (&json!(refer(shown)), &json!("The bus is on time."))
    );
    assert!(!opened.to_string().contains(&refer(unseen)), "{opened}");
    let calls = [("seen-rival", "open", json!({"ref": refer(before_shown)}))];
    let opened = turn(&c.core, &c.stand_in, "beta", "Look it up.", &calls)
        .await
        .remove(0);
    assert_eq!(
        (&opened["current"], &opened["last"], &opened["last_state"]),
        (&Value::Null, &json!(refer(shown)), &json!("contested"))
    );
    assert!(opened.get("now").is_none(), "{opened}");

    // Outside material is named and never quoted as the person's own fact.
    let opened = open("notice", before_notice).await;
    assert_eq!(opened["current"], refer(notice));
    assert!(
        opened.get("now").is_none() && !opened.to_string().contains("NOTICE"),
        "{opened}"
    );
    // The same notice told again is no second witness: a dispute it is part of stays as undecided as before.
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            tx.execute(
                "SELECT memory.contest_lines($1, $2, '{}')",
                &[&notice, &other_notice],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let disputed = open("notice-disputed", notice).await;
    assert_eq!(disputed["trusted"], Value::Null, "{disputed}");
    cite(
        notice,
        "https://one.example.org",
        "Again: the depot opens at NOTICE.",
    )
    .await;
    let retold = open("notice-retold", notice).await;
    assert_eq!(
        (&retold["trusted"], &retold["trust_reason"]),
        (&disputed["trusted"], &disputed["trust_reason"])
    );
    let old = open("notice-old", before_notice).await;
    assert_eq!(
        (&old["current"], &old["last_state"]),
        (&Value::Null, &json!("contested"))
    );
    seen.extend([(before_notice, old), (notice, retold)]);

    // The same after a restart, and for another agent in a conversation of its own.
    let mut c = c;
    c.core.terminate();
    c.core = c.stand_in.core_default(&c.database, &c.magpie);
    for (agent, round) in [("alpha", "restart"), ("beta", "fresh")] {
        // The private line is beta's own, and beta may not read the message and passages alpha's notice cites.
        if agent == "beta" {
            seen.retain(|(line, _)| ![known, notice].contains(line));
        }
        let (lines, before): (Vec<String>, Vec<Value>) = seen
            .iter()
            .map(|(line, opened)| (refer(*line), opened.clone()))
            .unzip();
        let calls = opens(round, &lines);
        let after = turn(&c.core, &c.stand_in, agent, "Look it up.", &calls).await;
        assert_eq!(after, before, "{round}");
    }
}
