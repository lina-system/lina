use crate::common::*;
use lina_core::goals::Marked;

const TITLE: &str = "Buy chairs";
const PURPOSE: &str = "A chair to sit on";
const DIRECTION: &str = "Buy one chair.";
const PURPOSE_SENTENCE: &str = "Purpose is why the person wants it, in their terms, kept apart from the direction you write for its session.";
const OPEN_AREA: &str = "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox.";
const SET_AREA: &str = "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox. It sets or changes this open goal's area.";

fn open_with(area: Option<&str>) -> Value {
    let mut args = json!({
        "title": TITLE,
        "purpose": PURPOSE,
        "direction": DIRECTION,
        "expected": DIRECTION,
        "how": "proceed",
    });
    if let Some(area) = area {
        args["area"] = json!(area);
    }
    args
}
async fn done_area(s: &Store, area: &str) {
    let (agent, conv) = (alpha(), goal_conv(s, "alpha").await);
    shared(s, async |tx| {
        let g = goals::goal_open(tx, &agent, conv, area, "do it", Some(area), None).await?;
        assert_eq!(goals::goal_done_by_person(tx, g).await?, Marked::Done);
        Ok(())
    })
    .await;
}
async fn areas(s: &Store) -> Vec<String> {
    shared(s, async |tx| goals::areas(tx).await).await
}
async fn standing(s: &Store, title: &str) -> (Uuid, Option<String>, String) {
    shared(s, async |tx| {
        let sql = "SELECT goal_id, area, state FROM goals.goals WHERE title = $1";
        let r = tx.query_one(sql, &[&title]).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    })
    .await
}
async fn work_events(s: &Store, goal: Uuid) -> i64 {
    let sql =
        "SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'goal' AND id = $1";
    q1(s, sql, &[&goal.to_string()]).await
}
async fn assert_standing(
    s: &Store,
    goal: Uuid,
    exp_a: Option<&str>,
    exp_s: Option<&str>,
    exp_ev: i64,
) {
    let (_, area, state) = standing(s, TITLE).await;
    assert_eq!(area.as_deref(), exp_a);
    if let Some(st) = exp_s {
        assert_eq!(state, st);
    }
    assert_eq!(work_events(s, goal).await, exp_ev);
}
async fn run_talk(
    db: &str,
    pre: &[&str],
    replies: Vec<(&'static str, Reply)>,
    wk: &'static str,
    wn: usize,
) -> (Database, Store, Magpie, Core) {
    let (db, s) = store(db).await;
    for a in pre {
        done_area(&s, a).await;
    }
    let m = keyed(replies);
    let core = driver(&db, &m);
    talk(&core, "Buy a chair.").await;
    wait_asked(&m, wk, wn).await;
    (db, s, m, core)
}
async fn run_set(
    db: &str,
    pre: &[&str],
    init: Option<&str>,
    steps: Vec<(&'static str, Value, Value)>,
    exp: (Option<&str>, &str, &[&str], bool),
) {
    let (exp_area, exp_state, exp_areas, desc) = exp;
    let mut replies = vec![
        ("app", call_id("open", "goal_open", open_with(init))),
        ("app", text("The goal is open.")),
    ];
    for (id, args, _) in &steps {
        replies.push(("goal", call_id(id, "goal_set", args.clone())));
    }
    replies.push(("goal", text("Done.")));
    let (_db, s, m, core) = run_talk(db, pre, replies, "goal", steps.len() + 1).await;
    let turns = asked(&m, "goal");
    if desc {
        let offered = tool(&turns[0], "goal_set");
        let d = &offered["parameters"]["properties"]["area"]["description"];
        assert_eq!(d, SET_AREA);
        assert!(offered["description"].as_str().unwrap().contains(SET_AREA));
    }
    for (i, (id, _, exp)) in steps.iter().enumerate() {
        assert_eq!(tool_result(&turns[i + 1], id), *exp);
    }
    let (id, area, state) = standing(&s, TITLE).await;
    assert_eq!((area.as_deref(), state.as_str()), (exp_area, exp_state));
    let read = item(&core, id).await;
    assert_eq!(
        (&read["title"], &read["goal"]["area"]),
        (&json!(TITLE), &json!(exp_area))
    );
    assert_eq!(areas(&s).await, exp_areas);
}

#[tokio::test]
async fn an_open_goal_can_change_its_area_and_one_that_is_not_open_cannot() {
    let (_db, s) = store("goal_area_change").await;
    let (goal, _, _) = open_goal(&s, "alpha", TITLE, DIRECTION, &[]).await;
    let opened = work_events(&s, goal.0).await;
    let area =
        async |name: &str| shared(&s, async |tx| goals::goal_area(tx, goal, name).await).await;

    assert!(area("album").await);
    assert_eq!(standing(&s, TITLE).await.0, goal.0);
    assert_standing(&s, goal.0, Some("album"), Some("open"), opened + 1).await;
    assert!(!area("album").await);
    assert_standing(&s, goal.0, Some("album"), None, opened + 1).await;
    assert!(area("shelf").await);
    assert_standing(&s, goal.0, Some("shelf"), None, opened + 2).await;
    assert_eq!(
        shared(&s, async |tx| goals::area_repos(tx).await).await,
        ["album", "shelf"]
    );

    assert!(shared(&s, async |tx| goals::goal_stop(tx, goal, "waiting").await).await);
    let after = work_events(&s, goal.0).await;
    assert!(!area("album").await);
    assert_standing(&s, goal.0, Some("shelf"), Some("stopped"), after).await;
}

#[tokio::test]
async fn goal_open_with_an_area_a_goal_already_has_puts_the_goal_there() {
    let open = call_id("open", "goal_open", open_with(Some(" album ")));
    let replies = vec![
        ("app", open),
        ("app", text("The goal is open.")),
        ("goal", text("Nothing to plan yet.")),
    ];
    let (_db, s, m, core) = run_talk("goal_area_open", &["album"], replies, "app", 2).await;
    let app = asked(&m, "app");
    let offered = tool(&app[0], "goal_open");
    let req = offered["parameters"]["required"].as_array().unwrap();
    assert!(req.iter().any(|n| n == "purpose") && req.iter().all(|n| n != "area"));
    let adesc = &offered["parameters"]["properties"]["area"]["description"];
    assert_eq!(adesc, OPEN_AREA);
    let desc = offered["description"].as_str().unwrap();
    assert!(
        desc.contains(PURPOSE_SENTENCE) && desc.contains(OPEN_AREA),
        "{desc}"
    );

    let opened = tool_result(&app[1], "open");
    assert!(opened.get("error").is_none(), "{opened}");
    let (id, area, _) = standing(&s, TITLE).await;
    assert_eq!(area.as_deref(), Some("album"));
    assert_eq!(opened["goal"].as_str(), Some(id.to_string().as_str()));
    assert_eq!(item(&core, id).await["goal"]["area"], "album");
    assert_eq!(areas(&s).await, ["album"]);
}

#[tokio::test]
async fn goal_open_refuses_an_unknown_area_and_none_leaves_the_goal_in_the_inbox() {
    let blank = json!({"title": "Blank area", "purpose": PURPOSE, "direction": DIRECTION, "expected": DIRECTION, "how": "proceed", "area": "   "});
    let replies = vec![
        (
            "app",
            call_id("unknown", "goal_open", open_with(Some("studio"))),
        ),
        ("app", call_id("none", "goal_open", open_with(None))),
        ("app", call_id("blank", "goal_open", blank)),
        ("app", text("Done.")),
        ("goal", text("Nothing to plan yet.")),
        ("goal", text("Nothing to plan yet.")),
    ];
    let (_db, s, m, core) = run_talk("goal_area_inbox", &[], replies, "app", 4).await;
    let app = asked(&m, "app");
    assert_eq!(
        tool_result(&app[1], "unknown")["error"],
        "there is no area yet; leave area out"
    );
    let (none, blank_res) = (tool_result(&app[2], "none"), tool_result(&app[3], "blank"));
    assert_eq!(
        (&none["title"], &blank_res["title"]),
        (&json!(TITLE), &json!("Blank area"))
    );
    assert!(
        none.get("error").is_none() && blank_res.get("error").is_none(),
        "{none} {blank_res}"
    );
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.goals", &[]).await,
        2
    );
    let csql = "SELECT count(*) FROM talk.conversations WHERE kind = 'goal'";
    assert_eq!(sq1::<i64>(&s, "alpha", csql, &[]).await, 2);
    assert!(areas(&s).await.is_empty());
    for title in [TITLE, "Blank area"] {
        let (id, area, state) = standing(&s, title).await;
        assert_eq!((area, state.as_str()), (None, "open"), "{title}");
        assert!(item(&core, id).await["goal"]["area"].is_null());
    }
}

#[tokio::test]
async fn the_refusal_names_the_areas() {
    let (db, s) = store("goal_area_list").await;
    let mut names: Vec<String> = (0..21).map(|n| format!("area-{n:02}")).collect();
    let isql = "INSERT INTO goals.area_repos (area) VALUES ($1)";
    for name in names.iter().rev() {
        exec(&s, isql, &[name]).await;
    }
    let open = call_id("unknown", "goal_open", open_with(Some("studio")));
    let m = keyed(vec![("app", open), ("app", text("Done."))]);
    let core = driver(&db, &m);
    talk(&core, "Buy a chair.").await;
    wait_asked(&m, "app", 2).await;

    names.sort();
    let list = names[..20].join(", ");
    let expected = format!("no area is named 'studio'; the areas are: {list}, and 1 more");
    assert_eq!(
        tool_result(&asked(&m, "app")[1], "unknown")["error"],
        expected
    );
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.goals", &[]).await,
        0
    );
    assert!(areas(&s).await.is_empty());
}

#[tokio::test]
async fn goal_set_sets_an_open_goals_area_and_changes_it() {
    let a = |v: &str| json!({"area": v});
    let steps = vec![
        ("to-album", a(" album "), a("album")),
        ("again", a("album"), a("album")),
        ("to-shelf", a("shelf"), a("shelf")),
    ];
    let ex = &["album", "shelf"];
    run_set(
        "goal_area_set",
        ex,
        None,
        steps,
        (Some("shelf"), "open", ex, true),
    )
    .await;
}

#[tokio::test]
async fn goal_set_refuses_an_unknown_area_and_writes_nothing_else() {
    let err = |e: &str| json!({"error": e});
    let no_st = "no area is named 'studio'; the areas are: album";
    let steps = vec![
        (
            "empty",
            json!({}),
            err("goal_set needs a state, a title, or an area"),
        ),
        (
            "blank",
            json!({"area": "   "}),
            err("goal_set needs an area"),
        ),
        (
            "unknown",
            json!({"area": "studio", "title": "Renamed"}),
            err(no_st),
        ),
    ];
    run_set(
        "goal_area_refuse",
        &["album"],
        None,
        steps,
        (None, "open", &["album"], false),
    )
    .await;
}

#[tokio::test]
async fn goal_set_refuses_a_change_of_area_when_the_goal_is_not_open() {
    let steps = vec![
        (
            "stop",
            json!({"state": "stopped", "why": "waiting"}),
            json!({"goal": "stopped", "pause": {"wanted": "stopped", "observed": "stopped", "done": true, "pending_runs": 0, "untracked_runs": 0}}),
        ),
        (
            "move",
            json!({"area": "shelf", "title": "Renamed"}),
            json!({"error": "the goal is stopped"}),
        ),
        ("same", json!({"area": "album"}), json!({"area": "album"})),
    ];
    let ex = &["album", "shelf"];
    run_set(
        "goal_area_stopped",
        ex,
        Some("album"),
        steps,
        (Some("album"), "stopped", ex, false),
    )
    .await;
}

#[tokio::test]
async fn the_person_names_an_area_and_a_repeat_or_a_refusal_writes_nothing() {
    let (db, s) = store("goal_area_person").await;
    let (goal, _, _) = open_goal(&s, "alpha", TITLE, DIRECTION, &[]).await;
    let core = owner_core(&db, &Magpie::start(Vec::new()), "goal-area-person", false);

    let path = format!("/goals/items/{}/area", goal.0);
    let before = work_events(&s, goal.0).await;
    for b in ["inbox", " inbox ", "brain", " brain "] {
        post_err(&core, &path, json!({"area": b}), 400, "reserved_area").await;
    }
    for b in [
        "../studio",
        "a/b",
        "-studio",
        ".studio",
        "a b",
        "a:b",
        "a?b",
    ] {
        post_err(&core, &path, json!({"area": b}), 400, "invalid_area").await;
    }
    assert_standing(&s, goal.0, None, None, before).await;
    assert!(areas(&s).await.is_empty());

    let post_studio = async |arg: &str, exp_ev: i64| {
        let (st, body) = post_json(&core, &path, Some(&json!({"area": arg})), true).await;
        assert_eq!(st, 200);
        assert_eq!(body["goal"]["area"], "studio");
        assert_eq!(work_events(&s, goal.0).await, exp_ev);
        body
    };
    assert_eq!(post_studio("  studio  ", before + 1).await["kind"], "goal");
    assert_standing(&s, goal.0, Some("studio"), None, before + 1).await;
    assert_eq!(areas(&s).await, ["studio"]);

    let written = work_events(&s, goal.0).await;
    post_studio("studio", written).await;
    for body in [json!({"area": ""}), json!({"area": "   "}), json!({})] {
        post_err(&core, &path, body, 400, "empty_area").await;
    }
    assert_standing(&s, goal.0, Some("studio"), None, written).await;

    assert!(shared(&s, async |tx| goals::goal_stop(tx, goal, "waiting").await).await);
    let held = work_events(&s, goal.0).await;
    post_err(&core, &path, json!({"area": "album"}), 409, "not_open").await;
    assert_standing(&s, goal.0, Some("studio"), None, held).await;
    assert_eq!(areas(&s).await, ["studio"]);
    post_studio("studio", held).await;

    let nt = NewTodo {
        why: "",
        opened_by: OpenedBy::Person,
        ..new_todo(None, "Buy stamps")
    };
    let todo = open_todo(&s, "alpha", nt).await;
    let missing = "00000000-0000-4000-8000-000000000000";
    let paths = [
        format!("/goals/items/{missing}/area"),
        format!("/goals/items/{}/area", todo.0),
        "/goals/items/not-a-uuid/area".into(),
    ];
    for p in paths {
        post_err(&core, &p, json!({"area": "album"}), 404, "unknown_item").await;
    }
    assert_standing(&s, goal.0, Some("studio"), None, held).await;
    assert_eq!(areas(&s).await, ["studio"]);
}
