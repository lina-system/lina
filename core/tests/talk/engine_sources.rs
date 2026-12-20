use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};

use axum::{Json, Router, extract::State, http::StatusCode, routing::post};

use super::*;

const FETCH: &str = "mcp__pages_web_fetch_exa";

fn rcall_src(id: &str, path: &str) -> (String, String, Value) {
    call(id, "read", json!({"path": path}))
}

fn fcall(id: &str, url: &str) -> (String, String, Value) {
    call(id, FETCH, json!({"urls": [url]}))
}

fn src(k: &str, o: &str, c: &str, b: &str) -> (String, String, String, String) {
    (k.into(), o.into(), c.into(), b.into())
}

async fn sources(db: &Database) -> Vec<(String, String, String, String)> {
    let q = "SELECT s.kind, s.origin, m.tool_call_id, s.body, s.sha256, s.bytes, m.role, s.turn_id = m.turn_id FROM memory.sources s JOIN talk.messages m USING (message_id) ORDER BY s.source_id";
    let rows = db_rows(db, q).await;
    let mut kept: Vec<_> = rows
        .iter()
        .map(|r| {
            let body: String = r.get(3);
            assert!(
                r.get::<_, String>(4) == sha256(&body) && r.get::<_, i64>(5) == body.len() as i64
            );
            assert!(r.get::<_, &str>(6) == "tool" && r.get::<_, bool>(7));
            (r.get(0), r.get(1), r.get::<_, String>(2), body)
        })
        .collect();
    kept.sort_by(|a, b| a.2.cmp(&b.2));
    kept
}

fn given(m: &Magpie) -> String {
    last_body(m)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].to_string())
        .collect()
}

async fn mcp_rpc(
    State(pages): State<Arc<BTreeMap<String, String>>>,
    body: String,
) -> (StatusCode, Json<Value>) {
    let msg: Value = serde_json::from_str(&body).unwrap_or_default();
    let Some(id) = msg.get("id") else {
        return (StatusCode::ACCEPTED, Json(json!(null)));
    };
    let p = &msg["params"];
    let res = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => {
            json!({"protocolVersion": p["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "pages-stub", "version": "0"}})
        }
        "tools/list" => {
            json!({"tools": [{"name": "web_fetch_exa", "annotations": {"readOnlyHint": true}, "inputSchema": {"type": "object", "properties": {"urls": {"type": "array", "items": {"type": "string"}}}}}]})
        }
        "tools/call" => match p["arguments"]["urls"][0].as_str().unwrap_or_default() {
            "https://example.test/listed" => json!({"content": [], "structuredContent": [7, 9]}),
            "https://example.test/linked" => {
                json!({"content": [{"type": "resource_link", "uri": "https://example.test/report.csv", "name": "report.csv", "mimeType": "text/csv"}]})
            }
            u => {
                json!({"content": [{"type": "text", "text": pages.get(u).map_or("no such page", String::as_str)}]})
            }
        },
        _ => json!({}),
    };
    (
        StatusCode::OK,
        Json(json!({"jsonrpc": "2.0", "id": id, "result": res})),
    )
}

async fn serve_mcp(pages: BTreeMap<String, String>) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", l.local_addr().unwrap());
    let app = Router::new()
        .route("/mcp", post(mcp_rpc))
        .with_state(Arc::new(pages));
    tokio::spawn(async move { axum::serve(l, app).await });
    url
}

#[tokio::test]
async fn file_and_web_page_sources_on_engine() {
    // 1. Partial file read keeps whole original text before rewrite; model only sees slice.
    {
        let db = alpha_db("engine_sources_file");
        let wd = workdir(&db, "engine_sources_file");
        let text: String = (1..=40)
            .map(|n| format!("entry {n} of the log\n"))
            .collect();
        fs::write(wd.join("log.txt"), &text).unwrap();
        let (release, gate) = mpsc::channel();
        let r = rs! { Reply::Calls(vec![rcall_src("call_part", "log.txt:3-4")]), Reply::Gated(vec!["Read it.".into()], gate) };
        let (m, core) = run(&db, r);
        let resp = send(&core, "alpha", "Read the log.").await;
        until_requests(&m, 2).await;
        fs::write(wd.join("log.txt"), "rewritten\n").unwrap();
        release.send(()).unwrap();
        whole(resp).await;
        assert_eq!(turns(&db).await, ["complete"]);
        let p = wd.join("log.txt").to_str().unwrap().to_owned();
        assert_eq!(sources(&db).await, [src("file", &p, "call_part", &text)]);
        let g = given(&m);
        has! { &g; "entry 3 of the log" };
        lacks! { &g; "entry 30 of the log" };
        let q = "talk.session_lines WHERE line LIKE '%entry 30 of the log%'";
        assert_eq!(db_cnt(&db, q).await, 0);
    }
    // 2. Deduplicated per file, missing/empty skipped; keys/secrets redacted.
    {
        let r = rs! {
            Reply::Calls(vec![rcall_src("call_both", "one.txt;two.txt")]),
            Reply::Calls(vec![rcall_src("call_again", "one.txt"), rcall_src("call_missing", "no-such-file.txt"), rcall_src("call_empty", "empty.txt")]),
            says("Read them."),
        };
        let files = [
            ("one.txt", "the first file\n"),
            ("two.txt", "the second file\n"),
            ("empty.txt", ""),
        ];
        let (db, wd, _m, _c, _f) = ask_wd("engine_sources_once", &files, r, "Read these.").await;
        assert_eq!(turns(&db).await, ["complete"]);
        let (p1, p2) = (
            wd.join("one.txt").to_str().unwrap().to_owned(),
            wd.join("two.txt").to_str().unwrap().to_owned(),
        );
        assert_eq!(
            sources(&db).await,
            [
                src("file", &p1, "call_both", "the first file\n"),
                src("file", &p2, "call_both", "the second file\n")
            ]
        );
    }
    {
        let body = "before\n-----BEGIN PRIVATE KEY-----\nbm90LWEtcmVhbC1rZXk=\n-----END PRIVATE KEY-----\ntoken ghp_inventedinventedinvented\nafter\n";
        let r = rs! { Reply::Calls(vec![rcall_src("call_key", "deploy.txt")]), says("Read it.") };
        let (db, _wd, _m, _c, _f) = ask_wd(
            "engine_sources_key",
            &[("deploy.txt", body)],
            r,
            "Read the deploy notes.",
        )
        .await;
        let kept = sources(&db).await;
        assert_eq!(kept.len(), 1);
        let b = &kept[0].3;
        assert!(b.starts_with("before\n") && b.ends_with("after\n"));
        lacks! { b; "bm90LWEtcmVhbC1rZXk=", "inventedinvented" };
    }
    // 3. Too large file kept by digest and size with null body.
    {
        let db = alpha_db("engine_sources_large");
        fs::write(
            workdir(&db, "engine_sources_large").join("blob.txt"),
            vec![0xff; 3 << 20],
        )
        .unwrap();
        let r =
            rs! { Reply::Calls(vec![rcall_src("call_blob", "blob.txt:raw")]), says("Read it.") };
        let (_m, core) = run(&db, r);
        say(&core, "Read the blob.").await;
        let text = "\u{fffd}".repeat(3 << 20);
        let rows = db_rows(&db, "SELECT kind, body, sha256, bytes FROM memory.sources").await;
        let kept: Vec<(String, Option<String>, String, i64)> = rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
        assert_eq!(
            kept,
            [("file".into(), None, sha256(&text), text.len() as i64)]
        );
    }
    // 4. Web page read via approval card kept; 404 keeps none.
    {
        let addr = serve_text("/plan.txt", "The release is on Friday.\nBring the notes.").await;
        let (pg, gone_u) = (
            format!("http://{addr}/plan.txt"),
            format!("http://{addr}/gone.txt"),
        );
        let cs = || {
            Reply::Calls(vec![
                rcall_src("call_page", &pg),
                rcall_src("call_gone", &gone_u),
            ])
        };
        let r = rs! { cs(), says("May I?"), cs(), says("May I read the other?"), cs(), says("Read it.") };
        let (db, m, core) = start_alpha("engine_sources_page", r);
        say(&core, "Read the plan.").await;
        assert!(sources(&db).await.is_empty());
        let mut cards = on_person(&core).await;
        assert_eq!(cards.len(), 2);
        cards.sort_by_key(|c| !c.to_string().contains("gone.txt"));
        for (i, c) in cards.iter().enumerate() {
            ans_ok(&core, vs(c, "id"), json!({"option": "approve"})).await;
            until("answer turn", || async {
                (turns(&db).await.iter().filter(|s| *s == "complete").count() >= i + 2)
                    .then_some(())
            })
            .await;
            if i == 0 {
                assert!(given(&m).contains("HTTP 404") && sources(&db).await.is_empty());
            }
        }
        assert_eq!(
            sources(&db).await,
            [src(
                "web_page",
                &pg,
                "call_page",
                "The release is on Friday.\nBring the notes."
            )]
        );
    }
}

#[tokio::test]
async fn mcp_sources_and_spans() {
    let mcp_run = |db: &Database, h: &Path, agent_mcp: &str, r: Vec<Reply>| -> (Magpie, Core) {
        db.lina_core(&["agent", "set", "alpha", "--mcp-servers", agent_mcp]);
        let m = Magpie::start(r);
        let core = core_at(db, &m, h);
        (m, core)
    };
    let mcp_home = |name: &str, servers: Value| -> PathBuf {
        let h = scratch(&format!("{name}-home"));
        fs::write(
            h.join("mcp.json"),
            json!({"mcpServers": servers}).to_string(),
        )
        .unwrap();
        h
    };
    // 1. Three pages + file kept whole; span of non-ASCII text reads back with digests checked.
    {
        let db = alpha_db("engine_mcp_sources_whole");
        let wd = workdir(&db, "engine_mcp_sources_whole");
        let long = format!("Café au lait. {}", "word ".repeat(30_000));
        let pages = BTreeMap::from([
            ("https://example.test/one".into(), "The first page.".into()),
            ("https://example.test/two".into(), long.clone()),
            (
                "https://example.test/three".into(),
                "The third page.".into(),
            ),
        ]);
        let u = serve_mcp(pages.clone()).await;
        let h = mcp_home("engine_mcp_sources_whole", json!({"pages": {"url": u}}));
        let file: String = (1..=2500)
            .map(|n| format!("line {n} of the log\n"))
            .collect();
        fs::write(wd.join("log.txt"), &file).unwrap();
        let cs = vec![
            fcall("call_one", "https://example.test/one"),
            fcall("call_two", "https://example.test/two"),
            fcall("call_three", "https://example.test/three"),
            rcall_src("call_zfile", "log.txt"),
        ];
        let r = rs! { Reply::Calls(cs), says("Read them all.") };
        let (m, core) = mcp_run(&db, &h, "pages", r);
        say(&core, "Read these.").await;
        assert_eq!(turns(&db).await, ["complete"]);
        let pg = |c: &str, u: &str| src("web_page", u, c, &pages[u]);
        let fp = wd.join("log.txt").to_str().unwrap().to_owned();
        assert_eq!(
            sources(&db).await,
            [
                pg("call_one", "https://example.test/one"),
                pg("call_three", "https://example.test/three"),
                pg("call_two", "https://example.test/two"),
                src("file", &fp, "call_zfile", &file)
            ]
        );
        let stored_t: Vec<String> =
            db_col(&db, "SELECT content FROM talk.messages WHERE role = 'tool'").await;
        assert!(stored_t.len() == 4 && stored_t.iter().all(|c| !c.contains("\"source\"")));
        let read = results(&m.requests()[1].body);
        assert!(read.len() == 4 && read.iter().all(|(_, c)| !c.contains("\"source\"")));
        let page = &read.iter().find(|(c, _)| c == "call_one").unwrap().1;
        has! { page; "<external-data>", "| from: the web\n> The first page.\n</external-data>" };
        let file = &read.iter().find(|(c, _)| c == "call_zfile").unwrap().1;
        lacks! { file; "<external-data>" };
        assert!(read.iter().find(|(c, _)| c == "call_two").unwrap().1.len() < long.len());
        let selected: String = long.chars().skip(2).take(11).collect();
        assert_eq!(selected, "fé au lait.");
        let span_res: (String, Option<String>, String) = store(&db).await.scoped(&AgentId::new("alpha"), async |tx| {
            let id: i64 = tx.query_one("SELECT source_id FROM memory.sources WHERE origin = 'https://example.test/two'", &[]).await?.get(0);
            let sid: i64 = tx.query_one("SELECT memory.add_span($1, 2, 13)", &[&id]).await?.get(0);
            let r = tx.query_one("SELECT state, text FROM memory.read_span($1)", &[&sid]).await?;
            let d: String = tx.query_one("SELECT sha256 FROM memory.spans WHERE span_id = $1", &[&sid]).await?.get(0);
            Ok((r.get(0), r.get(1), d))
        }).await.unwrap();
        assert_eq!(
            span_res,
            ("ok".into(), Some(selected.clone()), sha256(&selected))
        );
    }
    // 2. Non-fetch tool output stored as tool_result with secrets redacted; empty skipped.
    {
        let db = alpha_db("engine_mcp_sources_result");
        let log = tmp().join("engine_mcp_sources_result.log");
        let h = mcp_home(
            "engine_mcp_sources_result",
            json!({"fixture": {"command": env!("CARGO_BIN_EXE_mcp-fixture"), "args": [log], "env": {"FIXTURE_KEY": "plum-orchard-42"}}}),
        );
        let cs = rcalls! { "call_echo" => mcp__fixture_look {"text": "the plan"}; "call_env" => mcp__fixture_env {"name": "FIXTURE_KEY"}; "call_none" => mcp__fixture_env {"name": "NO_SUCH"}; };
        let r = rs! { cs, says("Done.") };
        let (m, core) = mcp_run(&db, &h, "fixture", r);
        say(&core, "Look.").await;
        assert!(result(&m, "call_env").contains("\n> «redacted-secret»"));
        assert_eq!(turns(&db).await, ["complete"]);
        assert_eq!(
            sources(&db).await,
            [
                src(
                    "tool_result",
                    "mcp__fixture_look",
                    "call_echo",
                    "look: the plan"
                ),
                src(
                    "tool_result",
                    "mcp__fixture_env",
                    "call_env",
                    "«redacted-secret»"
                )
            ]
        );
    }
    // 3. Fetched URL masked, resource link and structuredContent kept as read.
    {
        let db = alpha_db("engine_mcp_sources_masked");
        let secret_page = "https://example.test/dune-lantern-77/page";
        let u = serve_mcp(BTreeMap::from([(secret_page.into(), "A page.".into())])).await;
        let h = mcp_home(
            "engine_mcp_sources_masked",
            json!({"pages": {"url": u, "headers": {"X-Key": "dune-lantern-77"}}}),
        );
        let cs = vec![
            fcall("call_link", "https://example.test/linked"),
            fcall("call_list", "https://example.test/listed"),
            fcall("call_secret", secret_page),
        ];
        let r = rs! { Reply::Calls(cs), says("Done.") };
        let (_m, core) = mcp_run(&db, &h, "pages", r);
        say(&core, "Fetch them.").await;
        assert_eq!(turns(&db).await, ["complete"]);
        assert_eq!(
            sources(&db).await,
            [
                src(
                    "web_page",
                    "https://example.test/linked",
                    "call_link",
                    "[Resource: https://example.test/report.csv (text/csv)]\nreport.csv"
                ),
                src(
                    "web_page",
                    "https://example.test/listed",
                    "call_list",
                    "[\n  7,\n  9\n]"
                ),
                src(
                    "web_page",
                    "https://example.test/«redacted-secret»/page",
                    "call_secret",
                    "A page."
                ),
            ]
        );
    }
}

/// A turn's record says it read outside text, and which call first brought it in; a file read does not count (lina#575).
#[tokio::test]
async fn a_turn_that_read_outside_text_says_which_call_first_did() {
    let marks = async |db: &Database| -> Vec<(Option<String>, Option<String>)> {
        db_rows(
            db,
            "SELECT outside_tool, outside_call FROM talk.turns ORDER BY seq",
        )
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
    };
    let db = alpha_db("engine_outside_mark");
    let wd = workdir(&db, "engine_outside_mark");
    fs::write(wd.join("notes.txt"), "my own notes\n").unwrap();
    let u = serve_mcp(BTreeMap::from([(
        "https://example.test/page".into(),
        "A page.".into(),
    )]))
    .await;
    let h = scratch("engine_outside_mark-home");
    fs::write(
        h.join("mcp.json"),
        json!({"mcpServers": {"pages": {"url": u}}}).to_string(),
    )
    .unwrap();
    db.lina_core(&["agent", "set", "alpha", "--mcp-servers", "pages"]);
    let r = rs! {
        Reply::Calls(vec![rcall_src("call_notes", "notes.txt")]),
        says("Read them."),
        Reply::Calls(vec![rcall_src("call_again", "notes.txt")]),
        Reply::Calls(vec![fcall("call_page", "https://example.test/page")]),
        Reply::Calls(vec![fcall("call_later", "https://example.test/page")]),
        says("Read it."),
    };
    let m = Magpie::start(r);
    let core = core_at(&db, &m, &h);
    say(&core, "Read my notes.").await;
    say(&core, "Read my notes, then the page.").await;
    assert_eq!(turns(&db).await, ["complete", "complete"]);
    assert_eq!(
        marks(&db).await,
        [
            (None, None),
            (Some(FETCH.to_owned()), Some("call_page".to_owned()))
        ]
    );
}

/// The lead hands each `(name, path)` to a subagent of one `task` call and answers when they are back. A subagent
/// reads its path and then answers; the subagent block tells the two apart.
fn readers(items: Vec<(&'static str, &'static str)>) -> Magpie {
    Magpie::answering(move |req| {
        let first = results(&req.body).is_empty();
        if !subagent(req) {
            if !first {
                return says("Done.");
            }
            let tasks: Vec<Value> = items
                .iter()
                .map(|(name, path)| json!({"task": format!("Read {path}."), "solutionSpace": "one look", "name": name}))
                .collect();
            return call1(
                "call_task",
                "task",
                json!({"context": "Check the notes.", "tasks": tasks}),
            );
        }
        let body = req.body.to_string();
        match items
            .iter()
            .find(|(_, path)| body.contains(&format!("Read {path}.")))
        {
            Some((name, path)) if first => {
                call1(&format!("call_{name}"), "read", json!({"path": path}))
            }
            _ => says("Looked."),
        }
    })
}

#[tokio::test]
async fn what_a_subagent_reads_is_a_source_of_the_turn_that_started_it() {
    let db = alpha_db("engine_sources_subagent");
    let wd = workdir(&db, "engine_sources_subagent");
    let text: String = (1..=40)
        .map(|n| format!("entry {n} of the log\n"))
        .collect();
    fs::write(wd.join("log.txt"), &text).unwrap();
    let m = readers(vec![("Reader", "log.txt:3-4")]);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper read the log.").await);
    assert_eq!(turns(&db).await, ["complete"]);
    let p = wd.join("log.txt").to_str().unwrap().to_owned();
    assert_eq!(sources(&db).await, [src("file", &p, "call_task", &text)]);
}

#[tokio::test]
async fn a_subagent_read_is_masked_like_the_turns_own() {
    let body = "before\n-----BEGIN PRIVATE KEY-----\nbm90LWEtcmVhbC1rZXk=\n-----END PRIVATE KEY-----\ntoken ghp_inventedinventedinvented\nafter\n";
    let db = alpha_db("engine_sources_subagent_key");
    fs::write(
        workdir(&db, "engine_sources_subagent_key").join("deploy.txt"),
        body,
    )
    .unwrap();
    let m = readers(vec![("Reader", "deploy.txt")]);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper read the deploy notes.").await);
    let kept = sources(&db).await;
    assert_eq!(kept.len(), 1);
    let b = &kept[0].3;
    assert!(b.starts_with("before\n") && b.ends_with("after\n"));
    lacks! { b; "bm90LWEtcmVhbC1rZXk=", "inventedinvented" };
}

#[tokio::test]
async fn two_subagents_of_one_call_leave_both_their_files_under_that_call() {
    let db = alpha_db("engine_sources_subagents");
    let wd = workdir(&db, "engine_sources_subagents");
    fs::write(wd.join("one.txt"), "the first file\n").unwrap();
    fs::write(wd.join("two.txt"), "the second file\n").unwrap();
    let m = readers(vec![("First", "one.txt"), ("Second", "two.txt")]);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have two helpers read.").await);
    let (p1, p2) = (
        wd.join("one.txt").to_str().unwrap().to_owned(),
        wd.join("two.txt").to_str().unwrap().to_owned(),
    );
    let mut kept = sources(&db).await;
    kept.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        kept,
        [
            src("file", &p1, "call_task", "the first file\n"),
            src("file", &p2, "call_task", "the second file\n")
        ]
    );
    assert_eq!(
        db_cnt(
            &db,
            "talk.messages WHERE role = 'tool' AND tool_call_id = 'call_task'"
        )
        .await,
        1
    );
}
