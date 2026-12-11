//! A turn whose tool calls repeat without progress ends (lina#259): the core counts the calls of a turn by tool and
//! arguments. The third identical call runs and its result says so, the fourth is refused, and the second refusal
//! ends the turn.

use super::*;

const MARKER: &str = "the-notes-marker";
const NOTE: &str = "fourth will not run";
const REFUSED: &str = "This call did not run";

fn same(tool: &str, args: &Value, count: usize) -> Vec<Reply> {
    (1..=count)
        .map(|i| call1(&format!("call_{i}"), tool, args.clone()))
        .collect()
}

async fn tool_rows(db: &Database) -> Vec<String> {
    db_col(
        db,
        "SELECT content FROM talk.messages WHERE role = 'tool' ORDER BY message_id",
    )
    .await
}

async fn ended_as_repeated(db: &Database, frames: &[Frame], tool: &str) {
    assert!(turns(db).await == ["failed"], "{:?}", turns(db).await);
    let error = f0(frames, "error");
    assert!(error["cause"] == "repeated", "{error}");
    let row = db_row(db, "SELECT cause, error FROM talk.turns").await;
    let (cause, text): (String, String) = (row.get(0), row.get(1));
    assert!(
        cause == "repeated" && text.contains(tool),
        "{cause}: {text}"
    );
}

#[tokio::test]
async fn the_engines_tool_called_the_same_way_five_times_ends_the_turn() {
    let db = alpha_db("talk_repeat_read");
    fs::write(
        workdir(&db, "talk_repeat_read").join("notes.txt"),
        format!("{MARKER}\n"),
    )
    .unwrap();
    let mut replies = same("read", &json!({"path": "notes.txt"}), 6);
    replies.push(says("Done."));
    let (m, core) = run(&db, replies);
    let frames = say(&core, "Read the notes.").await;
    ended_as_repeated(&db, &frames, "read").await;
    let sent = m.requests();
    assert!(sent.len() == 5, "the model is asked {} times", sent.len());
    let third = result(&m, "call_3");
    let (_, fourth) = &results(&sent[4].body)[3];
    has! { &third; MARKER, NOTE };
    has! { fourth; REFUSED };
    lacks! { fourth; MARKER };
    let rows = tool_rows(&db).await;
    has! { &rows[2]; MARKER, NOTE };
    has! { &rows[3]; REFUSED };
    lacks! { &rows[3]; MARKER };
}

#[tokio::test]
async fn a_host_tool_called_the_same_way_five_times_ends_the_turn() {
    let db = alpha_db("talk_repeat_host");
    let mut replies = same("work_list", &json!({}), 6);
    replies.push(says("Done."));
    let (m, core) = run(&db, replies);
    let frames = say(&core, "What is on the list?").await;
    ended_as_repeated(&db, &frames, "work_list").await;
    let sent = m.requests();
    assert!(sent.len() == 5, "the model is asked {} times", sent.len());
    has! { &results(&sent[3].body)[2].1; NOTE };
    has! { &results(&sent[4].body)[3].1; REFUSED };
    let rows = tool_rows(&db).await;
    has! { &rows[2]; NOTE };
    has! { &rows[3]; REFUSED };
}

#[tokio::test]
async fn calls_that_cycle_through_a_few_tools_end_the_turn_at_the_fifth_round() {
    for (name, files) in [
        ("talk_repeat_two", vec!["a.txt", "b.txt"]),
        ("talk_repeat_three", vec!["a.txt", "b.txt", "c.txt"]),
    ] {
        let db = alpha_db(name);
        let wd = workdir(&db, name);
        for file in &files {
            fs::write(wd.join(file), format!("{MARKER} {file}\n")).unwrap();
        }
        let rounds = 6;
        let mut replies: Vec<Reply> = (0..rounds * files.len())
            .map(|i| {
                call1(
                    &format!("call_{i}"),
                    "read",
                    json!({"path": files[i % files.len()]}),
                )
            })
            .collect();
        replies.push(says("Done."));
        let (m, core) = run(&db, replies);
        let frames = say(&core, "Read the files.").await;
        ended_as_repeated(&db, &frames, "read").await;
        let asked = m.requests().len();
        assert!(asked == 4 * files.len() + 1, "{name}: asked {asked} times");
    }
}

#[tokio::test]
async fn an_unknown_tool_called_the_same_way_again_and_again_ends_the_turn() {
    let db = alpha_db("talk_repeat_unknown");
    let mut replies = same("no_such_tool", &json!({"x": 1}), 8);
    replies.push(says("Done."));
    let (_m, core) = run(&db, replies);
    let frames = say(&core, "Do the thing.").await;
    ended_as_repeated(&db, &frames, "no_such_tool").await;
}
