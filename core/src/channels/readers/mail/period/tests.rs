use super::*;
use axum::{Json, Router, http::Uri, routing::get};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn a_cancelled_read_resumes_from_the_last_confirmed_place() {
    let lists = Arc::new(AtomicUsize::new(0));
    let stalled = Arc::new(tokio::sync::Notify::new());
    let stall = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let routes = Router::new().fallback(get({
        let (lists, stalled, stall) = (lists.clone(), stalled.clone(), stall.clone());
        move |uri: Uri| async move {
            Json(match uri.path().rsplit('/').next().unwrap() {
                "profile" => json!({"emailAddress": "alpha@example.test"}),
                "messages" if uri.query().unwrap_or("").contains("labelIds=SENT") => {
                    json!({"resultSizeEstimate": 0})
                }
                "messages" => {
                    lists.fetch_add(1, Ordering::SeqCst);
                    json!({"messages": (0..60).map(|n| json!({"id": n.to_string()})).collect::<Vec<_>>()})
                }
                id => {
                    if stall.load(Ordering::SeqCst) {
                        stalled.notify_one();
                        std::future::pending::<()>().await;
                    }
                    json!({"id": id, "threadId": id, "labelIds": ["INBOX"], "internalDate": "2000", "payload": {"headers": []}})
                }
            })
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let token = Secret::from("fixture".to_owned());
    let progress = Progress::default();
    let read = || async {
        Mailbox::open(&root, &token)
            .await
            .unwrap()
            .count(
                DateTime::from_timestamp(1, 0).unwrap(),
                DateTime::from_timestamp(3, 0).unwrap(),
                &HashSet::new(),
                &progress,
            )
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(read().await, Count::Pending);
    stall.store(true, Ordering::SeqCst);
    tokio::select! {
        _ = read() => panic!("the read finished behind the stall"),
        () = stalled.notified() => {}
    }
    stall.store(false, Ordering::SeqCst);
    let mut count = read().await;
    while count == Count::Pending {
        count = read().await;
    }
    assert_eq!(count, Count::Complete(60));
    assert_eq!(lists.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn only_complete_mail_ranges_count() {
    let profiles = Arc::new(AtomicUsize::new(0));
    let routes=Router::new().fallback(get(move |uri:Uri| {
        let profiles=profiles.clone();
        async move {
            let mode=uri.path().split('/').nth(1).unwrap();
            let q=uri.query().unwrap_or("");
            Json(match uri.path().rsplit('/').next().unwrap(){
                "profile"=>json!({"emailAddress":if mode=="switched" && profiles.fetch_add(1,Ordering::SeqCst)>0 {"other@example.test"}else{"alpha@example.test"}}),
                "messages" if mode=="empty" =>json!({"messages":[]}),
                "messages" if mode=="omitted"=>json!({"resultSizeEstimate":0}),
                "messages" if mode=="many" && q.contains("labelIds=SENT")=>json!({"resultSizeEstimate":0}),
                "messages" if mode=="many"=>json!({"messages":(0..47).map(|n|json!({"id":n.to_string()})).collect::<Vec<_>>()}),
                "messages" if q.contains("pageToken=two") && mode=="partial"=>json!({}),
                "messages" if q.contains("pageToken=two")=>json!({"messages":[{"id":"middle"},{"id":"end"}]}),
                "messages" if q.contains("labelIds=SENT")=>json!({"messages":[{"id":"middle"}]}),
                "messages"=>json!({"messages":[{"id":"early"},{"id":"start"},{"id":"excluded"}],"nextPageToken":"two"}),
                id=>json!({"id":id,"threadId":id,"labelIds":["INBOX","SENT"],"internalDate":match id {"early"=>"999", "start"=>"1000", "end"=>"3000", _=>"2000"},"payload":{"headers":[]}}),
            })
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let token = Secret::from("fixture".to_owned());

    for (mode, expected) in [
        ("full", Some(2)),
        ("empty", Some(0)),
        ("partial", None),
        ("omitted", Some(0)),
        ("many", Some(47)),
        ("switched", None),
    ] {
        let endpoint = format!("{root}/{mode}");
        let progress = Progress::default();
        let read = || async {
            let mailbox = Mailbox::open(&endpoint, &token).await.unwrap();
            assert_eq!(mailbox.account(), "alpha@example.test");
            mailbox
                .count(
                    DateTime::from_timestamp(1, 0).unwrap(),
                    DateTime::from_timestamp(3, 0).unwrap(),
                    &HashSet::from(["excluded".to_owned()]),
                    &progress,
                )
                .await
        };
        if mode == "many" {
            assert_eq!(read().await.and_then(Result::ok), Some(Count::Pending));
        }
        let actual = read().await;
        assert_eq!(actual.is_none(), mode == "switched", "{mode}");
        assert_eq!(
            actual.and_then(Result::ok),
            expected.map(Count::Complete),
            "{mode}"
        );
    }
}

/// The final answer of a count that leaves the thread `out` out. One call also stops as pending after a second of real
/// time, whatever it has read by then.
async fn final_count(root: &str) -> Option<Result<Count, ReadError>> {
    let token = Secret::from("fixture".to_owned());
    let (start, end) = (
        DateTime::from_timestamp(1, 0).unwrap(),
        DateTime::from_timestamp(3, 0).unwrap(),
    );
    let (excluded, progress) = (HashSet::from(["out".to_owned()]), Progress::default());
    let counting = async {
        loop {
            let mailbox = Mailbox::open(root, &token).await.unwrap();
            let counted = mailbox.count(start, end, &excluded, &progress).await;
            if !matches!(counted, Some(Ok(Count::Pending))) {
                return counted;
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), counting)
        .await
        .expect("the count stays pending")
}

#[tokio::test]
async fn a_scheduled_count_never_fetches_a_body_or_a_left_out_thread() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let lists = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (seen, listed) = (calls.clone(), lists.clone());
    let routes = Router::new().fallback(get(move |uri: Uri| {
        let query = uri.query().unwrap_or("").to_owned();
        let name = uri.path().rsplit('/').next().unwrap().to_owned();
        if name == "messages" {
            listed.lock().unwrap().push(query.clone());
        } else if name != "profile" {
            seen.lock().unwrap().push((name.clone(), query.contains("format=metadata")));
        }
        async move {
            Json(match name.as_str() {
                "profile" => json!({"emailAddress": "alpha@example.test"}),
                "messages" if query.contains("labelIds=SENT") => json!({"resultSizeEstimate": 0}),
                // The last one shows its thread only in its metadata.
                "messages" => json!({"messages": [{"id": "kept", "threadId": "in"},
                    {"id": "known", "threadId": "out"}, {"id": "late"}]}),
                id => json!({"id": id, "threadId": if id == "late" { "out" } else { "in" }, "labelIds": ["INBOX"],
                    "internalDate": "2000", "payload": {"headers": []}}),
            })
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let counted = final_count(&root).await;
    assert_eq!(counted.unwrap().unwrap(), Count::Complete(1));
    let asked = |id: &str| (id.to_owned(), true);
    assert_eq!(*calls.lock().unwrap(), [asked("kept"), asked("late")]);
    // One list call for each label, and neither names the thread.
    let list = |label: &str| format!("labelIds={label}&maxResults=50&q=after%3A0+before%3A4");
    assert_eq!(*lists.lock().unwrap(), [list("INBOX"), list("SENT")]);
}

/// A mailbox whose inbox lists `messages`, and its calls but the profile's. A mail is its own thread, except `threadless`.
async fn listing(messages: serde_json::Value) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = calls.clone();
    let routes = Router::new().fallback(get(move |uri: Uri| {
        let query = uri.query().unwrap_or("").to_owned();
        let name = uri.path().rsplit('/').next().unwrap().to_owned();
        if name != "profile" {
            let kind = query.split('&').next().unwrap();
            seen.lock().unwrap().push(format!("{name} {kind}"));
        }
        let messages = messages.clone();
        async move {
            Json(match name.as_str() {
                "profile" => json!({"emailAddress": "alpha@example.test"}),
                "messages" if query.contains("labelIds=SENT") => json!({"resultSizeEstimate": 0}),
                "messages" => json!({"messages": messages}),
                id => json!({"id": id, "threadId": (id != "threadless").then_some(id), "labelIds": ["INBOX"],
                    "internalDate": "2000", "payload": {"headers": []}}),
            })
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (root, calls)
}

#[tokio::test]
async fn a_scheduled_count_without_a_thread_is_incomplete() {
    let (root, calls) = listing(json!([{"id": "threadless"}])).await;
    assert!(matches!(final_count(&root).await, Some(Err(_))));
    let expected = ["messages labelIds=INBOX", "threadless format=metadata"];
    assert_eq!(*calls.lock().unwrap(), expected);
}

#[tokio::test]
async fn a_resumed_count_asks_nothing_about_a_thread_left_out_since() {
    // More than one pass may ask about.
    let mails = (0..60).map(|n| json!({"id": n.to_string(), "threadId": n.to_string()}));
    let (root, calls) = listing(mails.collect()).await;
    let token = Secret::from("fixture".to_owned());
    let progress = Progress::default();
    let count = async |excluded: &HashSet<String>| {
        let mailbox = Mailbox::open(&root, &token).await.unwrap();
        let (start, end) = (
            DateTime::from_timestamp(1, 0),
            DateTime::from_timestamp(3, 0),
        );
        let counted = mailbox.count(start.unwrap(), end.unwrap(), excluded, &progress);
        counted.await.unwrap().unwrap()
    };
    assert_eq!(count(&HashSet::new()).await, Count::Pending);
    calls.lock().unwrap().clear();
    // The thread of the last message, which still waits, is left out.
    let excluded = HashSet::from(["59".to_owned()]);
    let total = loop {
        if let Count::Complete(total) = count(&excluded).await {
            break total;
        }
    };
    assert_eq!(total, 59);
    let calls = calls.lock().unwrap();
    let (lists, mails): (Vec<_>, Vec<_>) = calls
        .iter()
        .cloned()
        .partition(|call| call.starts_with("messages "));
    assert_eq!(lists, ["messages labelIds=INBOX", "messages labelIds=SENT"]);
    let expected: Vec<_> = (0..59).map(|id| format!("{id} format=metadata")).collect();
    assert_eq!(mails, expected);
}
