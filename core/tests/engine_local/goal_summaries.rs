//! A goal wake's digest points to the goal's older turns through the summary tree (lina#1931).

use std::sync::Arc;

use lina_core::goals::{self, GoalId, NewOwnerRequest, ledger};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::store::{AgentId, Store};
use lina_core::talk::{TestServices, Turn, presend, test_engine, test_run_turn};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use super::goal_history::{insert_msg, insert_turn, new_goal_conv};
use super::magpie::{Magpie, Reply};
use super::server::GOAL_DRIVER_ON;
use super::support::{self, Database};
use super::{StandIn, alpha, answer_frame, col, owner_client, scalar, wait_until};

const HEADING: &str = "Earlier in this goal:\n";
const NOW: &str = "now()";

struct Goal {
    stand_in: StandIn,
    database: Database,
    owner: Client,
    store: Store,
    conv: Uuid,
    seqs: Vec<i64>,
}

/// A goal whose conversation has `turns` ended turns: a digest, the person's words and an answer in each.
async fn goal(name: &str, turns: usize) -> Goal {
    let stand_in = StandIn::new("engine-goal-summaries", name);
    stand_in.every(&[
        answer_frame("a1", Some(1_767_225_600_000), "Checked."),
        json!({"type": "usage", "model": "test-model", "input": 10, "output": 2, "cache_read": 0,
            "cache_write": 0, "started_at": 1_767_225_600_000_u64, "duration_ms": 100, "failed": false}),
    ]);
    let database = support::database(&format!("goal_sums_{name}"));
    alpha(&database);
    let owner = owner_client(&database).await;
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let conv = new_goal_conv(&owner, "alpha").await;
    store
        .shared(async |tx| {
            let agent = AgentId::new("alpha");
            goals::goal_open(tx, &agent, conv, "Find vendors", "Five.", None, None).await
        })
        .await
        .unwrap();
    for n in turns_back(turns) {
        let turn = Some(insert_turn(&owner, conv, "complete").await);
        for (part, role, speaker, text, native) in [
            (
                "d",
                "user",
                "gateway",
                "old digest",
                json!({"note": {}, "digest": {}}),
            ),
            ("u", "user", "owner", "[LINA app] now\n\nask", json!({})),
            ("a", "assistant", "agent", "answer", json!({})),
        ] {
            let (uid, text) = (format!("{part}{n}"), format!("{text} {n}"));
            insert_msg(
                &owner, &uid, conv, turn, role, speaker, &text, native, None, None, NOW,
            )
            .await;
        }
    }
    let seqs = col(
        &owner,
        "SELECT seq FROM talk.turns WHERE conversation_id = $1 ORDER BY seq",
        &[&conv],
    )
    .await;
    Goal {
        stand_in,
        database,
        owner,
        store,
        conv,
        seqs,
    }
}

/// Numbers the turns back from the newest, so goals of different length end in the same rows.
fn turns_back(turns: usize) -> impl Iterator<Item = usize> {
    (1..=turns).rev()
}

impl Goal {
    /// Stores a summary as the refiner does, over the turns at `from..=to` of `seqs`.
    async fn summary(&self, depth: i32, from: usize, to: usize, text: &str) -> i64 {
        let (from, to) = (self.seqs[from], self.seqs[to]);
        self.store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let sources = if depth == 0 {
                    "SELECT revision FROM talk.summary_inputs($1, $2, $3) ORDER BY seq, message_id"
                } else {
                    "SELECT summary_id::text || ':' || xmin::text FROM memory.summaries
                     WHERE conversation_id = $1 AND depth = 0 AND from_turn >= $2 AND to_turn <= $3
                     ORDER BY from_turn"
                };
                let sources: Vec<String> = tx
                    .query(sources, &[&self.conv, &from, &to])
                    .await?
                    .iter()
                    .map(|r| r.get(0))
                    .collect();
                tx.execute(
                    "SELECT memory.store_summary($1, $2, $3, $4, $5, $6)",
                    &[&self.conv, &depth, &from, &to, &sources, &text],
                )
                .await?;
                Ok(tx
                    .query_one(
                        "SELECT summary_id FROM memory.summaries
                         WHERE conversation_id = $1 AND depth = $2 AND from_turn = $3",
                        &[&self.conv, &depth, &from],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap()
    }

    async fn forget(&self, uid: &str) {
        let sql = "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE uid = $1";
        assert_eq!(self.owner.execute(sql, &[&uid]).await.unwrap(), 1);
    }

    /// The running app turn in which the person says `words`.
    async fn order(&self, words: &str) -> Uuid {
        let app = Uuid::new_v4();
        let sql = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ($1, 'alpha', 'app', 'sys')";
        self.owner.execute(sql, &[&app]).await.unwrap();
        let turn = insert_turn(&self.owner, app, "running").await;
        insert_msg(
            &self.owner,
            "order",
            app,
            Some(turn),
            "user",
            "owner",
            words,
            json!({}),
            None,
            None,
            NOW,
        )
        .await;
        turn
    }

    /// Wakes the goal through the driver: the turn, its digest as the engine was given it, and the sizes in the ledger.
    async fn wake(&self) -> (Uuid, String, Value) {
        let magpie = Magpie::answering(|_| Reply::Stream(vec!["Noted.".into()], None));
        let _core = self.stand_in.core(&self.database, &magpie, GOAL_DRIVER_ON);
        let newest = self.seqs[self.seqs.len() - 1];
        let (turn, sizes) = wait_until("the goal wake did not complete", async || {
            let sql = "SELECT t.turn_id, c.digest FROM talk.turns t JOIN public.model_calls c USING (turn_id)
                WHERE t.conversation_id = $1 AND t.seq > $2 AND t.state = 'complete' AND c.purpose = 'goal_turn'
                ORDER BY t.seq, c.call_id LIMIT 1";
            let row = self.owner.query_opt(sql, &[&self.conv, &newest]).await;
            row.unwrap().map(|r| (r.get(0), r.get(1)))
        })
        .await;
        let said = self.stand_in.of("say")[0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        (turn, body(&said).to_owned(), sizes)
    }

    /// Records the person's message as a request of the goal, as the intake does.
    async fn request(&self, uid: &str, summary: &str) {
        let row = "SELECT m.message_id, m.turn_id, g.goal_id FROM talk.messages m, goals.goals g
            WHERE m.uid = $1 AND g.conversation_id = $2";
        let row = self
            .owner
            .query_one(row, &[&uid, &self.conv])
            .await
            .unwrap();
        let agent = AgentId::new("alpha");
        self.store
            .shared(async |tx| {
                let request = NewOwnerRequest {
                    request_key: uid,
                    agent: &agent,
                    intake_decision_id: None,
                    conversation_id: Some(self.conv),
                    turn_id: Some(row.get(1)),
                    owner_message_id: Some(row.get(0)),
                    summary,
                    next_action: "answer it",
                };
                let entry = ledger::record_owner_request(tx, request).await?;
                ledger::link_goal(tx, entry.ledger_id, GoalId(row.get(2)), None).await
            })
            .await
            .unwrap();
    }

    /// Queues a wake whose digest carries these summaries, each with the text the digest quotes.
    async fn queue_wake(&self, carried: &[(i64, &str)]) -> Turn {
        let id = insert_turn(&self.owner, self.conv, "queued").await;
        let quoted: String = carried
            .iter()
            .map(|(id, text)| format!("- [sum:{id}] {text}\n"))
            .collect();
        let ids: Vec<i64> = carried.iter().map(|(id, _)| *id).collect();
        let digest = format!(
            "[LINA goal] 2026-12-21 12:00 UTC\n\nGoal: Find vendors\n{quoted}\nWhy you are woken: The person sent a message."
        );
        let native = json!({"note": {}, "digest": {}, "digest_summaries": ids});
        insert_msg(
            &self.owner,
            "waiting",
            self.conv,
            Some(id),
            "user",
            "gateway",
            &digest,
            native,
            None,
            None,
            NOW,
        )
        .await;
        Turn::test_new(
            AgentId::new("alpha"),
            self.conv,
            id,
            "waiting".to_owned(),
            digest.clone(),
            false,
        )
        .test_with_goal_digest(digest)
    }

    /// Runs a queued wake and returns what the engine was given.
    async fn dispatch(&self, turn: Turn) -> String {
        let services = TestServices::new(
            self.store.clone(),
            self.stand_in.home.clone(),
            Arc::new(presend::Disabled),
        );
        let engine = test_engine(self.stand_in.script.clone(), self.stand_in.home.clone());
        let (frames, _heard) = tokio::sync::mpsc::unbounded_channel();
        test_run_turn(&services, &engine, turn, frames, std::future::pending()).await;
        let said = self.stand_in.of("say");
        let said = said.first().expect("the turn never reached the engine");
        said["text"].as_str().unwrap().to_owned()
    }

    /// Waits until this many sessions of the store wait for a lock.
    async fn blocked(&self, sessions: i64) {
        let sql = "SELECT count(*) FROM pg_stat_activity
            WHERE datname = current_database() AND wait_event_type = 'Lock'";
        wait_until("no session waited for the lock", async || {
            (scalar::<i64>(&self.owner, sql, &[]).await == sessions).then_some(())
        })
        .await;
    }

    async fn received(&self, turn: Uuid) -> Vec<i64> {
        let sql = "SELECT summary_id FROM memory.reads WHERE turn_id = $1 AND via = 'summary' ORDER BY summary_id";
        col(&self.owner, sql, &[&turn]).await
    }
}

fn body(said: &str) -> &str {
    let (_, wake) = said.split_once("\n\n").unwrap();
    wake.rsplit_once("\n\nWhy you are woken: ").unwrap().0
}

fn section(digest: &str) -> &str {
    let at = digest
        .find(HEADING)
        .unwrap_or_else(|| panic!("no section in {digest}"));
    let end = digest[at..].find("Limits used:").unwrap();
    &digest[at..at + end]
}

fn items(section: &str) -> Vec<&str> {
    section.lines().filter(|l| l.starts_with("- ")).collect()
}

#[tokio::test]
async fn a_wake_of_40_turns_reaches_every_older_turn_and_its_receipt_names_the_summaries() {
    let g = goal("reach", 40).await;
    g.summary(0, 0, 4, "Leaf under the parent.").await;
    g.summary(0, 5, 9, "Second leaf under the parent.").await;
    let parent = g.summary(1, 0, 9, "Compared oak\nand pine.").await;
    let leaf = g.summary(0, 10, 19, &"Asked for prices. ".repeat(60)).await;
    let withdrawn = g.summary(0, 20, 24, "Named a private address.").await;
    g.forget("u18").await;
    // A summary from before migration 0395, whose inputs still name a digest row.
    let on_digest = g.summary(0, 25, 27, "Retold a digest.").await;
    g.owner
        .execute(
            "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
             SELECT $1, 99, 'alpha', 'owner', 'message', message_id::text, 'old' FROM talk.messages WHERE uid = 'd15'",
            &[&on_digest],
        )
        .await
        .unwrap();
    let last = g.summary(0, 28, 33, "Chose two vendors.").await;

    let (turn, digest, sizes) = g.wake().await;
    let section = section(&digest);
    let items = items(section);
    let [first, second, gap, third, rest] = items[..] else {
        panic!("{section}")
    };
    // Turns 1 to 36 of 40 are older than the newest eight entries.
    assert!(
        first.starts_with(&format!("- [sum:{parent}] "))
            && first.ends_with(": Compared oak and pine.")
    );
    assert!(
        second.starts_with(&format!("- [sum:{leaf}] ")) && second.contains("Asked for prices.")
    );
    assert!(
        gap.contains("Not summarised yet: 8 turns") && gap.ends_with("from msg:u20 to msg:u13")
    );
    assert!(third.starts_with(&format!("- [sum:{last}] ")));
    assert!(
        rest.contains("Not summarised yet: 2 turns") && rest.ends_with("from msg:u6 to msg:u5")
    );
    assert!(section.contains("open on a sum: or msg: reference"));
    for gone in ["private address", "Retold a digest", "under the parent"] {
        assert!(!digest.contains(gone), "{gone} in {digest}");
    }

    assert_eq!(sizes["bytes"], digest.len());
    assert_eq!(
        sizes["earlier"],
        json!({"bytes": section.len(), "whole": 5, "lined": 0, "left_out": 0, "cut": 0})
    );
    assert_eq!(g.received(turn).await, [parent, leaf, last]);
    assert!(withdrawn > leaf);
}

#[tokio::test]
async fn a_wake_over_unsummarised_turns_makes_no_summary_call() {
    let g = goal("no_call", 40).await;
    let (turn, digest, _) = g.wake().await;
    let section = section(&digest);
    let [line] = items(section)[..] else {
        panic!("{section}")
    };
    assert!(
        line.contains("Not summarised yet: 36 turns") && line.ends_with("from msg:u40 to msg:u5")
    );
    assert!(g.received(turn).await.is_empty());
    let calls = "SELECT count(*) FROM public.model_calls WHERE purpose = 'summary'";
    assert_eq!(scalar::<i64>(&g.owner, calls, &[]).await, 0);
}

#[tokio::test]
async fn a_digest_its_other_sections_fill_is_the_one_a_goal_without_older_turns_gets() {
    let mut digests = Vec::new();
    for (name, turns) in [("full_long", 40), ("full_short", 4)] {
        let g = goal(name, turns).await;
        if turns == 40 {
            g.summary(0, 0, 9, "Compared oak and pine.").await;
        }
        // Items this short leave less room than the smallest entry of the section.
        g.owner
            .execute(
                "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, tier)
                 SELECT goal_id, 'alpha', 'Buy ' || n, 'agent', 2
                 FROM goals.goals, generate_series(1, 600) n WHERE conversation_id = $1 ORDER BY n",
                &[&g.conv],
            )
            .await
            .unwrap();
        g.owner
            .execute("UPDATE world.agents SET context_window = 6000", &[])
            .await
            .unwrap();
        let (turn, digest, sizes) = g.wake().await;
        assert!(sizes["window_cut"].as_u64().unwrap() > 0, "{sizes}");
        let left_out = if turns == 40 { 2 } else { 0 };
        assert_eq!(sizes["earlier"]["left_out"], left_out);
        assert_eq!(sizes["earlier"]["bytes"], 0);
        assert!(g.received(turn).await.is_empty());
        digests.push(digest);
    }
    assert_eq!(digests[0], digests[1]);
}

#[tokio::test]
async fn a_summary_withdrawn_while_the_wake_waits_does_not_reach_the_model() {
    let g = goal("withdrawn", 40).await;
    let gone = g.summary(0, 0, 9, "Named a private address.").await;
    let kept = g.summary(0, 10, 19, "Asked for prices.").await;
    let waiting = [(gone, "Named a private address."), (kept, "Asked.")];
    let queued = g.queue_wake(&waiting).await;
    let turn = queued.id;
    g.forget("u40").await;

    let said = g.dispatch(queued).await;
    assert!(!said.contains("private address"), "{said}");
    assert!(said.contains(&format!("- [sum:{kept}] ")), "{said}");
    assert!(said.ends_with("Why you are woken: The person sent a message."));
    assert_eq!(g.received(turn).await, [kept]);

    // Search reads stored digests, so a later withdrawal takes the text out of the one already sent.
    let stored = "SELECT content FROM talk.messages WHERE uid = 'waiting'";
    let before: String = scalar(&g.owner, stored, &[]).await;
    assert!(before.contains("Asked for prices."), "{before}");
    g.forget("u30").await;
    let after: String = scalar(&g.owner, stored, &[]).await;
    assert!(!after.contains("Asked for prices."), "{after}");
    let marked = format!("- [sum:{kept}] This item was forgotten.\n");
    assert!(after.contains(&marked), "{after}");
    assert!(after.contains("- person: ask 1\n"), "{after}");
}

#[tokio::test]
async fn search_finds_a_forgotten_message_in_no_goal_digest() {
    let g = goal("quote_search", 1).await;
    let said = insert_turn(&g.owner, g.conv, "complete").await;
    let words = "The zanzibar crate is in the attic.";
    insert_msg(
        &g.owner,
        "said",
        g.conv,
        Some(said),
        "user",
        "owner",
        &format!("[LINA app] now\n\n{words}"),
        json!({}),
        None,
        None,
        NOW,
    )
    .await;
    g.request("said", words).await;
    let (turn, digest, _) = g.wake().await;
    assert_eq!(digest.matches(words).count(), 2, "{digest}");
    let digest = "SELECT 'msg:' || uid FROM talk.messages WHERE turn_id = $1 AND native ? 'digest'";
    let digest: String = scalar(&g.owner, digest, &[&turn]).await;
    let agent = AgentId::new("alpha");
    let found = async || -> Vec<String> {
        let search = "SELECT ref FROM memory.search(ARRAY['zanzibar'], NULL, NULL, 50)";
        g.store
            .scoped(&agent, async |tx| Ok(tx.query(search, &[]).await?))
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };
    let before = found().await;
    assert!(before.contains(&digest) && before.contains(&"msg:said".to_owned()));

    let order = g.order("Forget msg:said.").await;
    let target = [TargetRef::Message("said".into())];
    forget::run(&g.store, None, &agent, order, &target, Scope::Item)
        .await
        .unwrap();
    assert_eq!(found().await, Vec::<String>::new());
}

#[tokio::test]
async fn a_message_forgotten_while_the_wake_waits_does_not_reach_the_model() {
    let agent = AgentId::new("alpha");
    // The wake starts after the forget, also with a digest from before quotes were named, or while the forget waits.
    for (name, named, crossing) in [
        ("quote_waits", true, false),
        ("quote_unnamed", false, false),
        ("quote_crosses", true, true),
    ] {
        let g = goal(name, 3).await;
        g.request("u2", "ask 2").await;
        let wake = g.store.scoped(&agent, async |tx| {
            goals::test_admit_wake(tx, &agent, g.conv).await
        });
        let digest = wake.await.unwrap();
        assert!(digest.contains("- person: ask 2\n"), "{digest}");
        let row = "SELECT turn_id, uid FROM talk.messages WHERE content = $1";
        let row = g.owner.query_one(row, &[&digest]).await.unwrap();
        let (id, uid): (Uuid, String) = (row.get(0), row.get(1));
        if !named {
            let unnamed = "UPDATE talk.messages SET native = native - 'quoted' - 'digest_summaries' WHERE uid = $1";
            g.owner.execute(unnamed, &[&uid]).await.unwrap();
        }
        let queued = Turn::test_new(
            agent.clone(),
            g.conv,
            id,
            uid.clone(),
            digest.clone(),
            false,
        )
        .test_with_goal_digest(digest);
        let order = g.order("Forget msg:u2.").await;
        let target = [TargetRef::Message("u2".into())];
        let forgetting = forget::run(&g.store, None, &agent, order, &target, Scope::Item);
        let (forgotten, said) = if crossing {
            let events = owner_client(&g.database).await;
            let hold = "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))";
            events.batch_execute(hold).await.unwrap();
            let waking = async {
                g.blocked(1).await;
                g.dispatch(queued).await
            };
            let release = async {
                g.blocked(2).await;
                events.batch_execute("COMMIT").await.unwrap();
            };
            let (forgotten, said, ()) = tokio::join!(forgetting, waking, release);
            (forgotten, said)
        } else {
            (forgetting.await, g.dispatch(queued).await)
        };
        assert_eq!(forgotten.unwrap().forgotten, ["msg:u2"]);
        assert!(!said.contains("ask 2"), "{said}");
        assert!(
            said.contains("- person: This item was forgotten.\n- you: answer 2\n- person: ask 1\n"),
            "{said}"
        );
        let settled = "SELECT native ? 'digest_refreshed' AND NOT native ? 'quote_withdrawn'
            FROM talk.messages WHERE uid = $1";
        assert!(scalar::<bool>(&g.owner, settled, &[&uid]).await);
    }
}

#[tokio::test]
async fn a_wake_starting_during_a_forget_goes_out_without_what_it_withdraws() {
    let g = goal("forget_race", 40).await;
    let gone = g.summary(0, 0, 9, "Named a private address.").await;
    let kept = g.summary(0, 10, 19, "Asked for prices.").await;
    let queued = g
        .queue_wake(&[(gone, "Named a private address."), (kept, "Asked.")])
        .await;
    let turn = queued.id;
    let order = g.order("Forget msg:u40.").await;

    // The forget waits for the events lock, and only then does the wake start.
    let events = owner_client(&g.database).await;
    events
        .batch_execute("BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))")
        .await
        .unwrap();
    let (agent, target) = (AgentId::new("alpha"), [TargetRef::Message("u40".into())]);
    let forgetting = forget::run(&g.store, None, &agent, order, &target, Scope::Item);
    let waking = async {
        g.blocked(1).await;
        g.dispatch(queued).await
    };
    let release = async {
        g.blocked(2).await;
        events.batch_execute("COMMIT").await.unwrap();
    };
    let (forgotten, said, ()) = tokio::join!(forgetting, waking, release);
    assert_eq!(forgotten.unwrap().forgotten, ["msg:u40"]);
    assert!(!said.contains("private address"), "{said}");
    assert!(said.contains(&format!("- [sum:{kept}] ")), "{said}");
    assert_eq!(g.received(turn).await, [kept]);
    let state = "SELECT state FROM talk.turns WHERE turn_id = $1";
    let state: String = scalar(&g.owner, state, &[&turn]).await;
    assert_eq!(state, "complete");
}

#[tokio::test]
async fn a_forget_crossing_a_wake_leaves_no_withdrawn_text_in_the_stored_digest() {
    let (agent, target) = (AgentId::new("alpha"), [TargetRef::Message("u40".into())]);
    // Where the forget is held up when the wake starts: nowhere, before it withdraws the summary, and after.
    let before_it = "LOCK TABLE memory.forgotten IN SHARE MODE";
    let after_it = "SELECT FROM talk.message_parts FOR UPDATE";
    for (n, held_up) in [None, Some(before_it), Some(after_it)]
        .into_iter()
        .enumerate()
    {
        let wake_first = held_up.is_none();
        let g = goal(&format!("forget_wake_{n}"), 40).await;
        g.summary(0, 0, 9, "Named a private address.").await;
        g.summary(0, 10, 19, "Asked for prices.").await;
        let order = g.order("Forget msg:u40.").await;
        let forgetting = forget::run(&g.store, None, &agent, order, &target, Scope::Item);
        let (forgotten, before) = if wake_first {
            // The goal driver holds the events lock and has not read the summaries when the forget starts.
            let held = tokio::sync::Notify::new();
            let waking = g.store.scoped(&agent, async |tx| {
                let lock = "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))";
                tx.execute(lock, &[]).await?;
                held.notify_one();
                g.blocked(1).await;
                goals::test_admit_wake(tx, &agent, g.conv).await
            });
            let forgetting = async {
                held.notified().await;
                forgetting.await
            };
            let (forgotten, woken) = tokio::join!(forgetting, waking);
            (forgotten, woken.unwrap())
        } else {
            let hold = held_up.unwrap();
            let part = "INSERT INTO talk.message_parts (message_id, ordinal, agent_id, kind, content)
                SELECT message_id, 0, 'alpha', 'reply_quote', 'ask 40' FROM talk.messages WHERE uid = 'u40'";
            g.owner.execute(part, &[]).await.unwrap();
            let parts = owner_client(&g.database).await;
            parts
                .batch_execute(&format!("BEGIN; {hold}"))
                .await
                .unwrap();
            let waking = async {
                g.blocked(1).await;
                g.store
                    .scoped(&agent, async |tx| {
                        let woken = goals::test_admit_wake(tx, &agent, g.conv).await?;
                        // What a caller writes next can need the events lock.
                        let lock =
                            "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))";
                        tx.execute(lock, &[]).await?;
                        Ok(woken)
                    })
                    .await
            };
            let release = async {
                g.blocked(2).await;
                parts.batch_execute("COMMIT").await.unwrap();
            };
            let (forgotten, woken, ()) = tokio::join!(forgetting, waking, release);
            (forgotten, woken.unwrap())
        };
        assert_eq!(forgotten.unwrap().forgotten, ["msg:u40"]);
        assert!(before.contains("Asked for prices."), "{before}");
        assert_eq!(before.contains("private address"), wake_first, "{before}");
        let stored = "SELECT content FROM talk.messages m JOIN talk.turns t USING (turn_id)
            WHERE t.conversation_id = $1 AND t.state = 'queued' AND m.native ? 'digest'";
        let stored: String = scalar(&g.owner, stored, &[&g.conv]).await;
        assert!(!stored.contains("private address"), "{stored}");
        assert!(stored.contains("Asked for prices."), "{stored}");
    }
}
