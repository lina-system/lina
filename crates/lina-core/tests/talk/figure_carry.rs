use super::*;

const NOTE: &str = "Figures from the previous answer that had no verified link";
const REMINDER: &str = "- 777 USD (no link)";

fn sent_text(req: &[Value]) -> String {
    json!(req).to_string()
}

#[tokio::test]
async fn an_unlinked_figure_survives_a_failed_launch_and_a_restart_and_is_sent_once() {
    use std::os::unix::fs::PermissionsExt as _;
    let db = alpha_db("figure_carry_failed_launch");
    let m = Magpie::start(rs! {
        says("The total is 777 USD."),
        says("Noted."),
        says("Fine.")
    });
    let script = crate::safe_retry::engine_wrapper("figure-carry");
    let args = ["--engine", script.to_str().unwrap()];
    let core = Core::start_with_args(&db, &m, &args);
    done(&say(&core, "What is the total?").await);
    let unlinked: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.figure_checks WHERE status = 'unlinked' AND figure = '777 USD'",
    )
    .await;
    assert_eq!(unlinked, 1);

    // The next turn runs setup, then its engine launch fails: no request goes out.
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    say(&core, "Second.").await;
    let states: Vec<String> = db_col(&db, "SELECT state FROM talk.turns ORDER BY seq").await;
    assert_eq!(states, ["complete", "failed"]);
    assert_eq!(m.requests().len(), 1);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    drop(core);
    let core = Core::start_with_args(&db, &m, &args);

    done(&say(&core, "Third.").await);
    let reqs = requests(&m);
    assert_eq!(reqs.len(), 2);
    let first_sent = sent_text(&reqs[1]);
    assert_eq!(
        first_sent.matches(REMINDER).count(),
        1,
        "the first request after the failure carries the figure once: {first_sent}"
    );
    let first_new = text_of(reqs[1].last().unwrap());
    has! { &first_new; "<external-data", NOTE, REMINDER };

    // The request after that adds no new reminder: at most the history repeats what was sent.
    done(&say(&core, "Fourth.").await);
    let reqs = requests(&m);
    assert_eq!(reqs.len(), 3);
    let following = sent_text(&reqs[2]);
    assert!(following.matches(REMINDER).count() <= 1, "{following}");
    let following_new = text_of(reqs[2].last().unwrap());
    lacks! { &following_new; REMINDER, NOTE };
}
