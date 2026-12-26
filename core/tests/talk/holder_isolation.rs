use super::*;

const HALF_2048: &str = "(SELECT array_agg((n = 1)::int::real ORDER BY n)::halfvec(2048) FROM generate_series(1, 2048) AS n)";
const VEC_1024: &str = "('[1' || repeat(',0', 1023) || ']')::vector";

struct HolderRefs {
    page_slug: String,
    line_id: i64,
    msg_uid: String,
    summary_id: i64,
    word: String,
}

async fn seed_holder(
    o: &Client,
    holder: &str,
    tag: &str,
    word: &str,
    person: Option<&str>,
) -> HolderRefs {
    let conv_id: uuid::Uuid = o
        .query_one(
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', $1, 'app', 'x') RETURNING conversation_id",
            &[&holder],
        )
        .await
        .unwrap()
        .get(0);
    let msg_uid = format!("alpha:{tag}-msg");
    let msg_id: i64 = o
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, scope, role, speaker, grade, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, 'agent', 'user', 'owner', 'owner', $3, 'x', now())
             RETURNING message_id",
            &[&msg_uid, &holder, &format!("{word} message")],
        )
        .await
        .unwrap()
        .get(0);
    let page_slug = format!("people/{tag}-secret");
    let page_path = format!("people/{tag}-secret.md");
    // Mark as 'owner' so briefing's marked-file query would leak this page if holder RLS failed.
    let page_id: i64 = o
        .query_one(
            "INSERT INTO memory.pages (slug, agent_id, holder, path, person, marked_person, type, title, compiled_truth, content_sha256, compiled_at)
             VALUES ($1, '*', $2, $3, $4, 'owner', 'person', $5, $6, 'x', '2026-11-20 12:00+00')
             RETURNING page_id",
            &[
                &page_slug,
                &holder,
                &page_path,
                &person,
                &format!("{word} page"),
                &format!("{word} compiled"),
            ],
        )
        .await
        .unwrap()
        .get(0);
    let line_id: i64 = o
        .query_one(
            "INSERT INTO memory.lines (agent_id, holder, page_slug, at, grade, text)
             VALUES ('*', $1, $2, current_date, 'owner', $3) RETURNING line_id",
            &[&holder, &page_slug, &format!("{word} line")],
        )
        .await
        .unwrap()
        .get(0);
    o.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id, holder)
         VALUES ($1, $2, '*', $3)",
        &[&line_id, &msg_id, &holder],
    )
    .await
    .unwrap();
    let summary_id: i64 = o
        .query_one(
            "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
             VALUES ('alpha', $1, $2, 0, 1, 1, $3) RETURNING summary_id",
            &[&holder, &conv_id, &format!("{word} summary")],
        )
        .await
        .unwrap()
        .get(0);
    o.execute(
        "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
         VALUES ($1, 0, 'alpha', $2, 'message', $3, $3 || ':1')",
        &[&summary_id, &holder, &msg_id.to_string()],
    )
    .await
    .unwrap();
    let q1024 = format!(
        "INSERT INTO memory.embeddings (kind, item_id, agent_id, holder, model, dim, embedding)
         VALUES ('page', $1, '*', $2, 'm', 1024, {VEC_1024}),
                ('line', $3, '*', $2, 'm', 1024, {VEC_1024}),
                ('msg', $4, 'alpha', $2, 'm', 1024, {VEC_1024}),
                ('sum', $5, 'alpha', $2, 'm', 1024, {VEC_1024})"
    );
    o.execute(&q1024, &[&page_id, &holder, &line_id, &msg_id, &summary_id])
        .await
        .unwrap();
    let q2048 = format!(
        "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, holder, model, embedding)
         VALUES ('page', $1, '*', $2, 'm', {HALF_2048}),
                ('line', $3, '*', $2, 'm', {HALF_2048}),
                ('msg', $4, 'alpha', $2, 'm', {HALF_2048}),
                ('sum', $5, 'alpha', $2, 'm', {HALF_2048})"
    );
    o.execute(&q2048, &[&page_id, &holder, &line_id, &msg_id, &summary_id])
        .await
        .unwrap();
    HolderRefs {
        page_slug,
        line_id,
        msg_uid,
        summary_id,
        word: word.to_owned(),
    }
}

#[tokio::test]
async fn a_person_reads_nothing_of_another_persons_memory_or_of_a_group_they_are_not_in() {
    let db = alpha_db("talk_holder_iso");
    let o = owner(&db).await;

    let other_pid: i64 = o
        .query_one(
            "INSERT INTO memory.people (name, owner) VALUES ('Other Person', false) RETURNING person_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let foreign_gid: i64 = o
        .query_one(
            "INSERT INTO memory.groups (name) VALUES ('Foreign Group') RETURNING group_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let other_holder = format!("roster:{other_pid}");
    let foreign_group = format!("group:{foreign_gid}");

    // Also place the owner in a member group that has its own app conversation for alpha:
    // opening the owner's chat must select only the owner's personal app conversation.
    let owner_pid: i64 = o
        .query_one("SELECT person_id FROM memory.people WHERE owner", &[])
        .await
        .unwrap()
        .get(0);
    let member_gid: i64 = o
        .query_one(
            "INSERT INTO memory.groups (name) VALUES ('Member Group') RETURNING group_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    o.execute(
        "INSERT INTO memory.group_members (group_id, person_id) VALUES ($1, $2)",
        &[&member_gid, &owner_pid],
    )
    .await
    .unwrap();
    let member_group = format!("group:{member_gid}");
    let member_group_conv: uuid::Uuid = o
        .query_one(
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', $1, 'app', 'x') RETURNING conversation_id",
            &[&member_group],
        )
        .await
        .unwrap()
        .get(0);
    // Seed matching singleton briefing pages in both owner and member_group so briefing lookups
    // must pick the active person's pages instead of failing with multiple rows or leaking group text.
    let group_agent_slug = format!("agent:alpha~{member_group}");
    let group_rel_slug = format!("person:owner@alpha~{member_group}");
    o.execute(
        "INSERT INTO memory.pages (slug, agent_id, holder, type, title, compiled_truth)
         VALUES ('agent:alpha', '*', 'owner', 'agent', 'alpha', 'owneralpha compiled'),
                ($1, '*', $2, 'agent', 'alpha', 'groupalpha compiled')",
        &[&group_agent_slug, &member_group],
    )
    .await
    .unwrap();
    o.execute(
        "INSERT INTO memory.pages (slug, agent_id, holder, person, type, title, compiled_truth)
         VALUES ('person:owner@alpha', 'alpha', 'owner', 'owner', 'person', 'owner', 'ownerrel compiled'),
                ($1, 'alpha', $2, 'owner', 'person', 'owner', 'grouprel compiled')",
        &[&group_rel_slug, &member_group],
    )
    .await
    .unwrap();
    o.execute(
        "INSERT INTO memory.pages (slug, agent_id, holder, path, person, marked_person, type, title, compiled_truth, content_sha256, compiled_at)
         VALUES ('people/owner-marked', '*', 'owner', 'people/owner-marked.md', 'owner', 'owner', 'person', 'owner', 'ownermarked compiled', 'x', '2026-11-20 12:00+00'),
                ('people/member-group-marked', '*', $1, 'people/member-group-marked.md', NULL, 'owner', 'person', 'membergroup', 'groupmarked compiled', 'x', '2026-11-20 12:00+00')",
        &[&member_group],
    )
    .await
    .unwrap();

    let second = seed_holder(
        &o,
        &other_holder,
        "second",
        "cobaltsecret",
        Some(&other_holder),
    )
    .await;
    let group = seed_holder(&o, &foreign_group, "group", "onyxsecret", None).await;

    let goal_conv: uuid::Uuid = o
        .query_one(
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', 'owner', 'goal', 'x') RETURNING conversation_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let goal_id: uuid::Uuid = o
        .query_one(
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
             VALUES (gen_random_uuid(), 'alpha', $1, 'amberwork goal', 'ship', 'open') RETURNING goal_id",
            &[&goal_conv],
        )
        .await
        .unwrap()
        .get(0);
    let todo_id: uuid::Uuid = o
        .query_one(
            "INSERT INTO goals.todos (todo_id, keeper, what, opened_by, state)
             VALUES (gen_random_uuid(), 'alpha', 'amberwork todo', 'person', 'open') RETURNING todo_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let decision_id: i64 = o
        .query_one(
            "INSERT INTO goals.decisions (goal_id, agent, sentence, origin)
             VALUES ($1, 'alpha', 'amberwork decision', 'person') RETURNING decision_id",
            &[&goal_id],
        )
        .await
        .unwrap()
        .get(0);

    let mut tool_calls = vec![
        ("s-second", "search", json!({"query": second.word})),
        ("s-group", "search", json!({"query": group.word})),
        ("s-work", "search", json!({"query": "amberwork"})),
        ("o-goal", "open", json!({"ref": format!("goal:{goal_id}")})),
        ("o-todo", "open", json!({"ref": format!("todo:{todo_id}")})),
        (
            "o-decision",
            "open",
            json!({"ref": format!("decision:{decision_id}")}),
        ),
    ];
    let mut denied_ids = Vec::new();
    for (tag, item) in [("second", &second), ("group", &group)] {
        for (kind, reference) in [
            ("page", format!("page:{}", item.page_slug)),
            ("line", format!("line:{}", item.line_id)),
            ("msg", format!("msg:{}", item.msg_uid)),
            ("sum", format!("sum:{}", item.summary_id)),
        ] {
            let id = format!("o-{tag}-{kind}");
            tool_calls.push((
                Box::leak(id.clone().into_boxed_str()),
                "open",
                json!({"ref": reference}),
            ));
            denied_ids.push(id);
        }
    }
    let m = Magpie::start(rs! {
        calls(&tool_calls),
        says("Checked.")
    });
    let core = Core::start(&db, &m);
    say_ok(&core, "Check memories.").await;
    let owner_conv: uuid::Uuid = o
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app' AND holder = 'owner'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_ne!(owner_conv, member_group_conv);

    // Scripted search returns none of the second person's or foreign group's rows.
    for id in ["s-second", "s-group"] {
        let hit_json = parsed(&m, id);
        assert!(
            arr(&hit_json["hits"]).is_empty(),
            "{id} leaked hits: {hit_json}"
        );
    }

    // Owner conversation still sees owner's goal, to-do, and decision via search and open.
    let work_hits = parsed(&m, "s-work");
    let work_refs: Vec<&str> = arr(&work_hits["hits"])
        .iter()
        .map(|h| vs(h, "ref"))
        .collect();
    assert!(work_refs.contains(&format!("goal:{goal_id}").as_str()));
    assert!(work_refs.contains(&format!("todo:{todo_id}").as_str()));
    assert!(work_refs.contains(&format!("decision:{decision_id}").as_str()));
    for id in ["o-goal", "o-todo", "o-decision"] {
        has(&result(&m, id), &["amberwork"]);
    }

    // open on each reference from the second person or foreign group says it is not readable.
    for id in denied_ids {
        has(&result(&m, &id), &["is not readable"]);
    }

    // New conversation's cards hold none of their text and pick only the active person's singleton pages.
    let prompt = sys(&m.requests()[0]).to_owned();
    lacks(
        &prompt,
        &[
            &second.word,
            &group.word,
            "groupalpha compiled",
            "grouprel compiled",
            "groupmarked compiled",
        ],
    );
    has(
        &prompt,
        &[
            "owneralpha compiled",
            "ownerrel compiled",
            "ownermarked compiled",
        ],
    );

    // Direct read of each table as lina_app scoped to alpha returns 0 of their rows.
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let leaked: Vec<(String, i64)> = s
        .scoped(&AgentId::new("alpha"), async |tx| {
            let mut found = Vec::new();
            for table in [
                "memory.pages",
                "memory.lines",
                "memory.line_sources",
                "memory.summaries",
                "memory.summary_inputs",
                "memory.embeddings",
                "memory.embeddings_2048",
                "talk.messages",
                "talk.conversations",
            ] {
                let n: i64 = tx
                    .query_one(
                        &format!("SELECT count(*) FROM {table} WHERE holder IN ($1, $2)"),
                        &[&other_holder, &foreign_group],
                    )
                    .await?
                    .get(0);
                found.push((table.to_owned(), n));
            }
            Ok(found)
        })
        .await
        .unwrap();
    assert!(
        leaked.iter().all(|(_, n)| *n == 0),
        "direct read leaked rows: {leaked:?}"
    );
}
