use super::*;
use crate::magpie::Part;
use std::sync::mpsc;

async fn check(db: &Database, stream: &[Frame], expected: &[&str]) {
    done(stream);
    let mut shown = Vec::new();
    for start in data(stream, "message.started") {
        let id = vs(&start["message"], "id");
        let text: String = data(stream, "assistant.delta")
            .iter()
            .filter(|d| d["message_id"] == id)
            .map(|d| vs(d, "delta"))
            .collect();
        shown.push((id.to_owned(), text));
    }
    let stored: Vec<(String, String)> = owner(db)
        .await
        .query("SELECT uid, content FROM talk.messages WHERE role = 'assistant' AND content <> '' ORDER BY message_id", &[])
        .await.unwrap().iter().map(|row| (row.get(0), row.get(1))).collect();
    assert_eq!(stored, shown);
    assert_eq!(
        shown
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>(),
        expected
    );
}

#[tokio::test]
async fn only_the_addressed_update_and_answer_reach_the_person() {
    let read_file = |id: &str, text: &str| {
        Reply::Mixed(
            vec![
                Part::Text(text.into()),
                Part::Call(id.into(), "read".into(), json!({"path":"story.txt"})),
            ],
            None,
        )
    };
    let update = "요청하신 초안은 두 개예요.";
    let quote = "> The deadline is Friday.";
    let version = "Python 3.12에서 테스트가 통과했어요.";
    let domain = "example.org에서 결과를 확인했어요.";
    let answer = "최종본은 세 쪽이에요.";
    let replies = rs! {
        read_file("one", &format!("{update}[next]{quote}")),
        read_file("two", "Let me try a few other words."),
        read_file("three", &format!("다른 단어로 다시 검색해 봐야겠다.[next]{version}[next]{domain}")),
        says(answer)
    };
    let (db, _wd, _m, _core, f) = ask_wd(
        "talk_narration",
        &[("story.txt", "두 번째 초안")],
        replies,
        "초안과 최종본을 찾아줘.",
    )
    .await;
    check(&db, &f, &[update, quote, version, domain, answer]).await;

    let update = "There are two drafts.";
    let correction = "I should have said Friday, not Thursday.";
    let answer = "The final draft is three pages.";
    let (db, _wd, m, _core, f) = ask_wd(
        "talk_source_language",
        &[("story.txt", "두 번째 초안")],
        rs! {
            read_file("one", update),
            read_file("two", correction),
            read_file("three", "I should search again."),
            says(answer)
        },
        "Compare the drafts in @file:story.txt",
    )
    .await;
    assert!(last_said(&m.requests()[0]).contains("> 두 번째 초안"));
    check(&db, &f, &[update, correction, answer]).await;
}

#[tokio::test]
async fn split_markers_lists_and_fences_stream_before_the_model_finishes() {
    let (release, gate) = mpsc::channel();
    let pieces = [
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
    let (db, _m, core) = start_alpha(
        "talk_bubbles",
        rs! { Reply::Gated(pieces.map(String::from).to_vec(), gate) },
    );
    let mut stream = send(&core, "alpha", "Tell me the plan.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("make test")).await;
    assert!(body.contains("event: message.started") && !body.contains("event: done"));
    release.send(()).unwrap();
    read(&mut stream, &mut body, None).await;
    check(
        &db,
        &frames(&body),
        &[
            "Here is the plan.",
            "Two parts:",
            "- milk\n\n- eggs,\n  two dozen",
            "Run this:",
            "```sh\nmake\n\nmake test\necho [next]\n```",
            "Done",
            "now.",
        ],
    )
    .await;
}
