use super::*;
use crate::magpie::Part;

const NARRATION: &str = "Let me try a few other words.";
const ANSWER: &str = "파일에 내용이 있어요.";

#[tokio::test]
async fn narration_in_another_language_before_a_tool_call_reaches_no_one() {
    let first = Reply::Mixed(
        vec![
            Part::Text(NARRATION.into()),
            Part::Call(
                "call_read".into(),
                "read".into(),
                json!({"path": "Cargo.toml"}),
            ),
        ],
        None,
    );
    let (db, _wd, _m, _core, f) = ask_wd(
        "talk_narration",
        &[("Cargo.toml", "the text of the file\n")],
        rs! { first, says(ANSWER) },
        "Cargo.toml 파일을 읽어줘.",
    )
    .await;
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
    let rows = owner(&db)
        .await
        .query("SELECT uid, content FROM talk.messages WHERE role = 'assistant' AND content <> '' ORDER BY message_id", &[])
        .await
        .unwrap();
    let rows: Vec<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown, [(shown[0].0.clone(), ANSWER.to_owned())]);
    assert_eq!(rows, shown, "what was shown is what was stored");
    let anywhere = f
        .iter()
        .any(|frame| frame.data.to_string().contains(NARRATION));
    assert!(!anywhere, "the narration reached the person: {f:?}");
}
