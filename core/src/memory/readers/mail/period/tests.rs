use super::*;
use axum::{Json, Router, http::Uri, routing::get};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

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
            let mailbox = Mailbox::open(&endpoint, &token, &[]).await.unwrap();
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

#[tokio::test]
async fn a_scheduled_count_never_fetches_a_body_or_a_left_out_thread() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = calls.clone();
    let routes = Router::new().fallback(get(move |uri: Uri| {
        let query = uri.query().unwrap_or("").to_owned();
        let name = uri.path().rsplit('/').next().unwrap().to_owned();
        if !matches!(name.as_str(), "profile" | "messages") {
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
    let token = Secret::from("fixture".to_owned());
    let mailbox = Mailbox::open(&root, &token, &[]).await.unwrap();
    let counted = mailbox
        .count(
            DateTime::from_timestamp(1, 0).unwrap(),
            DateTime::from_timestamp(3, 0).unwrap(),
            &HashSet::from(["out".to_owned()]),
            &Progress::default(),
        )
        .await;
    assert_eq!(counted.unwrap().unwrap(), Count::Complete(1));
    let asked = |id: &str| (id.to_owned(), true);
    assert_eq!(*calls.lock().unwrap(), [asked("kept"), asked("late")]);
}

#[tokio::test]
async fn a_scheduled_count_without_a_thread_is_incomplete() {
    let routes = Router::new().fallback(get(|uri: Uri| async move {
        let sent = uri.query().unwrap_or("").contains("labelIds=SENT");
        Json(match uri.path().rsplit('/').next().unwrap() {
            "profile" => json!({"emailAddress": "alpha@example.test"}),
            "messages" if sent => json!({"resultSizeEstimate": 0}),
            "messages" => json!({"messages": [{"id": "threadless"}]}),
            id => json!({"id": id, "labelIds": ["INBOX"], "internalDate": "2000", "payload": {"headers": []}}),
        })
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let token = Secret::from("fixture".to_owned());
    let mailbox = Mailbox::open(&root, &token, &[]).await.unwrap();
    let counted = mailbox
        .count(
            DateTime::from_timestamp(1, 0).unwrap(),
            DateTime::from_timestamp(3, 0).unwrap(),
            &HashSet::from(["out".to_owned()]),
            &Progress::default(),
        )
        .await;
    assert!(matches!(counted, Some(Err(_))));
}
