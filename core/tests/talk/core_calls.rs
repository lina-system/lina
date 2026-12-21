//! The core's own model calls on a conversation (lina#113): a summary request is one request with one system and
//! one user text, a slow one holds no turn, and each request that went out leaves one row in `public.model_calls`,
//! also one the caller stopped waiting for.

use std::sync::mpsc;

use super::*;

const SUMMARISING: &str = "You summarise one part of a conversation";
const WORK: &str = "한빛상사와 계약 금액 1,250,000원, 12월 20일 납품으로 합의했어요.";
const SECRET: &str = "sk-synthetic7f3a9c2e5b8d1f4a6c0e";
const WINDOW: i32 = 4_000;

fn key(r: &Request) -> &'static str {
    if sys(r).starts_with(SUMMARISING) {
        "summary"
    } else {
        "chat"
    }
}

/// About 30,000 characters, so two turns make a chunk the summary refiner takes and three a backlog it starts on.
fn long(turn: usize, usage: Option<Value>) -> Reply {
    let line = format!("{turn}번째 턴의 기록입니다, ok. ");
    Reply::Stream(vec![line.repeat(30_000 / line.chars().count())], usage)
}

/// Five long turns, the fifth reporting a prompt that fills the window, so the background refiner asks for a summary
/// and the next turn compacts first. The first summary request is the background one: `held` answers it.
async fn five_long_turns(
    name: &str,
    held: Reply,
    after: Vec<(&'static str, Reply)>,
) -> (Database, Magpie, Core) {
    let db = alpha_db(name);
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
    let mut replies: Vec<(&'static str, Reply)> =
        (1..=4).map(|t| ("chat", long(t, None))).collect();
    replies.push(("chat", long(5, Some(usage(3_500, 3)))));
    replies.push(("summary", held));
    replies.extend(after);
    let m = Magpie::keyed(key, replies);
    let core = Core::start(&db, &m);
    say(
        &core,
        &format!("{WORK} 열쇠는 {SECRET} 이에요. 긴 이야기를 해 주세요."),
    )
    .await;
    for t in 2..=5 {
        say(&core, &format!("{t}번째 이야기를 길게 해 주세요.")).await;
    }
    until("the background summary request", || async {
        (summary_requests(&m).len() == 1).then_some(())
    })
    .await;
    (db, m, core)
}

fn summary_requests(m: &Magpie) -> Vec<Request> {
    m.requests()
        .into_iter()
        .filter(|r| key(r) == "summary")
        .collect()
}

/// Each summary row: whether it failed and the usage it holds.
async fn summary_rows(db: &Database) -> Vec<(bool, Option<Value>)> {
    db_rows(
        db,
        "SELECT failed, usage FROM public.model_calls WHERE purpose = 'summary' ORDER BY call_id",
    )
    .await
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

/// Waits until every summary request that went out has its row, and no more rows than requests.
async fn one_row_each(db: &Database, m: &Magpie, requests: usize) -> Vec<(bool, Option<Value>)> {
    until("a row for each summary request", || async {
        let rows = summary_rows(db).await;
        (summary_requests(m).len() == requests && rows.len() == requests).then_some(rows)
    })
    .await
}

#[tokio::test]
async fn a_slow_background_summary_holds_no_turn_and_each_request_leaves_one_row() {
    let (release, gate) = mpsc::channel();
    let summary = |n: usize| ("summary", says(&format!("{n}번째 요약: 긴 기록과 {WORK}")));
    let (db, m, core) = five_long_turns(
        "core_calls_slow_summary",
        Reply::Gated(vec!["앞의 두 턴 요약.".into()], gate),
        vec![
            summary(1),
            summary(2),
            ("chat", says("여섯 번째 답이에요.")),
        ],
    )
    .await;
    // The background request holds a live claim for the first range: the turn waits instead of sending a duplicate.
    let (mut sixth, mut body) = (
        send(&core, "alpha", "6번째 이야기를 해 주세요.").await,
        String::new(),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(summary_requests(&m).len(), 1);
    release.send(()).unwrap();
    read(&mut sixth, &mut body, None).await;
    ev_end(&frames(&body), "run.completed done");
    let sent = summary_requests(&m);
    let background = &sent[0];
    let rows = one_row_each(&db, &m, 3).await;
    assert!(rows.iter().all(|(failed, _)| !failed), "{rows:?}");
    let ranges: Vec<(i64, i64)> = db_rows(
        &db,
        "SELECT from_turn, to_turn FROM memory.summaries WHERE depth = 0 ORDER BY from_turn",
    )
    .await
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    let mut kept = ranges.clone();
    kept.dedup();
    assert!(ranges.len() == 3 && kept == ranges, "{ranges:?}");

    // The final request: one system and one user text, no tools, no answer of the model's, no key in the body.
    for request in &sent {
        let body = request.body.as_object().unwrap();
        // The body keeps the order the client wrote it in; which fields it has is what counts.
        let mut fields: Vec<&str> = body.keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert!(
            fields
                == [
                    "messages",
                    "model",
                    "reasoning_effort",
                    "stream",
                    "stream_options"
                ],
            "{fields:?}"
        );
        assert!(roles(arr(&request.body["messages"])) == ["system", "user"]);
        lacks! { &request.body.to_string(); SECRET, crate::server::KEY };
        assert!(request.headers["authorization"] == format!("Bearer {}", crate::server::KEY));
    }
    has! { vs(&background.body["messages"][1], "content"); WORK };
}

#[tokio::test]
async fn a_compaction_summary_the_person_stops_still_leaves_its_row() {
    let (release, gate) = mpsc::channel();
    let (db, m, core) = five_long_turns(
        "core_calls_stopped_summary",
        Reply::Gated(vec!["앞의 두 턴 요약.".into()], gate),
        vec![
            ("summary", Reply::Hold(vec![])),
            ("summary", says("두 번째 범위 요약.")),
            ("summary", says("세 번째 범위 요약.")),
        ],
    )
    .await;
    let (mut sixth, mut body) = (
        send(&core, "alpha", "6번째 이야기를 해 주세요.").await,
        String::new(),
    );
    until("the compaction's summary request", || async {
        (summary_requests(&m).len() == 2).then_some(())
    })
    .await;
    assert!(
        stop(&core, "alpha", Some(TOKEN))
            .await
            .status()
            .is_success()
    );
    read(&mut sixth, &mut body, None).await;
    ev_end(&frames(&body), "run.cancelled done");
    // While the first background request is still held, the stopped takeover request writes its failed row.
    until("the stopped compaction summary's row", || async {
        (summary_rows(&db).await == [(true, None)]).then_some(())
    })
    .await;
    release.send(()).unwrap();
    // After the held range lands, the background pre-cover loop finishes the remaining two ranges (`(3, 4)` and `(5, 5)`).
    let rows = one_row_each(&db, &m, 4).await;
    assert!(
        rows[0] == (true, None) && rows[1..].iter().all(|(failed, _)| !failed),
        "{rows:?}"
    );
}

/// One summary request of the core's own client, on a task the test can stop.
fn asking(base: String, store: Store) -> tokio::task::JoinHandle<bool> {
    tokio::spawn(async move {
        let alpha = AgentId::new("alpha");
        let model = lina_core::model::Magpie::new(&base, crate::server::KEY)
            .unwrap()
            .recording(store);
        let request = lina_core::model::Request {
            purpose: lina_core::model::Purpose::Summary {
                agent: &alpha,
                goal_turn: None,
            },
            model: "test-model",
            effort: "low",
            conversation: "core-calls",
            system: SUMMARISING,
            input: WORK,
        };
        model.complete(request).await.is_ok()
    })
}

/// A gateway that takes the whole request, hands it to the test and never answers.
async fn silent() -> (String, tokio::sync::oneshot::Receiver<String>) {
    use tokio::io::AsyncReadExt as _;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (got, heard) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut read = Vec::new();
        let mut chunk = [0; 4096];
        let whole = loop {
            let n = socket.read(&mut chunk).await.unwrap();
            read.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&read).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                if body.len() >= length {
                    break text;
                }
            }
            assert!(n > 0, "the request ended early");
        };
        got.send(whole).unwrap();
        std::future::pending::<()>().await;
        drop(socket);
    });
    (base, heard)
}

/// A gateway whose queue of connections is full, so a new connection is never made.
async fn full() -> (String, tokio::net::TcpListener, Vec<tokio::net::TcpStream>) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(1).unwrap();
    let address = listener.local_addr().unwrap();
    let mut queued = Vec::new();
    while let Ok(Ok(stream)) = tokio::time::timeout(
        Duration::from_millis(300),
        tokio::net::TcpStream::connect(address),
    )
    .await
    {
        queued.push(stream);
        assert!(queued.len() < 64, "the queue never filled");
    }
    (format!("http://{address}/v1"), listener, queued)
}

/// A gateway that reads a request's head one byte at a time, then shuts the connection before reading any of its
/// body, and counts the connections that come after it for a second: a resend would be one.
async fn cutting() -> (String, tokio::sync::oneshot::Receiver<(String, usize)>) {
    use tokio::io::AsyncReadExt as _;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (got, heard) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(socket.read_u8().await.unwrap());
        }
        drop(socket);
        let mut later = 0;
        while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_secs(1), listener.accept()).await
        {
            later += 1;
        }
        got.send((String::from_utf8(head).unwrap(), later)).unwrap();
    });
    (base, heard)
}

async fn no_row_after(db: &Database, what: &str) {
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(summary_rows(db).await.is_empty(), "{what} left a row");
}

#[tokio::test]
async fn each_request_that_went_out_leaves_one_row_and_one_that_never_did_leaves_none() {
    let db = alpha_db("core_calls_sent_or_not");
    let store = store(&db).await;
    // Nothing listens: the request never reached a gateway.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert!(
        !asking(format!("http://{closed}/v1"), store.clone())
            .await
            .unwrap()
    );
    no_row_after(&db, "a refused connection").await;
    // Stopped while the connection is still being made.
    let (base, listener, queued) = full().await;
    let connecting = asking(base, store.clone());
    tokio::time::sleep(Duration::from_millis(500)).await;
    connecting.abort();
    assert!(connecting.await.unwrap_err().is_cancelled());
    no_row_after(&db, "a request stopped before its connection").await;
    // The queue held only the test's own connections: the request never had one, and its body was never read.
    let mut taken = 0;
    while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await
    {
        taken += 1;
    }
    assert!(
        taken == queued.len(),
        "{taken} connections, {} of the test's",
        queued.len()
    );

    // Stopped after the gateway took the whole request and before any reply: it went out.
    let (base, heard) = silent().await;
    let waiting = asking(base, store.clone());
    has! { &heard.await.unwrap(); WORK };
    waiting.abort();
    let rows = until("the stopped request's row", || async {
        Some(summary_rows(&db).await).filter(|rows| !rows.is_empty())
    })
    .await;
    assert!(rows == [(true, None)], "{rows:?}");
    // The client read the body to send it, and the gateway shut the connection having read only the head: whether
    // the gateway got the request is not known. It is a failed attempt with no usage, and it is not sent again.
    let (base, heard) = cutting().await;
    assert!(!asking(base, store.clone()).await.unwrap());
    let (head, later) = heard.await.unwrap();
    has! { &head; "POST /v1/chat/completions", "content-length: " };
    lacks! { &head; WORK };
    assert!(later == 0, "the request was sent again {later} times");
    let rows = summary_rows(&db).await;
    assert!(rows == [(true, None), (true, None)], "{rows:?}");
    // Stopped in the middle of the reply.
    let m = Magpie::start(vec![Reply::Hold(vec!["요약의 앞부분".into()])]);
    let reading = asking(m.base_url(), store.clone());
    until("the first part of the reply", || async {
        (m.written() == 1).then_some(())
    })
    .await;
    reading.abort();
    until("the cut reply's row", || async {
        (summary_rows(&db).await.len() == 3).then_some(())
    })
    .await;
    // Answered, and refused by the gateway: each went out and leaves its row.
    let m = Magpie::start(vec![
        Reply::Stream(vec!["요약.".into()], Some(usage(40, 2))),
        Reply::Status(
            500,
            json!({"error": {"message": "magpie fell over"}}).to_string(),
        ),
    ]);
    assert!(asking(m.base_url(), store.clone()).await.unwrap());
    assert!(!asking(m.base_url(), store.clone()).await.unwrap());
    assert!(m.requests().len() == 2);
    let rows = summary_rows(&db).await;
    assert!(
        rows == [
            (true, None),
            (true, None),
            (true, None),
            (false, Some(usage(40, 2))),
            (true, None)
        ],
        "{rows:?}"
    );

    // The store holds the answered request's row back, and its caller stops while it waits: the write goes on, and
    // the row keeps the answer's usage, not a failure.
    let own = owner(&db).await;
    own.batch_execute("BEGIN; LOCK TABLE public.model_calls IN SHARE MODE")
        .await
        .unwrap();
    let m = Magpie::start(vec![Reply::Stream(
        vec!["요약.".into()],
        Some(usage(41, 2)),
    )]);
    let writing = asking(m.base_url(), store.clone());
    let waits = "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_stat_activity USING (pid) WHERE NOT granted AND datname = current_database())";
    until("the row to wait on the store", || async {
        db_one::<bool>(&db, waits).await.then_some(())
    })
    .await;
    writing.abort();
    assert!(writing.await.unwrap_err().is_cancelled());
    own.batch_execute("COMMIT").await.unwrap();
    let rows = until("the held row", || async {
        Some(summary_rows(&db).await).filter(|rows| rows.len() >= 6)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(summary_rows(&db).await == rows, "a second row came");
    assert!(
        rows.len() == 6 && rows[5] == (false, Some(usage(41, 2))),
        "{rows:?}"
    );
}

#[tokio::test]
async fn memory_requests_keep_work_and_drop_provider_details() {
    use lina_core::model::{Purpose, Request as Call};
    let db = alpha_db("memory_requests_direct");
    let result = json!({"text": format!("X-Api-Key: {}\nAmount=42000", lina_core::permissions::redact::SECRET), "ref": "page:orchard"});
    let input = format!("Honey 82000 won. password: lilacDemo\ntool: {result}");
    let alpha = AgentId::new("alpha");
    let m = Magpie::start(
        rs! { says("Done."), Reply::Status(400, json!({"error":{"message":"privateEcho"}}).to_string()) },
    );
    let model = lina_core::model::Magpie::new(&m.base_url(), crate::server::KEY)
        .unwrap()
        .recording(store(&db).await);
    for purpose in [
        Purpose::Extraction { agent: &alpha },
        Purpose::Summary {
            agent: &alpha,
            goal_turn: None,
        },
    ] {
        let result = model
            .complete(Call {
                purpose,
                model: "test-model",
                effort: "low",
                conversation: "memory-check",
                system: "Invoice 42000 won. password=orchidDemo",
                input: &input,
            })
            .await;
        if matches!(purpose, Purpose::Summary { .. }) {
            let error = result.err().unwrap().into_message();
            has! { &error; "HTTP 400", "refused" };
            lacks! { &error; "privateEcho" };
        } else {
            assert!(result.is_ok());
        }
    }
    assert_eq!(m.requests().len(), 2);
    for request in m.requests() {
        let text = request.body.to_string();
        let tool = request.body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .split_once("\ntool: ")
            .unwrap()
            .1;
        assert_eq!(serde_json::from_str::<Value>(tool).unwrap(), result);
        has! { &text; "Invoice 42000 won", "Honey 82000 won" };
        lacks! { &text; "orchidDemo", "lilacDemo" };
    }
}
