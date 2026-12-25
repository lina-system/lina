//! feed_propose in a turn and the person's read of it (lina#814).

use super::*;
use crate::server::{OTHER_ADDRESS, OWNER_ADDRESS};

const NEWS: &str = "https://example.com/news";
const PAGE: &str = "Harbor Hall\nPublished: 2027-01-10\nHarbor Festival opens on 5 March 2027.\nWinter Gala of 20 February is cancelled.\n";

fn read(id: &str, tool: &str, kind: &str, source: &str, text: &str) -> Vec<Value> {
    vec![
        line_frame(
            json!({"type": "message", "id": format!("start-{id}"), "message": {
            "role": "assistant", "timestamp": 1, "content": [{"type": "toolCall", "id": id, "name": tool, "arguments": {"path": source}}]}}),
        ),
        json!({"type": "read", "tool": tool, "call": id, "kind": kind, "source": source, "text": text}),
        json!({"type": "line", "line": result_line(&format!("result-{id}"), id, tool, false)}),
    ]
}

fn propose(id: &str, page: &str) -> Vec<Value> {
    vec![
        tool_call(
            id,
            "feed_propose",
            json!({"page": page, "passage": "Harbor Festival opens on 5 March 2027.", "title": "Harbor Festival opens",
            "event": "Harbor Festival", "change": "announced", "event_on": "2027-03-05",
            "summary": "It opens on March 5, 2027.", "reason": "You like concerts."}),
        ),
        json!({"type": "wait", "for": "tool_result"}),
    ]
}

async fn turn(c: &TurnCtx, end: &str, steps: Vec<Vec<Value>>) {
    let mut frames: Vec<Value> = steps.into_iter().flatten().collect();
    frames.push(answer_frame(end, None, "Checked."));
    c.stand_in.next(&frames);
    c.post("Look at the news.").await;
}

fn result(c: &TurnCtx, id: &str) -> Value {
    serde_json::from_str(c.answer(id)["text"].as_str().unwrap()).unwrap()
}

async fn get(c: &TurnCtx, query: &str, from: &str) -> (u16, Value) {
    let url = format!("{}/feed/contributions{query}", api(&c.core));
    exchange(client().get(url).header("x-forwarded-for", from)).await
}

#[tokio::test]
async fn only_a_proposal_from_a_page_of_the_turn_reaches_the_person_s_feed_and_once() {
    let c = TurnCtx::with_server("feed", &[], crate::server::owner_args).await;
    // A line's id names one message of the conversation, so each turn's reads need their own.
    let everything = |turn: &str| {
        let id = |name: &str| format!("{turn}-{name}");
        vec![
            read(&id("page"), "read", "web_page", NEWS, PAGE),
            read(
                &id("mcp"),
                "mcp__pages_web_fetch_exa",
                "web_page",
                "https://example.com/mcp",
                PAGE,
            ),
            read(&id("file"), "read", "file", "notes/news.md", PAGE),
            read(
                &id("post"),
                "world_timeline",
                "tool_result",
                "world_timeline",
                PAGE,
            ),
        ]
    };
    turn(&c, "only-read", everything("first")).await;
    let empty = (200, json!({"contributions": [], "next": null}));
    assert_eq!(get(&c, "", OWNER_ADDRESS).await, empty);

    turn(&c, "unread", vec![propose("unread", NEWS)]).await;
    let mut steps = everything("second");
    steps.extend([
        propose("from-file", "notes/news.md"),
        propose("from-post", "world_timeline"),
        propose("from-mcp", "https://example.com/mcp"),
        propose("from-page", NEWS),
        propose("replayed", NEWS),
    ]);
    turn(&c, "proposed", steps).await;
    let unread = "no page with this address was read in this turn";
    let inside = "only a public web page can be proposed, not a file, a chat, a message, a tool's result or one of LINA's own screens";
    for (refused, why) in [
        ("unread", unread),
        ("from-file", inside),
        ("from-post", inside),
        ("from-mcp", inside),
    ] {
        assert_eq!(result(&c, refused), json!({"error": why}), "{refused}");
    }
    let id = result(&c, "from-page")["contribution"].clone();
    assert_eq!(
        result(&c, "from-page"),
        json!({"contribution": id, "added": true})
    );
    let again = json!({"contribution": id, "added": false});
    assert_eq!(result(&c, "replayed"), again);
    let steps = vec![
        read("reread", "read", "web_page", NEWS, PAGE),
        propose("later", NEWS),
    ];
    turn(&c, "again", steps).await;
    assert_eq!(result(&c, "later"), again);

    let (status, body) = get(&c, "?limit=1", OWNER_ADDRESS).await;
    assert_eq!(status, 200, "{body}");
    let items = body["contributions"].as_array().unwrap();
    assert_eq!((items.len(), &body["next"]), (1, &Value::Null));
    for (field, value) in [
        ("id", id),
        ("agent", json!("alpha")),
        ("holder", json!("owner")),
        ("link", json!(NEWS)),
        ("passage", json!("Harbor Festival opens on 5 March 2027.")),
        ("event_on", json!("2027-03-05")),
        ("published_on", json!("2027-01-10")),
    ] {
        assert_eq!(items[0][field], value, "{field}");
    }

    for (query, from, want) in [
        ("", OTHER_ADDRESS, (403, "not_owner_device")),
        ("?limit=0", OWNER_ADDRESS, (400, "invalid_page")),
        ("?before=x", OWNER_ADDRESS, (400, "invalid_page")),
    ] {
        let (status, body) = get(&c, query, from).await;
        assert_eq!((status, body["error"]["code"].as_str().unwrap()), want);
    }
}

#[tokio::test]
async fn a_page_reached_by_a_redirect_is_proposed_by_the_address_its_result_shows_or_the_one_asked_for()
 {
    let c = TurnCtx::new("feed-redirect").await;
    let (asked, landed) = ("https://example.com/moved", "https://example.com/final");
    let mut page = read("page", "read", "web_page", asked, PAGE);
    page[2] = line_frame(json!({"type": "message", "id": "result-page", "message": {
        "role": "toolResult", "toolCallId": "page", "toolName": "read", "content": [{"type": "text", "text": format!("URL: {landed}")}],
        "details": {"kind": "url", "url": asked, "finalUrl": landed}, "isError": false}}));
    let steps = vec![page, propose("shown", landed), propose("asked", asked)];
    turn(&c, "redirected", steps).await;
    let shown = result(&c, "shown");
    assert_eq!(shown["added"], true, "{shown}");
    assert_eq!(
        result(&c, "asked"),
        json!({"contribution": shown["contribution"], "added": false})
    );
}

/// A proposal by the address asked for keeps the one a redirect led to as well.
#[tokio::test]
async fn a_proposal_whose_redirect_led_to_an_excluded_value_goes_with_it() {
    let c = TurnCtx::new("feed-redirect-excluded").await;
    let (asked, landed) = ("https://example.com/moved", "https://example.com/QZ4471");
    let mut page = read("page", "read", "web_page", asked, PAGE);
    page[2] = line_frame(json!({"type": "message", "id": "result-page", "message": {
        "role": "toolResult", "toolCallId": "page", "toolName": "read", "content": [{"type": "text", "text": format!("URL: {landed}")}],
        "details": {"kind": "url", "url": asked, "finalUrl": landed}, "isError": false}}));
    let exclude = vec![
        tool_call(
            "ex",
            "exclude",
            json!({"action": "exclude", "detail": "studio room number", "values": ["QZ4471"]}),
        ),
        json!({"type": "wait", "for": "tool_result"}),
    ];
    let mut frames: Vec<Value> = [page, propose("asked", asked), exclude].concat();
    frames.push(answer_frame("done", None, "Checked."));
    c.stand_in.next(&frames);
    c.post("Look at the news. My studio room number is QZ4471. Don't keep it.")
        .await;
    assert_eq!(result(&c, "asked")["added"], true);
    assert_eq!(result(&c, "ex")["excluded"], "studio room number");
    let kept: i64 = c
        .scalar("SELECT count(*) FROM memory.feed_contributions", &[])
        .await;
    assert_eq!(kept, 0);
    let left: Vec<String> = c.col(support::HOLDERS, &[&"QZ4471"]).await;
    assert_eq!(left, Vec::<String>::new());
}
