// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A session against a core that speaks the real contract.

use std::path::Path;
use std::time::Duration;

use lina_native_client::{
    AgentId, Answer, Api, ApiError, Cache, ClientName, ClientState, Connection, ConversationKey, Delivery, LoadStatus,
    NewItem, OutgoingMessage, ReadFailure, ServerUrl, Session, Timing, Token,
};
use lina_native_fake_core::{CODE, FakeCore, QUICK, TOKEN, settled, texts, until};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::{Builder, Handle};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, interval, pause, resume, timeout};

fn alpha() -> ConversationKey {
    ConversationKey::Agent(AgentId::new("alpha"))
}

/// A session with alpha's conversation on screen and every first read done.
async fn on_screen(core: &mut FakeCore, cache: Option<&Path>) -> Session {
    let cache = cache.map(|path| Cache::new(path, &core.server));
    let session = Session::start(&Handle::current(), core.api(), cache, QUICK);
    session.open_conversation(alpha());
    core.next_socket().await;
    until(&session, "the first screen", |state| {
        state.connection() == Connection::Online && !texts(state).is_empty()
    })
    .await;
    settled(&session).await;
    session
}

/// Something that is not a core and gives every request this answer.
async fn answers(head: String, body: &'static str) -> ServerUrl {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let answer = format!(
        "HTTP/1.1 {head}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    tokio::spawn(async move {
        loop {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(connection.read_u8().await.unwrap());
            }
            connection.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    ServerUrl::parse(&format!("http://{address}")).unwrap()
}

/// Something that reads one request, writes this and then nothing more. Tells when it has.
async fn stalls(answer: &'static str) -> (Api, oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (written, stalled) = oneshot::channel();
    tokio::spawn(async move {
        let (mut connection, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(connection.read_u8().await.unwrap());
        }
        connection.write_all(answer.as_bytes()).await.unwrap();
        written.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let server = ServerUrl::parse(&format!("http://{address}")).unwrap();
    let api = Api::new(server, ClientName::Desktop, Token::new(TOKEN).unwrap()).unwrap();
    (api, stalled)
}

#[tokio::test]
async fn a_paired_device_shows_the_list_and_follows_the_open_conversation() {
    let mut core = FakeCore::start().await;
    let paired = Api::pair(&core.server, ClientName::Mobile, "abcd-efgh").await.unwrap();
    assert_eq!((paired.token.expose(), paired.name.as_str()), (TOKEN, "desk"));

    let session = on_screen(&mut core, None).await;
    assert_eq!(session.read(|state| state.agents()[0].name.clone()), "alpha");
    assert_eq!(
        core.unused_tickets(),
        0,
        "the socket is opened with the ticket, not with the token"
    );

    core.write("alpha", "m2", "news");
    until(&session, "the live message", |state| texts(state) == ["hello", "news"]).await;
}

#[tokio::test]
async fn a_reconnect_takes_a_new_ticket_and_goes_on_from_the_stored_cursor() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    let cursor = session.read(|state| state.cursor().unwrap().to_string());
    core.take_requests();

    core.cut(|core| core.write("alpha", "m2", "while away"));
    assert_eq!(core.next_socket().await, Some(cursor));
    until(&session, "the missed message", |state| {
        texts(state) == ["hello", "while away"]
    })
    .await;
    let reads = core.take_requests();
    assert!(
        !reads.iter().any(|read| read.contains("items")),
        "nothing said the items changed: {reads:?}"
    );
}

#[tokio::test]
async fn a_core_that_does_not_know_the_cursor_makes_the_session_read_everything_again() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    core.replace_history("alpha", "m9", "from the restored store");
    core.restart();
    until(&session, "the new history", |state| {
        texts(state) == ["from the restored store"]
    })
    .await;
    settled(&session).await;
    assert_eq!(session.read(|state| texts(state).join(",")), "from the restored store");
}

#[tokio::test]
async fn a_refused_token_and_a_core_that_is_away_are_different() {
    let core = FakeCore::start().await;
    let wrong = Api::new(core.server.clone(), ClientName::Desktop, Token::new("wrong").unwrap()).unwrap();
    let refused = Session::start(&Handle::current(), wrong, None, QUICK);
    until(&refused, "refused", |state| state.connection() == Connection::Refused).await;

    // A port that was free a moment ago has no core on it.
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let nowhere = ServerUrl::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let api = Api::new(nowhere, ClientName::Desktop, Token::new(TOKEN).unwrap()).unwrap();
    assert!(matches!(api.agents().await, Err(ApiError::Unreachable(_))));
    let away = Session::start(&Handle::current(), api, None, QUICK);
    until(&away, "offline", |state| {
        state.connection() == Connection::Offline
            && state.agents_status() == LoadStatus::Failed(ReadFailure::Unavailable)
    })
    .await;
}

#[tokio::test]
async fn removing_the_pairing_ends_the_session_and_deletes_the_cache() {
    let mut core = FakeCore::start().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("cache.json");
    on_screen(&mut core, Some(&path)).await.close().await;
    assert!(path.exists());

    let session = on_screen(&mut core, Some(&path)).await;
    core.revoke();
    until(&session, "refused", |state| state.connection() == Connection::Refused).await;
    assert!(!path.exists());
    assert!(session.read(|state| state.agents().is_empty() && state.conversation().is_none()));
}

#[tokio::test]
async fn a_pairing_removed_while_the_app_was_closed_leaves_nothing_of_the_cache() {
    let mut core = FakeCore::start().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("cache.json");
    on_screen(&mut core, Some(&path)).await.close().await;
    core.revoke();

    let cache = Cache::new(&path, &core.server);
    let session = Session::start(&Handle::current(), core.api(), Some(cache), QUICK);
    until(&session, "refused", |state| state.connection() == Connection::Refused).await;
    assert!(!path.exists());
    assert!(session.read(|state| state.agents().is_empty() && state.conversation().is_none()));
}

#[tokio::test]
async fn a_401_that_is_not_the_cores_does_not_count_as_a_removed_pairing() {
    let head = "401 Unauthorized\r\ncontent-type: text/html".to_owned();
    let proxy = answers(head, "<html>Sign in</html>").await;
    let api = Api::new(proxy, ClientName::Desktop, Token::new(TOKEN).unwrap()).unwrap();
    let error = api.agents().await.unwrap_err();
    assert!(matches!(error, ApiError::Refused { status: 401, .. }), "{error:?}");
}

#[tokio::test]
async fn a_redirect_does_not_carry_the_token_to_another_host() {
    let other = answers(
        "200 OK\r\ncontent-type: application/json".to_owned(),
        r#"{"agents": []}"#,
    )
    .await;
    let core = answers(format!("307 Temporary Redirect\r\nlocation: {}", other.as_str()), "").await;
    let api = Api::new(core, ClientName::Desktop, Token::new(TOKEN).unwrap()).unwrap();
    let answer = api.agents().await;
    assert!(
        matches!(answer, Err(ApiError::Refused { status: 307, .. })),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_socket_that_says_nothing_is_replaced() {
    let mut core = FakeCore::start().await;
    let timing = Timing {
        silence: Duration::from_millis(20),
        ..QUICK
    };
    let _session = Session::start(&Handle::current(), core.api(), None, timing);
    assert_eq!(core.next_socket().await, None);
    // On a slow machine a socket can be given up before its first message, which brings the cursor.
    let goes_on = async { while core.next_socket().await.is_none() {} };
    timeout(Duration::from_secs(20), goes_on)
        .await
        .expect("a new socket goes on from the cursor");
}

#[tokio::test]
async fn sending_the_same_message_again_posts_it_once() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    let message = OutgoingMessage::new("good morning");
    let first = session.send(alpha(), message.clone()).await.unwrap();
    let again = session.send(alpha(), message).await.unwrap();
    assert_eq!((first.delivery, again.delivery), (None, Some(Delivery::Duplicate)));
    assert_eq!(first.message_id, again.message_id);
    assert_eq!(core.texts("alpha"), ["hello", "good morning"]);
    until(&session, "the sent message", |state| {
        texts(state) == ["hello", "good morning"]
    })
    .await;
}

#[tokio::test]
async fn a_refused_message_says_why_and_is_not_shown() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    core.refuse_sends();
    let refused = session
        .send(alpha(), OutgoingMessage::new("too late"))
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, ApiError::Refused { status: 409, code, .. } if code == "goal_unavailable"),
        "{refused:?}"
    );
    assert_eq!(session.read(|state| texts(state).len()), 1);
}

#[tokio::test]
async fn a_message_the_core_lets_in_and_then_drops_is_told_apart_from_a_lost_answer() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    core.lose_answers(true);
    let lost = session.send(alpha(), OutgoingMessage::new("lost")).await;
    assert!(matches!(lost, Err(ApiError::Contract(_))), "{lost:?}");
    core.give_up_sends();
    let dropped = session.send(alpha(), OutgoingMessage::new("dropped")).await;
    assert!(matches!(dropped, Err(ApiError::GivenUp)), "{dropped:?}");
}

// The clock stands still until nothing is left to do but wait, so these take no time.

#[tokio::test]
async fn an_answer_that_does_not_come_or_stops_half_way_is_given_up() {
    let half = "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n";
    for answer in ["", half] {
        let (api, stalled) = stalls(answer).await;
        let sent = tokio::spawn(async move { api.send(&alpha(), &OutgoingMessage::new("hi")).await.map(|_| ()) });
        stalled.await.unwrap();
        pause();
        let ended = timeout(Duration::from_secs(31), sent).await.expect("given up").unwrap();
        assert!(matches!(ended, Err(ApiError::Unreachable(_))), "{ended:?}");
        resume();
    }
}

#[tokio::test]
async fn a_stream_that_falls_silent_is_given_up() {
    let (api, _stalled) =
        stalls("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n").await;
    let mut stream = api.send(&alpha(), &OutgoingMessage::new("hi")).await.unwrap();
    pause();
    let ended = timeout(Duration::from_secs(31), stream.next()).await.expect("given up");
    assert!(matches!(ended, Err(ApiError::Unreachable(_))), "{ended:?}");
}

#[tokio::test]
async fn a_core_that_only_says_it_is_there_does_not_hold_a_message_up() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = ServerUrl::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let (let_in, mut message_let_in) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut connection, _) = listener.accept().await.unwrap();
            let let_in = let_in.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(connection.read_u8().await.unwrap());
                }
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                connection.write_all(head.as_bytes()).await.unwrap();
                if String::from_utf8(request).unwrap().contains("/talk ") {
                    let_in.send(()).unwrap();
                }
                let mut every = interval(Duration::from_secs(10));
                loop {
                    every.tick().await;
                    if connection.write_all(b": keepalive\n\n").await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let api = Api::new(server, ClientName::Desktop, Token::new(TOKEN).unwrap()).unwrap();
    let rarely = Duration::from_secs(600);
    let timing = Timing {
        first_retry: rarely,
        longest_retry: rarely,
        silence: rarely,
    };
    let session = Session::start(&Handle::current(), api, None, timing);
    let start = Instant::now();
    let sent = session.send(alpha(), OutgoingMessage::new("hi"));
    message_let_in.recv().await.unwrap();
    pause();
    let ended = timeout(Duration::from_secs(45), sent).await.expect("given up");
    assert!(matches!(ended, Err(ApiError::Unreachable(_))), "{ended:?}");
    assert!(start.elapsed() >= Duration::from_secs(29), "ended by the limit");
    timeout(Duration::from_secs(1), session.all_sent())
        .await
        .expect("nothing is on its way");
}

#[tokio::test]
async fn a_message_that_waits_for_a_turn_is_posted_once_and_in_order_when_it_is_sent_again() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    core.start_turn();
    let first = OutgoingMessage::new("first");
    let sent = session.send(alpha(), first.clone());
    core.reached(1).await;
    pause();
    let ended = timeout(Duration::from_secs(45), sent).await.expect("given up");
    assert!(matches!(ended, Err(ApiError::Unreachable(_))), "{ended:?}");
    resume();

    let second = session.send(alpha(), OutgoingMessage::new("second"));
    core.reached(2).await;
    let again = session.send(alpha(), first);
    core.reached(3).await;
    core.end_turn();
    assert_eq!(second.await.unwrap().delivery, Some(Delivery::Steered));
    assert_eq!(again.await.unwrap().delivery, Some(Delivery::Duplicate));
    assert_eq!(core.texts("alpha"), ["hello", "first", "second"]);
}

#[tokio::test]
async fn a_message_is_on_its_way_until_the_core_has_it() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    core.hold_sends(true);
    drop(session.send(alpha(), OutgoingMessage::new("goodbye")));
    let mut all_sent = Box::pin(session.all_sent());
    core.reached(1).await;
    tokio::select! {
        biased;
        () = &mut all_sent => panic!("the core has not stored it yet"),
        () = std::future::ready(()) => {}
    }
    core.hold_sends(false);
    timeout(Duration::from_secs(20), all_sent).await.expect("all are sent");
    drop(session);
    assert_eq!(core.texts("alpha"), ["hello", "goodbye"]);
}

#[tokio::test]
async fn the_core_knows_a_message_that_is_further_back_than_the_newest_page() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    let sent = OutgoingMessage::new("good morning");
    session.send(alpha(), sent.clone()).await.unwrap();
    for n in 0..60 {
        core.write("alpha", &format!("n{n}"), "news");
    }
    for (message, held) in [(sent, true), (OutgoingMessage::new("good morning"), false)] {
        let id = message.id_in_history(&AgentId::new("alpha"));
        let answer = session.call(async move |api| api.holds(&alpha(), &id).await).await;
        assert_eq!(answer.unwrap(), held);
    }
}

#[tokio::test]
async fn older_pages_join_in_front_and_stay_while_new_messages_arrive() {
    let mut core = FakeCore::start().await;
    for n in 2..=120 {
        core.write("alpha", &format!("m{n}"), &format!("text {n}"));
    }
    let session = on_screen(&mut core, None).await;
    assert_eq!(session.read(|state| texts(state).len()), 50);
    session.load_older();
    until(&session, "the second page", |state| texts(state).len() == 100).await;
    core.write("alpha", "m121", "text 121");
    until(&session, "the live message", |state| {
        texts(state).last() == Some(&"text 121")
    })
    .await;
    assert_eq!(session.read(|state| texts(state)[0].to_owned()), "text 21");
    session.load_older();
    until(&session, "the first page", |state| texts(state).len() == 121).await;
    assert!(!session.read(|state| state.conversation().unwrap().has_older()));
}

#[tokio::test]
async fn a_todo_waits_until_the_owner_ticks_it_off() {
    let mut core = FakeCore::start().await;
    let session = on_screen(&mut core, None).await;
    let new = NewItem {
        text: "water the plants".into(),
        agent: Some(AgentId::new("alpha")),
        due: None,
    };
    let item = session
        .call(|api| async move { api.add_item(&new).await })
        .await
        .unwrap();
    until(&session, "the to-do", |state| {
        state.waiting().any(|(waiting, _)| waiting.id == item.id)
    })
    .await;
    session
        .call(|api| async move { api.answer(&item.id, &Answer::text("")).await })
        .await
        .unwrap();
    until(&session, "an empty list", |state| state.items().is_empty()).await;
}

#[tokio::test]
async fn an_unknown_agent_and_a_wrong_code_have_their_own_answers() {
    let mut core = FakeCore::start().await;
    let session = core.session();
    session.open_conversation(ConversationKey::Agent(AgentId::new("nobody")));
    core.next_socket().await;
    until(&session, "missing", |state| {
        state.conversation().unwrap().status() == LoadStatus::Failed(ReadFailure::Missing)
    })
    .await;
    let wrong = Api::pair(
        &core.server,
        ClientName::Desktop,
        &CODE.to_lowercase().replace('a', "b"),
    )
    .await;
    assert!(matches!(wrong, Err(ApiError::Unauthorized)));
}

#[tokio::test]
async fn the_next_start_draws_from_the_cache_and_reads_only_what_changed() {
    let mut core = FakeCore::start().await;
    let folder = tempfile::tempdir().unwrap();
    let cache = || Some(Cache::new(folder.path().join("cache.json"), &core.server));
    let first = Session::start(&Handle::current(), core.api(), cache(), QUICK);
    first.open_conversation(alpha());
    until(&first, "the first screen", |state| !texts(state).is_empty()).await;
    settled(&first).await;
    first.close().await;

    let second = Session::start(&Handle::current(), core.api(), cache(), QUICK);
    assert_eq!(
        second.read(|state| texts(state).join(",")),
        "hello",
        "drawn before anything was read"
    );
    drop(second);
    core.take_requests();
    core.add_agent("beta");

    let third = Session::start(&Handle::current(), core.api(), cache(), QUICK);
    until(&third, "the new agent", |state| state.agents().len() == 2).await;
    assert_eq!(core.take_requests(), ["GET /agents"]);
    while core.next_socket().await.is_none() {}
}

/// A core with 120 messages of alpha, and a session that shows the newest 100 of them and has kept them.
async fn two_pages_on_screen(path: &Path) -> (FakeCore, Session) {
    let mut core = FakeCore::start().await;
    for n in 2..=120 {
        core.write("alpha", &format!("m{n}"), &format!("text {n}."));
    }
    let session = on_screen(&mut core, Some(path)).await;
    session.load_older();
    until(&session, "the second page", |state| texts(state).len() == 100).await;
    settled(&session).await;
    (core, session)
}

/// `m30` is older than the newest page, `m110` is in it.
const FORGOTTEN: [(&str, &str); 2] = [("m30", "text 30."), ("m110", "text 110.")];

#[tokio::test]
async fn a_message_forgotten_while_the_app_was_closed_leaves_the_screen_and_the_cache() {
    for (id, text) in FORGOTTEN {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("cache.json");
        let (core, session) = two_pages_on_screen(&path).await;
        session.close().await;
        assert!(std::fs::read_to_string(&path).unwrap().contains(text));
        core.forget("alpha", id);
        core.write("alpha", "m121", "text 121.");

        let cache = Cache::new(&path, &core.server);
        let session = Session::start(&Handle::current(), core.api(), Some(cache), QUICK);
        until(&session, "the new message", |state| texts(state).contains(&"text 121.")).await;
        settled(&session).await;
        let (gone, held) = session.read(|state| (!texts(state).contains(&text), texts(state).len()));
        assert_eq!((gone, held), (true, 100), "{id}");
        session.close().await;
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.contains("text 121.") && !kept.contains(text), "{id}");
    }
}

#[tokio::test]
async fn a_message_forgotten_while_the_app_was_offline_leaves_the_screen_and_the_cache() {
    for (id, text) in FORGOTTEN {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("cache.json");
        let (core, session) = two_pages_on_screen(&path).await;
        core.cut(|core| {
            core.forget("alpha", id);
            core.write("alpha", "m121", "text 121.");
        });
        until(&session, "the new message", |state| texts(state).contains(&"text 121.")).await;
        settled(&session).await;
        assert!(!session.read(|state| texts(state).contains(&text)), "{id}");
        let first = session.read(|state| texts(state)[0].to_owned());
        assert_eq!(first, "text 21.", "the older page stays loaded");
        session.close().await;
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.contains("text 121.") && !kept.contains(text), "{id}");
    }
}

#[tokio::test]
async fn a_change_that_cannot_be_read_leaves_nothing_old_in_the_cache() {
    let mut core = FakeCore::start().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("cache.json");
    on_screen(&mut core, Some(&path)).await.close().await;
    assert!(std::fs::read_to_string(&path).unwrap().contains("hello"));
    // A crash in the middle of a write leaves this one.
    let beside = path.with_extension("new");
    std::fs::copy(&path, &beside).unwrap();
    core.forget("alpha", "m1");
    core.fail_reads(true);

    let cache = Cache::new(&path, &core.server);
    let session = Session::start(&Handle::current(), core.api(), Some(cache), QUICK);
    until(&session, "the failed read", |state| {
        state.agents_status() == LoadStatus::Failed(ReadFailure::Unavailable)
    })
    .await;
    session.close().await;
    let kept = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(!kept.contains("hello"), "{kept}");
    assert!(!beside.exists());
}

#[tokio::test]
async fn a_resync_replaces_what_the_cache_held() {
    let mut core = FakeCore::start().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("cache.json");
    on_screen(&mut core, Some(&path)).await.close().await;
    core.replace_history("alpha", "m9", "after the restart");
    core.restart();

    let session = Session::start(
        &Handle::current(),
        core.api(),
        Some(Cache::new(&path, &core.server)),
        QUICK,
    );
    assert_eq!(session.read(|state| texts(state).join(",")), "hello");
    until(&session, "the new history", |state| {
        texts(state) == ["after the restart"]
    })
    .await;
    settled(&session).await;
    session.close().await;
    let kept = std::fs::read_to_string(&path).unwrap();
    assert!(kept.contains("after the restart") && !kept.contains("hello"));
}

#[test]
fn a_resync_has_deleted_the_cache_before_the_app_hears_of_it() {
    // One thread for the session and one for blocking work, which is kept busy: a deletion left to it would wait.
    let mut runtime = Builder::new_current_thread();
    let runtime = runtime.enable_all().max_blocking_threads(1).build().unwrap();
    runtime.block_on(async {
        let mut core = FakeCore::start().await;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("cache.json");
        on_screen(&mut core, Some(&path)).await.close().await;
        assert!(path.exists());
        let (_busy, ends) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || ends.recv());

        core.restart();
        core.hold_reads(true);
        let cache = Cache::new(&path, &core.server);
        let session = Session::start(&Handle::current(), core.api(), Some(cache), QUICK);
        until(&session, "the resync", |state| {
            state.agents_status() == LoadStatus::Outdated
        })
        .await;
        assert!(!path.exists());
    });
}

#[tokio::test]
async fn what_a_resync_made_old_is_marked_and_not_kept_until_it_is_read_again() {
    let mut core = FakeCore::start().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("cache.json");
    on_screen(&mut core, Some(&path)).await.close().await;
    core.replace_history("alpha", "m9", "after the restart");
    core.restart();
    core.hold_reads(true);

    let cache = Cache::new(&path, &core.server);
    let session = Session::start(&Handle::current(), core.api(), Some(cache), QUICK);
    let status = |state: &ClientState| (state.agents_status(), state.conversation().unwrap().status());
    until(&session, "the resync", |state| state.connection() == Connection::Online).await;
    assert_eq!(
        session.read(|state| (status(state), texts(state).join(","))),
        ((LoadStatus::Outdated, LoadStatus::Outdated), "hello".to_owned())
    );
    // The session opens another socket only once it is done with the resync.
    core.next_socket().await;
    core.cut(|_| {});
    core.next_socket().await;
    assert!(!path.exists());

    core.hold_reads(false);
    until(&session, "the new history", |state| {
        texts(state) == ["after the restart"] && status(state) == (LoadStatus::Ready, LoadStatus::Ready)
    })
    .await;
}
