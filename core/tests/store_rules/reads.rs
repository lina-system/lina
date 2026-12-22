use crate::*;
use uuid::Uuid;

const SESSION: &str = "INSERT INTO world.agents(agent_id, model) VALUES ('a', 'test'), ('b', 'test');
    INSERT INTO talk.conversations(conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'a', 'app', 'Sample'),
        ('00000000-0000-0000-0000-0000000000c2', 'a', 'goal', 'Sample');
    INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES
        ('00000000-0000-0000-0000-0000000000d1', 'a', '00000000-0000-0000-0000-0000000000c1', 'complete', 'm', 'medium'),
        ('00000000-0000-0000-0000-0000000000d2', 'a', '00000000-0000-0000-0000-0000000000c2', 'complete', 'm', 'medium');
    INSERT INTO talk.messages(uid, source, agent_id, session_id, role, content, content_sha256, speaker, grade, ts, turn_id)
        VALUES ('sample', 'agent', 'a', 's', 'user', 'Use tables.', 'x', 'owner', 'owner', now(), '00000000-0000-0000-0000-0000000000d1');";

#[tokio::test]
async fn receipts_keep_the_original_passages_until_the_source_is_forgotten() {
    let (db, owner) = open_owner("read_passages").await;
    exec(&owner, SESSION).await;
    let a = agent(&db, "a").await;
    exec(&a, "INSERT INTO memory.sources(agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
        SELECT 'a', turn_id, message_id, 'file', 'fruit', encode(sha256('12 apples, 17 pears'::bytea),'hex'), 19, '12 apples, 17 pears'
        FROM talk.messages WHERE uid='sample';
        SELECT memory.add_span(source_id, 0, 9) FROM memory.sources;
        SELECT memory.add_line(memory.page_of('person:orchard', false), NULL, current_date, 'Apples', '{}', ARRAY[span_id], 'read') FROM memory.spans;
        INSERT INTO memory.reads(turn_id, via, line_id)
            SELECT turn_id, path, line_id FROM memory.sources CROSS JOIN memory.lines CROSS JOIN unnest(ARRAY['search','open','search']) AS route(path)
            ON CONFLICT DO NOTHING;
        SELECT memory.add_span(source_id, 11, 19) FROM memory.sources;
        SELECT memory.add_line(memory.page_of('person:orchard', false), NULL, current_date, 'Apples', '{}', ARRAY[span_id], 'read') FROM memory.spans WHERE start_char=11;
        INSERT INTO memory.reads(turn_id, via, span_id) SELECT turn_id, 'open', span_id FROM memory.sources JOIN memory.spans USING(source_id) WHERE start_char=11;
        INSERT INTO memory.reads(turn_id, via, line_id, line_spans) SELECT turn_id, 'briefing', line_id, line_spans FROM memory.reads WHERE via='search';
        INSERT INTO memory.reads(turn_id, via, skill, skill_version) SELECT turn_id, 'skill', 'count', v FROM memory.sources CROSS JOIN unnest(ARRAY['v1','v2','v1']) v ON CONFLICT DO NOTHING;").await;
    let spans = "SELECT via || ':' || (CASE WHEN line_id IS NULL THEN 'direct' ELSE 'line' END) || ':' || passage
        FROM memory.received_spans('00000000-0000-0000-0000-0000000000d1') ORDER BY 1";
    assert_eq!(
        query_strs(&a, spans).await,
        [
            "briefing:line:12 apples",
            "open:direct:17 pears",
            "open:line:12 apples",
            "search:line:12 apples"
        ]
    );
    assert!(query_strs(&agent(&db, "b").await, spans).await.is_empty());
    exec(
        &owner,
        "BEGIN; UPDATE memory.sources SET body='22 apples, 27 pears';",
    )
    .await;
    assert!(query_strs(&owner, spans).await.is_empty());
    exec(
        &owner,
        "ROLLBACK; BEGIN; UPDATE talk.messages SET forgotten_at=now();",
    )
    .await;
    let remaining = "SELECT coalesce(skill_version, via) FROM memory.reads ORDER BY 1";
    assert_eq!(query_strs(&owner, remaining).await, ["v1", "v2"]);
    exec(&owner, "ROLLBACK").await;
    exec(&a, "DELETE FROM memory.sources").await;
    assert_eq!(query_strs(&a, remaining).await, ["v1", "v2"]);
}

#[tokio::test]
async fn a_goal_collects_only_its_own_turn_and_run_rules_as_delivered() {
    let (db, owner) = open_owner("read_rules").await;
    exec(&owner, SESSION).await;
    exec(&owner, "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction)
        SELECT gen_random_uuid(), 'a', conversation_id, 'Garden', 'Count' FROM talk.conversations WHERE kind='goal';
        INSERT INTO goals.tasks(task_id, goal_id, n, title, done_when, kind, brief, tool)
        SELECT gen_random_uuid(), goal_id, 1, 'Fruit', 'Checked', 'other', 'Count', 'subagent' FROM goals.goals;
        INSERT INTO goals.runs(run_id, task_id, attempt, brief, started_by) SELECT gen_random_uuid(), task_id, 1, 'Count', 'plan' FROM goals.tasks;").await;
    let a = agent(&db, "a").await;
    exec(&a, "SELECT memory.record_standing_rule(gen_random_uuid(),'sample','conduct','all','*',NULL,'Use tables.');
        INSERT INTO memory.reads(turn_id, via, rule_id, rule_version, words)
            SELECT turn_id, 'rule', rule_id, version, 'Use tables.' FROM talk.turns CROSS JOIN memory.standing_rules;
        SELECT memory.record_standing_rule(rule_id,'sample','conduct','all','*',NULL,'Use lists.') FROM memory.standing_rules;
        INSERT INTO memory.reads(run_id, via, rule_id, rule_version, words)
            SELECT run_id, 'rule', rule_id, version, 'Use lists.' FROM goals.runs CROSS JOIN memory.standing_rules WHERE status='active';").await;
    drop(a);
    let rules = "SELECT (CASE WHEN run_id IS NULL THEN 'turn' ELSE 'run' END) || ':' || rule_version || ':' || words
        FROM memory.goal_rule_reads WHERE goal_id=(SELECT goal_id FROM goals.goals) ORDER BY rule_version";
    let a = agent(&db, "a").await;
    assert_eq!(
        query_strs(&a, rules).await,
        ["turn:1:Use tables.", "run:2:Use lists."]
    );
    assert!(query_strs(&agent(&db, "b").await, rules).await.is_empty());
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE memory.reads SET words='changed'";
        "INSERT INTO memory.reads(run_id, via, rule_id, rule_version, words) SELECT run_id, 'rule', rule_id, 1, 'Old' FROM goals.runs CROSS JOIN memory.standing_rules";
    }
    exec(
        &owner,
        "INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ('00000000-0000-0000-0000-0000000000d3', 'a', '00000000-0000-0000-0000-0000000000c1', 'complete', 'm', 'medium')",
    )
    .await;
    exec(
        &a,
        "INSERT INTO memory.reads(turn_id, via, rule_id, rule_version, words)
         SELECT '00000000-0000-0000-0000-0000000000d3', 'rule', rule_id, 1, 'Use tables.'
         FROM memory.standing_rules WHERE version = 1",
    )
    .await;
    assert_eq!(
        query_strs(
            &a,
            "SELECT rule_version::text || ':' || words FROM memory.reads
             WHERE turn_id = '00000000-0000-0000-0000-0000000000d3' AND via = 'rule'"
        )
        .await,
        ["1:Use tables."]
    );
    exec(
        &owner,
        "UPDATE memory.standing_rules SET forgotten_at=now() WHERE version=2",
    )
    .await;
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM memory.reads", &[]).await,
        0
    );
}

#[tokio::test]
async fn inner_notes_belong_only_to_talk_turns_and_leave_when_their_source_is_forgotten() {
    let (db, owner) = open_owner("read_inner").await;
    exec(&owner, SESSION).await;
    exec(&owner, "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction)
        SELECT gen_random_uuid(), 'a', conversation_id, 'Garden', 'Count' FROM talk.conversations WHERE kind='goal';
        INSERT INTO goals.tasks(task_id, goal_id, n, title, done_when, kind, brief, tool)
        SELECT gen_random_uuid(), goal_id, 1, 'Fruit', 'Checked', 'other', 'Count', 'subagent' FROM goals.goals;
        INSERT INTO goals.runs(run_id, task_id, attempt, brief, started_by) SELECT gen_random_uuid(), task_id, 1, 'Count', 'plan' FROM goals.tasks;").await;
    let a = agent(&db, "a").await;
    exec(
        &a,
        "INSERT INTO memory.reads(turn_id, via, inner_id, words, source_message_id)
        SELECT '00000000-0000-0000-0000-0000000000d1', 'inner', 'note-1', 'Keep calm.', message_id
        FROM talk.messages WHERE uid='sample';",
    )
    .await;
    let q = "SELECT inner_id || ':' || words FROM memory.reads WHERE via = 'inner'";
    assert_eq!(query_strs(&a, q).await, ["note-1:Keep calm."]);
    assert!(query_strs(&agent(&db, "b").await, q).await.is_empty());
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.reads(turn_id, via, inner_id, words) VALUES ('00000000-0000-0000-0000-0000000000d2', 'inner', 'goal-note', 'Never in a goal.')";
        "INSERT INTO memory.reads(run_id, via, inner_id, words) SELECT run_id, 'inner', 'run-note', 'Never in a run.' FROM goals.runs";
    }
    refused! { &owner, SqlState::CHECK_VIOLATION =>
        "INSERT INTO memory.reads(agent_id, run_id, via, inner_id, words) SELECT 'a', run_id, 'inner', 'run-note', 'Never in a run.' FROM goals.runs";
    }
    let sample_msg: i64 = owner
        .query_one(
            "SELECT message_id FROM talk.messages WHERE uid='sample'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    exec(
        &owner,
        "UPDATE talk.messages SET forgotten_at=now() WHERE uid='sample'",
    )
    .await;
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.reads WHERE via='inner'",
            &[]
        )
        .await,
        0
    );
    let err = a
        .batch_execute(&format!(
            "INSERT INTO memory.reads(turn_id, via, inner_id, words, source_message_id) \
             VALUES ('00000000-0000-0000-0000-0000000000d1', 'inner', 'note-2', 'Still gone.', {sample_msg})"
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{err}");
}

#[tokio::test]
async fn summary_receipts_dedup_isolate_agents_and_cascade_when_a_source_message_is_forgotten() {
    let (db, owner) = open_owner("read_summaries").await;
    exec(&owner, SESSION).await;
    exec(
        &owner,
        "INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES
            ('00000000-0000-0000-0000-0000000000e1', 'a', '00000000-0000-0000-0000-0000000000c1', 'complete', 'm', 'medium'),
            ('00000000-0000-0000-0000-0000000000e2', 'a', '00000000-0000-0000-0000-0000000000c1', 'complete', 'm', 'medium');
         INSERT INTO talk.messages(uid, source, agent_id, session_id, role, content, content_sha256, speaker, grade, ts, turn_id) VALUES
            ('m2', 'agent', 'a', 's', 'user', 'Second turn message.', 'x2', 'owner', 'owner', now(), '00000000-0000-0000-0000-0000000000e1'),
            ('m3', 'agent', 'a', 's', 'user', 'Third turn message.', 'x3', 'owner', 'owner', now(), '00000000-0000-0000-0000-0000000000e2');
         INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction)
            SELECT gen_random_uuid(), 'a', conversation_id, 'Garden', 'Count' FROM talk.conversations WHERE kind='goal';
         INSERT INTO goals.tasks(task_id, goal_id, n, title, done_when, kind, brief, tool)
            SELECT gen_random_uuid(), goal_id, 1, 'Fruit', 'Checked', 'other', 'Count', 'subagent' FROM goals.goals;
         INSERT INTO goals.runs(run_id, task_id, attempt, brief, started_by)
            SELECT gen_random_uuid(), task_id, 1, 'Count', 'plan' FROM goals.tasks;",
    )
    .await;
    let seqs: Vec<i64> = owner
        .query(
            "SELECT seq FROM talk.turns WHERE conversation_id = '00000000-0000-0000-0000-0000000000c1' ORDER BY seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let [seq1, seq2, seq3] = seqs[..] else {
        panic!("expected three turns, got {seqs:?}");
    };
    exec(
        &owner,
        &format!(
            "INSERT INTO memory.summaries(agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES
                ('a', '00000000-0000-0000-0000-0000000000c1', 0, {seq1}, {seq1}, 'Leaf one.'),
                ('a', '00000000-0000-0000-0000-0000000000c1', 0, {seq2}, {seq2}, 'Leaf two.'),
                ('a', '00000000-0000-0000-0000-0000000000c1', 0, {seq3}, {seq3}, 'Leaf three.');
             INSERT INTO memory.summaries(agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES
                ('a', '00000000-0000-0000-0000-0000000000c1', 1, {seq1}, {seq2}, 'Parent of one and two.');"
        ),
    )
    .await;
    let leaves: Vec<(i64, i64)> = owner
        .query(
            "SELECT from_turn, summary_id FROM memory.summaries WHERE depth = 0 ORDER BY from_turn",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let [(_, s1), (_, s2), (_, s3)] = leaves[..] else {
        panic!("expected three leaf summaries, got {leaves:?}");
    };
    let parent: i64 = owner
        .query_one(
            "SELECT summary_id FROM memory.summaries WHERE depth = 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    let a = agent(&db, "a").await;
    let b = agent(&db, "b").await;
    // Goal-wake fixture: record_summaries leaves one receipt per summary, and retries deduplicate.
    exec(
        &a,
        &format!(
            "INSERT INTO memory.reads(turn_id, via, summary_id)
                SELECT '00000000-0000-0000-0000-0000000000d2', 'summary', id
                FROM unnest(ARRAY[{s1}, {s2}, {s1}, {parent}, {s3}]::bigint[]) AS id
                ON CONFLICT DO NOTHING;
             INSERT INTO memory.reads(run_id, via, summary_id)
                SELECT run_id, 'summary', {s3} FROM goals.runs
                ON CONFLICT DO NOTHING;
             INSERT INTO memory.reads(turn_id, via, skill, skill_version)
                VALUES ('00000000-0000-0000-0000-0000000000d2', 'skill', 'notes', 'v1');"
        ),
    )
    .await;
    let q = "SELECT via || ':' || coalesce(summary_id::text, skill) FROM memory.reads WHERE turn_id = '00000000-0000-0000-0000-0000000000d2' ORDER BY via, summary_id NULLS LAST";
    assert_eq!(
        query_strs(&a, q).await,
        [
            "skill:notes".to_owned(),
            format!("summary:{s1}"),
            format!("summary:{s2}"),
            format!("summary:{s3}"),
            format!("summary:{parent}"),
        ]
    );
    assert!(query_strs(&b, q).await.is_empty());

    // Another agent cannot record a receipt pointing to agent a's summary.
    let other_turn = "INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-0000000000f1', 'b', '00000000-0000-0000-0000-0000000000c9', 'complete', 'm', 'medium')";
    exec(
        &owner,
        "INSERT INTO talk.conversations(conversation_id, agent_id, kind, system_prompt)
         VALUES ('00000000-0000-0000-0000-0000000000c9', 'b', 'app', 'Sample')",
    )
    .await;
    exec(&owner, other_turn).await;
    refused! { &b, SqlState::INSUFFICIENT_PRIVILEGE =>
        &format!("INSERT INTO memory.reads(turn_id, via, summary_id) VALUES ('00000000-0000-0000-0000-0000000000f1', 'summary', {s1})");
    }
    // Check constraints reject summary_id under wrong via and via='summary' without summary_id.
    refused! { &a, SqlState::CHECK_VIOLATION =>
        &format!("INSERT INTO memory.reads(turn_id, via, summary_id) VALUES ('00000000-0000-0000-0000-0000000000d1', 'open', {s1})");
        "INSERT INTO memory.reads(turn_id, via, skill, skill_version) VALUES ('00000000-0000-0000-0000-0000000000d1', 'summary', 'notes', 'v1')";
    }

    // Forgetting turn 1's message withdraws leaf s1 and parent, removing their receipts while keeping s2, s3, and skill.
    exec(
        &owner,
        "UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'sample'",
    )
    .await;
    assert_eq!(
        query_strs(&a, q).await,
        [
            "skill:notes".to_owned(),
            format!("summary:{s2}"),
            format!("summary:{s3}"),
        ]
    );
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.reads WHERE run_id IS NOT NULL AND via = 'summary'",
            &[],
        )
        .await,
        1
    );
}

#[tokio::test]
async fn goal_rules_are_isolated_to_their_goal_end_with_it_and_move_on_handoff() {
    let (db, owner) = open_owner("goal_rule_isolation").await;
    exec(&owner, SESSION).await;
    let g1: Uuid = owner
        .query_one(
            "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction)
             SELECT gen_random_uuid(), 'a', conversation_id, 'Drafts', 'Write'
             FROM talk.conversations WHERE conversation_id='00000000-0000-0000-0000-0000000000c2'
             RETURNING goal_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    exec(
        &owner,
        "INSERT INTO talk.conversations(conversation_id, agent_id, kind, system_prompt)
         VALUES ('00000000-0000-0000-0000-0000000000c3', 'a', 'goal', 'Sample');
         INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ('00000000-0000-0000-0000-0000000000d3', 'a', '00000000-0000-0000-0000-0000000000c3', 'complete', 'm', 'medium');",
    )
    .await;
    let g2: Uuid = owner
        .query_one(
            "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction)
             VALUES (gen_random_uuid(), 'a', '00000000-0000-0000-0000-0000000000c3', 'Other', 'Work')
             RETURNING goal_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let r1: Uuid = owner
        .query_one(
            "WITH t AS (INSERT INTO goals.tasks(task_id, goal_id, n, title, done_when, kind, brief, tool)
             VALUES (gen_random_uuid(), $1, 1, 'T1', 'Done', 'other', 'Draft', 'subagent') RETURNING task_id)
             INSERT INTO goals.runs(run_id, task_id, attempt, brief, started_by)
             SELECT gen_random_uuid(), task_id, 1, 'Draft', 'plan' FROM t RETURNING run_id",
            &[&g1],
        )
        .await
        .unwrap()
        .get(0);
    let r2: Uuid = owner
        .query_one(
            "WITH t AS (INSERT INTO goals.tasks(task_id, goal_id, n, title, done_when, kind, brief, tool)
             VALUES (gen_random_uuid(), $1, 1, 'T2', 'Done', 'other', 'Work', 'subagent') RETURNING task_id)
             INSERT INTO goals.runs(run_id, task_id, attempt, brief, started_by)
             SELECT gen_random_uuid(), task_id, 1, 'Work', 'plan' FROM t RETURNING run_id",
            &[&g2],
        )
        .await
        .unwrap()
        .get(0);
    let g1_place = format!("goal:{g1}");
    let rule_id = Uuid::new_v4();
    let ended_by_person = Uuid::new_v4();
    let a = agent(&db, "a").await;
    let b = agent(&db, "b").await;
    a.query_one(
        "SELECT memory.record_standing_rule($1,'sample','conduct','place','*',$2,'Keep drafts under a page.')",
        &[&rule_id, &g1_place],
    )
    .await
    .unwrap();
    a.query_one(
        "SELECT memory.record_standing_rule($1,'sample','conduct','place','*',$2,'Temporary rule.')",
        &[&ended_by_person, &g1_place],
    )
    .await
    .unwrap();
    a.query_one(
        "SELECT memory.record_standing_rule($1,'sample','conduct','place','*',$2,'Temporary rule.','ended')",
        &[&ended_by_person, &g1_place],
    )
    .await
    .unwrap();
    assert_eq!(
        count_of(
            &a,
            "SELECT count(*) FROM memory.standing_rules WHERE rule_id = $1 AND status = 'active'",
            &[&rule_id],
        )
        .await,
        1
    );
    assert_eq!(
        count_of(
            &b,
            "SELECT count(*) FROM memory.standing_rules WHERE rule_id = $1",
            &[&rule_id],
        )
        .await,
        0
    );

    // Receipts succeed only for g1's turn and run.
    a.execute(
        "INSERT INTO memory.reads(turn_id, via, rule_id, rule_version, words)
         VALUES ('00000000-0000-0000-0000-0000000000d2', 'rule', $1, 1, 'Keep drafts under a page.')",
        &[&rule_id],
    )
    .await
    .unwrap();
    a.execute(
        "INSERT INTO memory.reads(run_id, via, rule_id, rule_version, words)
         VALUES ($1, 'rule', $2, 1, 'Keep drafts under a page.')",
        &[&r1, &rule_id],
    )
    .await
    .unwrap();
    assert_eq!(
        query_strs(
            &a,
            &format!(
                "SELECT (CASE WHEN run_id IS NULL THEN 'turn' ELSE 'run' END) || ':' || words
                 FROM memory.goal_rule_reads WHERE goal_id = '{g1}' ORDER BY 1"
            ),
        )
        .await,
        [
            "run:Keep drafts under a page.",
            "turn:Keep drafts under a page."
        ]
    );
    for bad in [
        format!(
            "INSERT INTO memory.reads(turn_id, via, rule_id, rule_version, words)
             VALUES ('00000000-0000-0000-0000-0000000000d1', 'rule', '{rule_id}', 1, 'Keep drafts under a page.')"
        ),
        format!(
            "INSERT INTO memory.reads(turn_id, via, rule_id, rule_version, words)
             VALUES ('00000000-0000-0000-0000-0000000000d3', 'rule', '{rule_id}', 1, 'Keep drafts under a page.')"
        ),
        format!(
            "INSERT INTO memory.reads(run_id, via, rule_id, rule_version, words)
             VALUES ('{r2}', 'rule', '{rule_id}', 1, 'Keep drafts under a page.')"
        ),
    ] {
        let err = a.batch_execute(&bad).await.unwrap_err();
        assert_eq!(
            err.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{bad}: {err}"
        );
    }

    // Stop pauses the rule; resume restores only the goal-ended rule, never one ended by the person.
    owner
        .execute(
            "UPDATE goals.goals SET state = 'stopped' WHERE goal_id = $1",
            &[&g1],
        )
        .await
        .unwrap();
    assert_eq!(
        query_strs(
            &owner,
            &format!(
                "SELECT status || ':' || ended_with_goal::text FROM memory.standing_rules
                 WHERE rule_id = '{rule_id}' AND version = 1"
            ),
        )
        .await,
        ["ended:true"]
    );
    owner
        .execute(
            "UPDATE goals.goals SET state = 'open' WHERE goal_id = $1",
            &[&g1],
        )
        .await
        .unwrap();
    assert_eq!(
        query_strs(
            &owner,
            &format!(
                "SELECT status || ':' || ended_with_goal::text FROM memory.standing_rules
                 WHERE rule_id = '{rule_id}' AND version = 1"
            ),
        )
        .await,
        ["active:false"]
    );
    assert_eq!(
        query_strs(
            &owner,
            &format!(
                "SELECT status || ':' || ended_with_goal::text FROM memory.standing_rules
                 WHERE rule_id = '{ended_by_person}' AND version = 2"
            ),
        )
        .await,
        ["ended:false"]
    );

    // Handing the goal over moves rule visibility from a to b.
    owner
        .execute(
            "UPDATE goals.goals SET agent = 'b' WHERE goal_id = $1",
            &[&g1],
        )
        .await
        .unwrap();
    assert_eq!(
        count_of(
            &a,
            "SELECT count(*) FROM memory.standing_rules WHERE rule_id = $1",
            &[&rule_id],
        )
        .await,
        0
    );
    assert_eq!(
        count_of(
            &b,
            "SELECT count(*) FROM memory.standing_rules WHERE rule_id = $1 AND status = 'active'",
            &[&rule_id],
        )
        .await,
        1
    );

    // Finishing the goal ends the rule with it.
    owner
        .execute(
            "UPDATE goals.goals SET state = 'done' WHERE goal_id = $1",
            &[&g1],
        )
        .await
        .unwrap();
    assert_eq!(
        query_strs(
            &owner,
            &format!(
                "SELECT status || ':' || ended_with_goal::text FROM memory.standing_rules
                 WHERE rule_id = '{rule_id}' AND version = 1"
            ),
        )
        .await,
        ["ended:true"]
    );
}

#[tokio::test]
async fn goal_rule_creation_lock_serializes_with_goal_closure() {
    let (db, owner) = open_owner("goal_rule_lock").await;
    exec(&owner, SESSION).await;
    let g1: Uuid = owner
        .query_one(
            "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction)
             SELECT gen_random_uuid(), 'a', conversation_id, 'Drafts', 'Write'
             FROM talk.conversations WHERE conversation_id='00000000-0000-0000-0000-0000000000c2'
             RETURNING goal_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let place = format!("goal:{g1}");
    let rule_id = Uuid::new_v4();
    let store = lina_core::store::Store::connect(&db.app_dsn(), 2)
        .await
        .unwrap();
    let closer = connect(&db.owner_dsn()).await;
    let agent_a = lina_core::store::AgentId::new("a");
    let goal_id = lina_core::goals::GoalId(g1);

    // Hold FOR SHARE via the production goal lookup; concurrent closure must wait until commit.
    store
        .scoped(&agent_a, async move |tx| {
            let goal = lina_core::goals::of_goal_for_share(tx, goal_id)
                .await?
                .expect("goal exists");
            assert_eq!(goal.state, "open");
            let err = closer
                .batch_execute(&format!(
                    "BEGIN; SET LOCAL lock_timeout = '150ms'; \
                     UPDATE goals.goals SET state = 'done' WHERE goal_id = '{g1}'; COMMIT;"
                ))
                .await
                .unwrap_err();
            assert_eq!(err.code(), Some(&SqlState::LOCK_NOT_AVAILABLE), "{err}");
            closer.batch_execute("ROLLBACK").await.unwrap();
            tx.query_one(
                "SELECT memory.record_standing_rule($1,'sample','conduct','place','*',$2,'Keep drafts brief.')",
                &[&rule_id, &place],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    // Once the rule transaction commits, closure succeeds and ends the newly inserted rule.
    owner
        .execute(
            "UPDATE goals.goals SET state = 'done' WHERE goal_id = $1",
            &[&g1],
        )
        .await
        .unwrap();
    assert_eq!(
        query_strs(
            &owner,
            &format!(
                "SELECT status || ':' || ended_with_goal::text FROM memory.standing_rules
                 WHERE rule_id = '{rule_id}' AND version = 1"
            ),
        )
        .await,
        ["ended:true"]
    );
}
