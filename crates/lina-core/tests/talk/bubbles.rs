use std::sync::mpsc;

use super::*;

/// The model's reply, cut where a stream can be cut: inside `[next]` (also the one inside a code fence), across the
/// blank line between two paragraphs, between the two blank-line-separated items of a list, and inside a code fence
/// and its opening and closing lines.
const PIECES: [&str; 11] = [
    "Here is the p",
    "lan.\n[ne",
    "xt]\nTwo parts:\n",
    "\n- milk\n",
    "\n- eggs,\n  two",
    " dozen\n\nRun this:\n\n`",
    "``sh\nmake\n",
    "\nmake test\necho [ne",
    "xt]\n``",
    "`\n\nDone [",
    "next] now.",
];

/// What the person is shown of that reply: a `[next]` outside code and a blank line between blocks end a bubble, a
/// blank line inside a list or a code fence does not, and `[next]` inside a code fence is text.
const BUBBLES: [&str; 7] = [
    "Here is the plan.",
    "Two parts:",
    "- milk\n\n- eggs,\n  two dozen",
    "Run this:",
    "```sh\nmake\n\nmake test\necho [next]\n```",
    "Done",
    "now.",
];

#[tokio::test]
async fn a_reply_streamed_in_awkward_pieces_arrives_as_the_same_bubbles_while_it_streams() {
    let (release, gate) = mpsc::channel();
    let replies = rs! { Reply::Gated(PIECES.map(String::from).to_vec(), gate) };
    let (db, _m, core) = start_alpha("talk_bubbles", replies);
    let mut stream = send(&core, "alpha", "Tell me the plan.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("make test")).await;
    assert!(
        body.contains("event: message.started"),
        "no bubble began while the answer was still streaming: {body}"
    );
    assert!(
        !body.contains("event: run.completed") && !body.contains("event: done"),
        "the turn ended before the model finished: {body}"
    );
    release.send(()).unwrap();
    read(&mut stream, &mut body, None).await;
    let f = frames(&body);
    done(&f);

    let mut shown: Vec<(String, String)> = Vec::new();
    for frame in &f {
        match frame.event.as_str() {
            "message.started" => {
                shown.push((vs(&frame.data["message"], "id").to_owned(), String::new()))
            }
            "assistant.delta" => {
                let at = shown
                    .iter_mut()
                    .find(|(id, _)| *id == vs(&frame.data, "message_id"))
                    .unwrap();
                at.1.push_str(vs(&frame.data, "delta"));
            }
            _ => {}
        }
    }
    let texts: Vec<&str> = shown.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(texts, BUBBLES, "{shown:?}");

    let completed: Vec<(String, String)> = data(&f, "assistant.completed")
        .iter()
        .map(|c| (vs(c, "message_id").to_owned(), vs(c, "content").to_owned()))
        .collect();
    assert_eq!(completed, shown);

    let rows = owner(&db)
        .await
        .query(
            "SELECT uid, content FROM talk.messages WHERE role = 'assistant' ORDER BY message_id",
            &[],
        )
        .await
        .unwrap();
    let rows: Vec<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(rows, shown, "what was shown is what was stored");
}
