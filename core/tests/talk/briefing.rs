use super::*;

const SUMMARISES: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
const EXTRACTS: &str = "never draw a fact from what the agent said";
const SUMMARY: &str = "They planned the week.";
const COMPRESSED: &str = "## Earlier in this conversation";
const FILE: &str = "people/rowan-vale";
const OPENING: &str = "What you know of the person, as it stood when this prompt was last written.";
const WHO: &str = "You are Alpha, a LINA agent.\nYour domain: Keeps the calendar.";
const PERSONA: &str = "Alpha answers warmly.";
const OTHERS: &str = "The other LINA agents, with the id the tools take for each:\n- beta, id beta";

async fn page(own: &Client, slug: &str, agent: &str, path: Option<&str>, text: &str) {
    let (marked, person) = (path.map(|_| "owner"), path.is_none().then_some("owner"));
    let sql = "INSERT INTO memory.pages (slug, agent_id, path, type, title, compiled_truth, content_sha256, person, marked_person, compiled_at) VALUES ($1, $2, $3, 'person', $1, $4, $5, $6, $7, '2026-11-20 12:00+00')";
    own.execute(sql, &[&slug, &agent, &path, &text, &path, &person, &marked])
        .await
        .unwrap();
}

async fn line(own: &Client, slug: &str, at: &str, grade: &str, text: &str) -> i64 {
    let sql = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) SELECT agent_id, slug, $2::text::date, $3, $4 FROM memory.pages WHERE slug = $1 RETURNING line_id";
    own.query_one(sql, &[&slug, &at, &grade, &text])
        .await
        .unwrap()
        .get(0)
}

async fn rule(own: &Client, agent: &str, day: &str, stmt: &str) {
    let sql = "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status) VALUES (gen_random_uuid(), 1, 'conduct', CASE WHEN $1 = '*' THEN 'all' ELSE 'agent' END, $1, $3, 'told', ($2::text || ' 12:00+00')::timestamptz, 'agent:alpha', 'active')";
    own.execute(sql, &[&agent, &day, &stmt]).await.unwrap();
}

fn section<'a>(prompt: &'a str, heading: &str) -> &'a str {
    let from = &prompt[prompt
        .find(&format!("\n\n{heading}\n"))
        .unwrap_or_else(|| panic!("no {heading:?}"))
        + 2..];
    let to = [
        "\n\n## The person\n",
        "\n\n## You and the person\n",
        "\n\nYou are ",
    ]
    .iter()
    .filter_map(|n| from.find(n))
    .min()
    .unwrap();
    &from[..to]
}

fn newest(m: &Magpie) -> String {
    sys(m.requests().last().unwrap()).to_owned()
}

#[tokio::test]
async fn briefing_layout_empty_and_marked_files() {
    // 1. Rules, person section, relationship card, multiple marked files.
    {
        let (db, m, core) = start_agents(
            "talk_briefing",
            &["beta"],
            rs! { says("Hello."), says("Hello.") },
        );
        alpha(&db);
        let own = owner(&db).await;
        rule(&own, "agent:alpha", "2026-11-01", "Put the day first.").await;
        rule(&own, "*", "2026-11-02", "Answer in\n\nshort   sentences.").await;
        rule(&own, "agent:gamma", "2026-11-03", "Speak only of tides.").await;
        let bees = "Rowan Vale keeps bees on the roof.";
        page(&own, FILE, "*", Some("people/rowan-vale.md"), bees).await;
        page(&own, "person:owner", "*", None, "").await;
        let in_file = line(
            &own,
            FILE,
            "2026-11-10",
            "owner",
            "Rowan takes calls early.",
        )
        .await;
        line(
            &own,
            "person:owner",
            "2026-11-18",
            "agent",
            "ROWAN VALE KEEPS BEES",
        )
        .await;
        let reviews = line(
            &own,
            "person:owner",
            "2026-11-21",
            "agent",
            "Rowan reviews on Mondays.",
        )
        .await;
        line(
            &own,
            "person:owner",
            "2026-11-22",
            "external",
            "Rowan owes a stranger money.",
        )
        .await;
        let dentist = line(
            &own,
            "person:owner",
            "2026-11-23",
            "external",
            "Rowan sees a dentist.",
        )
        .await;
        let sql = "WITH yes AS (INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('alpha:yes', 'agent', 'alpha', 'user', 'owner', 'agent', 'yes', 'x', now()) RETURNING message_id) UPDATE memory.lines SET confirmed_by = (SELECT message_id FROM yes) WHERE line_id = $1";
        own.execute(sql, &[&dentist]).await.unwrap();
        let cal = "Rowan likes the calendar first.";
        page(&own, "person:owner@alpha", "alpha", None, cal).await;
        let nick = line(
            &own,
            "person:owner@alpha",
            "2026-11-24",
            "agent",
            "Rowan calls Alpha Al.",
        )
        .await;

        say(&core, "hi").await;
        let rules = "## The person's fixed rules\n- Answer in short sentences. (2026-11-02)\n- Put the day first. (2026-11-01)";
        let person = format!(
            "## The person\nAs of 2026-11-20, page:{FILE}. A newer line below wins over it.\n\n{bees}\n\n\
             - Rowan takes calls early. (2026-11-10, line:{in_file})\n\
             - Rowan reviews on Mondays. (2026-11-21, line:{reviews})\n\
             - Rowan sees a dentist. (2026-11-23, from someone else, line:{dentist})"
        );
        let rel = format!(
            "## You and the person\n{cal}\n\n- Rowan calls Alpha Al. (2026-11-24, line:{nick})"
        );
        let first = &m.requests()[0];
        assert!(
            sys(first)
                == [&base(), OPENING, rules, &person, &rel, WHO, OTHERS, PERSONA].join("\n\n")
                && !sys(first).contains(['{', '}'])
        );
        lacks! { &first.body.to_string(); "owes a stranger" };

        page(
            &own,
            "people/rowan-old",
            "*",
            Some("people/rowan-old.md"),
            "Rowan once rowed for a club.",
        )
        .await;
        post(&core, "beta", "hi").await;
        let second = sys(&m.requests()[1]).to_owned();
        let card = section(&second, "## The person");
        assert!(card.starts_with(&format!("## The person\nMore than one file is marked as the person's own, so none is shown here: page:people/rowan-old, page:{FILE}.\n\n")), "{card:?}");
        has! { card; "Rowan takes calls early." };
        lacks! { &second; "keeps bees on the roof", "rowed for a club", "## You and the person" };
    }
    // 2. Empty briefing matches base+who+others+persona; one line adds opening once.
    {
        let (db, m, core) = start_agents(
            "talk_briefing_empty",
            &["beta"],
            rs! { says("Hello."), says("Hello.") },
        );
        alpha(&db);
        let own = owner(&db).await;
        say(&core, "hi").await;
        assert!(sys(&m.requests()[0]) == [&base(), WHO, OTHERS, PERSONA].join("\n\n"));
        page(&own, "person:owner", "*", None, "").await;
        let id = line(
            &own,
            "person:owner",
            "2026-11-21",
            "agent",
            "Rowan reviews on Mondays.",
        )
        .await;
        post(&core, "beta", "hi").await;
        let second = sys(&m.requests()[1]).to_owned();
        assert!(second.matches(OPENING).count() == 1);
        has! { &second; &format!("\n\n{OPENING}\n\n## The person\n\n- Rowan reviews on Mondays. (2026-11-21, line:{id})\n\nYou are ") };
    }
}

#[tokio::test]
async fn briefing_freezes_within_cache_life_and_updates_on_compression_or_pause() {
    // 1. Briefing changes only at turn 16 compression across 20 turns, failure, restart, timezone change.
    {
        const ADDED: &str = "Rowan keeps Fridays free.";
        let db = alpha_db("talk_briefing_frozen");
        let own = owner(&db).await;
        own.execute("UPDATE world.agents SET context_window = 4000, timezone = 'Etc/GMT+12' WHERE agent_id = 'alpha'", &[]).await.unwrap();
        rule(&own, "*", "2026-11-02", "Answer in short sentences.").await;
        page(&own, "person:owner", "*", None, "").await;
        line(
            &own,
            "person:owner",
            "2026-11-18",
            "agent",
            "Rowan keeps bees.",
        )
        .await;
        let mut turn = 0;
        let m = Magpie::answering(move |req| {
            let asked = sys(req);
            if asked.contains(SUMMARISES) {
                return says(SUMMARY);
            }
            if asked.contains(EXTRACTS) {
                return says(r#"{"conclusions": []}"#);
            }
            turn += 1;
            if turn == 3 {
                return Reply::Status(
                    400,
                    json!({"error": {"message": "upstream down"}}).to_string(),
                );
            }
            let tokens = if turn == 15 { 3_500 } else { 100 };
            Reply::Stream(
                vec![format!("Answer {turn}: {}", "ok".repeat(520))],
                Some(json!({"prompt_tokens": tokens})),
            )
        });
        let mut core = Core::start(&db, &m);
        for t in 1..=20 {
            match t {
                6 => {
                    line(&own, "person:owner", "2026-11-25", "agent", ADDED).await;
                }
                9 => {
                    core.terminate();
                    core = Core::start(&db, &m);
                }
                12 => {
                    own.execute("UPDATE world.agents SET timezone = 'Pacific/Kiritimati' WHERE agent_id = 'alpha'", &[]).await.unwrap();
                }
                _ => {}
            }
            let f = say(
                &core,
                &format!("turn {t}: {}", "and more of the week. ".repeat(5)),
            )
            .await;
            assert!(events(&f).contains(&if t == 3 { "error" } else { "run.completed" }));
        }
        let reqs: Vec<_> = m
            .requests()
            .into_iter()
            .filter(|r| !sys(r).contains(SUMMARISES) && !sys(r).contains(EXTRACTS))
            .collect();
        assert!(reqs.len() == 20);
        let changed = |parts: &[&str]| -> Vec<usize> {
            (1..parts.len())
                .filter(|&i| parts[i] != parts[i - 1])
                .map(|i| i + 1)
                .collect()
        };
        let stored: Vec<_> = reqs.iter().map(sys).collect();
        assert!(
            changed(&stored) == [16]
                && stored[0].contains("Rowan keeps bees.")
                && !stored[14].contains(ADDED)
                && stored[15].contains(ADDED)
        );
        for req in &reqs[15..] {
            has! { &text_of(&req.body["messages"][1]); COMPRESSED, SUMMARY };
        }
        let cals: Vec<String> = reqs
            .iter()
            .map(|r| {
                text_of(arr(&r.body["messages"]).last().unwrap())
                    .split_once("\n\n")
                    .unwrap()
                    .0
                    .to_owned()
            })
            .collect();
        let cal_refs: Vec<_> = cals.iter().map(String::as_str).collect();
        assert!(changed(&cal_refs) == [12]);
        let day = |c: &str| c.split_whitespace().nth(3).unwrap().to_owned();
        assert!(
            day(&cals[11]) > day(&cals[10])
                && m.requests().iter().any(|r| sys(r).contains(EXTRACTS))
        );
    }
    // 2. Half-hour keeps cache on additive facts; >1d pause updates briefing without compression; unchanged briefing writes nothing.
    {
        let (db, m, core) = start_alpha(
            "talk_briefing_half_hour",
            rs! { says("Noted."), says("Noted.") },
        );
        let own = owner(&db).await;
        page(
            &own,
            FILE,
            "*",
            Some("people/rowan-vale.md"),
            "Rowan Vale keeps bees on the roof.",
        )
        .await;
        page(&own, "person:owner", "*", None, "").await;
        say(&core, "hi").await;
        let first = newest(&m);
        line(
            &own,
            "person:owner",
            "2026-11-21",
            "agent",
            "Rowan Vale keeps hens now.",
        )
        .await;
        own.execute("UPDATE talk.turns SET ended_at = ended_at - interval '30 minutes' WHERE agent_id = 'alpha'", &[]).await.unwrap();
        say(&core, "back again").await;
        assert!(newest(&m) == first);
    }
    {
        const HENS: &str = "Rowan Vale keeps hens now.";
        const GOATS: &str = "Rowan Vale keeps goats.";
        const BLK: &str = "## Earlier in this conversation\n\nThey met.";
        let (db, m, core) = start_alpha(
            "talk_briefing_pause",
            (0..4).map(|_| says("Noted.")).collect(),
        );
        let own = owner(&db).await;
        page(
            &own,
            FILE,
            "*",
            Some("people/rowan-vale.md"),
            "Rowan Vale keeps bees on the roof.",
        )
        .await;
        page(&own, "person:owner", "*", None, "").await;
        say(&core, "hi").await;
        has! { &newest(&m); "keeps bees" };
        own.execute(
            "UPDATE talk.conversations SET summary = $1 WHERE agent_id = 'alpha'",
            &[&BLK],
        )
        .await
        .unwrap();
        line(&own, "person:owner", "2026-11-21", "agent", HENS).await;
        say(&core, "still there?").await;
        lacks! { &newest(&m); HENS };
        let age =
            "UPDATE talk.turns SET ended_at = ended_at - interval '1 day' WHERE agent_id = 'alpha'";
        own.execute(age, &[]).await.unwrap();
        say(&core, "back again").await;
        has! { &newest(&m); HENS };
        assert!(
            db_one::<Option<String>>(
                &db,
                "SELECT summary FROM talk.conversations WHERE agent_id = 'alpha'"
            )
            .await
            .as_deref()
                == Some(BLK)
        );
        own.execute(age, &[]).await.unwrap();
        line(&own, "person:owner", "2026-11-22", "agent", GOATS).await;
        say(&core, "and now?").await;
        has! { &newest(&m); GOATS };
        assert!(m.requests().iter().all(|r| !sys(r).contains(SUMMARISES)));
    }
    {
        let (db, m, core) = start_alpha(
            "talk_briefing_pause_same",
            rs! { says("Noted."), says("Noted.") },
        );
        // The person's zone puts the rule and the page on other dates than the agent's; the prompt is written and
        // checked by one of them.
        db.lina_core(&["person", "set", "--timezone", "Pacific/Kiritimati"]);
        let own = owner(&db).await;
        rule(&own, "*", "2026-11-02", "Answer in short sentences.").await;
        page(
            &own,
            FILE,
            "*",
            Some("people/rowan-vale.md"),
            "Rowan Vale keeps bees on the roof.",
        )
        .await;
        say(&core, "hi").await;
        let q = "SELECT xmin::text FROM talk.conversations WHERE agent_id = 'alpha'";
        let before: String = db_one(&db, q).await;
        own.execute(
            "UPDATE talk.turns SET ended_at = ended_at - interval '1 day' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
        say(&core, "back again").await;
        assert!(
            db_one::<String>(&db, q).await == before
                && sys(&m.requests()[1]) == sys(&m.requests()[0])
        );
    }
}

fn session(r: &Request) -> &'static str {
    if r.body["tools"]
        .as_array()
        .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"))
    {
        "goal"
    } else {
        "app"
    }
}

#[tokio::test]
async fn a_goal_session_carries_the_briefing_and_renders_again_when_the_rules_change() {
    let (db, _, _) = start_agents("talk_briefing_goal", &["a", "b"], vec![]);
    let own = owner(&db).await;
    page(
        &own,
        FILE,
        "*",
        Some("people/rowan-vale.md"),
        "Rowan Vale keeps bees on the roof. Honey costs 42000 won. password: orchidDemo",
    )
    .await;
    page(&own, "person:owner", "*", None, "").await;
    page(
        &own,
        "person:owner@a",
        "a",
        None,
        "Rowan asks a about bees.",
    )
    .await;
    let open = |c: &str| {
        call1(
            c,
            "goal_open",
            json!({"title": "Plan the harvest", "purpose": "Honey to sell", "direction": "A date for the honey.", "expected": "A harvest date is picked.", "how": "proceed"}),
        )
    };
    let r = rs! { ("app", open("first")), ("app", says("Opened.")), ("app", open("second")), ("app", says("Opened.")), ("app", says("Ready.")), ("goal", says("Planning.")), ("goal", says("Planning.")), ("goal", says("Planning.")), ("goal", says("Planning.")), ("goal", says("Planning.")) };
    let m = Magpie::keyed(session, r);
    let core = Core::start(&db, &m);
    for a in ["a", "b"] {
        assert!(data(&post(&core, a, "Plan the harvest.").await, "run.completed").len() == 1);
    }
    let chat = sys(&m.requests()[0]).to_owned();
    line(
        &own,
        "person:owner",
        "2026-11-26",
        "agent",
        "Rowan sold ten jars.",
    )
    .await;
    let told = async |agent: &str| -> String {
        let goal: String = q1(
            &db,
            "SELECT goal_id::text FROM goals.goals WHERE agent = $1",
            &[&agent],
        )
        .await;
        let before = m.requests().len();
        let body = client()
            .post(format!("{}/goals/items/{goal}/talk", api(&core)))
            .header("x-lina-token", TOKEN)
            .json(&typed("Where does it stand?"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        has! { &body; "event: run.completed" };
        let req = &m.requests()[before];
        assert!(session(req) == "goal");
        sys(req).to_owned()
    };
    let of_a = told("a").await;
    let goal_chat = chat
        .lines()
        .filter(|line| !line.starts_with("- report-16:") && !line.starts_with("- know-6:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        of_a == format!(
            "{goal_chat}\n\n{}",
            include_str!("../../src/goals/session.md").trim()
        )
    );
    has! { &of_a; "Rowan asks a about bees." };
    has! { &of_a; "Honey costs 42000 won" };
    lacks! { &of_a; "orchidDemo" };
    own.execute("UPDATE talk.conversations SET system_prompt = system_prompt || ' Fresh 82000 won. password=lilacDemo' WHERE agent_id = 'a' AND kind IN ('app', 'goal')", &[]).await.unwrap();
    post(&core, "a", "Any news?").await;
    let app = newest(&m);
    has! { &app; "Fresh 82000 won" };
    lacks! { &app; "lilacDemo", "orchidDemo" };
    let reused = told("a").await;
    has! { &reused; "Fresh 82000 won" };
    lacks! { &reused; "lilacDemo", "orchidDemo" };
    let of_b = told("b").await;
    lacks! { &of_b; "## You and the person", "Rowan asks a about bees." };
    assert!(section(&of_a, "## The person") == section(&of_b, "## The person"));
    // The person's own zone, where noon UTC is the next day, does not date the rules.
    db.lina_core(&["person", "set", "--timezone", "Pacific/Kiritimati"]);
    rule(&own, "*", "2026-11-27", "Name the weather first.").await;
    let again = told("a").await;
    assert!(
        section(&again, "## The person's fixed rules")
            == "## The person's fixed rules\n- Name the weather first. (2026-11-27)"
    );
    has! { section(&again, "## The person"); "Rowan sold ten jars." };
    assert!(
        db_one::<String>(
            &db,
            "SELECT system_prompt FROM talk.conversations WHERE agent_id = 'a' AND kind = 'goal'"
        )
        .await
        .replace(
            "password: orchidDemo",
            &lina_core::permissions::redact::stored("password: orchidDemo")
        ) == again
    );
    // Noon UTC is already the next day where b is.
    own.execute(
        "UPDATE world.agents SET timezone = 'Pacific/Kiritimati' WHERE agent_id = 'b'",
        &[],
    )
    .await
    .unwrap();
    let of_b = told("b").await;
    assert!(
        section(&of_b, "## The person's fixed rules")
            == "## The person's fixed rules\n- Name the weather first. (2026-11-28)"
    );
}
