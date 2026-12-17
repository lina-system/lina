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
                id=>json!({"id":id,"labelIds":["INBOX","SENT"],"internalDate":match id {"early"=>"999", "start"=>"1000", "end"=>"3000", _=>"2000"},"payload":{"headers":[]}}),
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
