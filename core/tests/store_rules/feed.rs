//! Feed contributions (migration 0380, lina#814): one row for each contributing agent and announcement, citing a public
//! page the agent read in that turn and a passage that supports it. A replay has one effect, each agent's row is taken
//! back on its own, and the owner's list of every agent's rows widens no agent's access.

use chrono::NaiveDate;
use lina_core::memory::feed::{self, Change, Contributed, Error, Listed, Proposal};
use lina_core::store::{AgentId, Store, StoreError};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const NEWS: &str = "https://example.com/news";
const PAGE: &str = "# Harbor Hall 2027\n\
    Harbor Festival opens on 5 March 2027 at 19:00. Tickets cost 55,000 won. See https://example.com/harbor for seats.\n\
    The \u{201c}Winter Gala\u{201d} of 20 February is cancelled, and refunds follow within 14 days.\n";
const OPENING: &str = "Harbor Festival opens on 5 March 2027 at 19:00. Tickets cost 55,000 won.";
const CANCELLED: &str = "The \u{201c}Winter Gala\u{201d} of 20 February is cancelled, and refunds follow within 14 days.";

fn day(y: i32, m: u32, d: u32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(y, m, d)
}

fn festival() -> Proposal<'static> {
    Proposal {
        passage: OPENING,
        link: Some("https://example.com/harbor"),
        title: "Harbor Festival, 3월 5일 개막",
        event: "Harbor Festival",
        change: Change::Announced,
        event_on: day(2027, 3, 5),
        summary: "2027년 3월 5일 19:00에 열리고 표는 55000원입니다.",
        reason: "You asked about concerts near the harbor.",
    }
}

fn gala() -> Proposal<'static> {
    Proposal {
        passage: CANCELLED,
        link: None,
        title: "\"Winter Gala\" cancelled",
        event: "Winter Gala",
        change: Change::Cancelled,
        event_on: day(2027, 2, 20),
        summary: "The gala of February 20 is off. Refunds come within 14 days.",
        reason: "You hold tickets.",
    }
}

struct World {
    o: Client,
    store: Store,
    db: support::Database,
}

struct Read<'a> {
    agent: &'a str,
    holder: &'a str,
    turn: Uuid,
    tool: &'a str,
    kind: &'a str,
    origin: &'a str,
    /// None keeps the page by reference.
    body: Option<&'a str>,
    published: Option<&'a str>,
}

impl World {
    async fn new(name: &str) -> Self {
        let (db, o) = open_owner(name).await;
        exec(&o, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model')").await;
        let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
        Self { o, store, db }
    }

    async fn turn(&self, agent: &str, holder: &str) -> Uuid {
        run(&self.o, "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
            SELECT gen_random_uuid(), $1, $2, 'app', 'x' WHERE NOT EXISTS (
                SELECT FROM talk.conversations WHERE agent_id = $1 AND holder = $2 AND kind = 'app')", &[&agent, &holder]).await;
        one(&self.o, "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
            SELECT gen_random_uuid(), $1, conversation_id, 'complete', 'm', 'medium' FROM talk.conversations
            WHERE agent_id = $1 AND holder = $2 AND kind = 'app' RETURNING turn_id", &[&agent, &holder]).await
    }

    async fn keep(&self, read: Read<'_>) -> i64 {
        let message: i64 = one(&self.o, "INSERT INTO talk.messages (uid, source, agent_id, holder, role, content, content_sha256, turn_id, tool_name)
            VALUES ('agent:' || gen_random_uuid(), 'agent', $1, $2, 'tool', 'result', 'x', $3, $4) RETURNING message_id",
            &[&read.agent, &read.holder, &read.turn, &read.tool]).await;
        let text = read.body.unwrap_or("huge");
        let sha = base16ct::lower::encode_string(&Sha256::digest(text.as_bytes()));
        let bytes = read.body.map_or(8 * 1024 * 1024 + 1, |b| b.len() as i64);
        one(&self.o, "INSERT INTO memory.sources (agent_id, holder, turn_id, message_id, kind, origin, sha256, bytes, body, published_on)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::date) RETURNING source_id",
            &[&read.agent, &read.holder, &read.turn, &message, &read.kind, &read.origin, &sha, &bytes, &read.body, &read.published]).await
    }

    /// The agent reads the news page in a new turn of its conversation with the owner.
    async fn news(&self, agent: &str) -> (Uuid, i64) {
        let turn = self.turn(agent, "owner").await;
        let read = Read {
            agent,
            holder: "owner",
            turn,
            tool: "read",
            kind: "web_page",
            origin: NEWS,
            body: Some(PAGE),
            published: Some("2027-01-10"),
        };
        (turn, self.keep(read).await)
    }

    async fn propose_for(
        &self,
        agent: &str,
        holder: &str,
        turn: Uuid,
        source: i64,
        p: &Proposal<'_>,
    ) -> Result<Contributed, Error> {
        self.store
            .scoped_attempt(&AgentId::new(agent), async |tx| {
                tx.execute("SELECT set_config('lina.holder', $1, true)", &[&holder])
                    .await?;
                match feed::contribute(tx, turn, source, p).await {
                    Err(Error::Store(error)) => Err(error),
                    answer => Ok(answer),
                }
            })
            .await
            .unwrap()
    }

    async fn propose(
        &self,
        agent: &str,
        turn: Uuid,
        source: i64,
        p: &Proposal<'_>,
    ) -> Result<Contributed, Error> {
        self.propose_for(agent, "owner", turn, source, p).await
    }

    async fn added(&self, agent: &str, turn: Uuid, source: i64, p: &Proposal<'_>) -> i64 {
        match self.propose(agent, turn, source, p).await {
            Ok(Contributed::Added(id)) => id,
            other => panic!("{other:?}"),
        }
    }

    async fn listed(&self, holder: &str, before: Option<i64>, limit: u16) -> Listed {
        self.store
            .shared(async |tx| {
                tx.execute("SELECT set_config('lina.holder', $1, true)", &[&holder])
                    .await?;
                feed::owner_contributions(tx, before, limit).await
            })
            .await
            .unwrap()
    }

    async fn ids(&self, holder: &str) -> Vec<i64> {
        self.listed(holder, None, 200)
            .await
            .contributions
            .iter()
            .map(|c| c.id)
            .collect()
    }

    async fn withdraw(&self, agent: Option<&str>, id: i64) -> bool {
        match agent {
            Some(agent) => {
                self.store
                    .scoped(&AgentId::new(agent), async |tx| {
                        feed::withdraw(tx, id).await
                    })
                    .await
            }
            None => {
                self.store
                    .shared(async |tx| feed::withdraw(tx, id).await)
                    .await
            }
        }
        .unwrap()
    }

    async fn rows(&self) -> i64 {
        count_of(
            &self.o,
            "SELECT count(*) FROM memory.feed_contributions",
            &[],
        )
        .await
    }
}

#[tokio::test]
async fn two_announcements_of_one_page_keep_their_own_passage_event_and_times() {
    let w = World::new("feed_two").await;
    let (turn, source) = w.news("alpha").await;
    let first = w.added("alpha", turn, source, &festival()).await;
    let second = w.added("alpha", turn, source, &gala()).await;
    let undated = Read {
        agent: "alpha",
        holder: "owner",
        turn,
        tool: "read",
        kind: "web_page",
        origin: "https://example.com/undated",
        body: Some(PAGE),
        published: None,
    };
    let undated = w.keep(undated).await;
    let third = w.added("alpha", turn, undated, &gala()).await;

    let all = w.listed("owner", None, 200).await;
    assert_eq!(all.next, None);
    let [c, b, a] = &all.contributions[..] else {
        panic!("{all:?}")
    };
    check! {
        [a.id, b.id, c.id] => [first, second, third];
        [&a.agent, &a.holder] => ["alpha", "owner"];
        (a.turn_id, a.source_id, b.source_id) => (turn, source, source);
        [&a.passage, &b.passage] => [OPENING, CANCELLED];
        [&a.link, &b.link] => ["https://example.com/harbor", NEWS];
        [&a.event, &a.change, &b.event, &b.change] => ["Harbor Festival", "announced", "Winter Gala", "cancelled"];
        (a.event_on.as_deref(), a.published_on.as_deref()) => (Some("2027-03-05"), Some("2027-01-10"));
        (c.event_on.as_deref(), c.published_on.as_deref()) => (Some("2027-02-20"), None);
        count_of(&w.o, "SELECT count(*) FROM memory.feed_contributions JOIN memory.sources USING (source_id, turn_id, read_at)", &[]).await => 3;
    }
    let page = w.listed("owner", None, 2).await;
    assert_eq!((page.contributions.len(), page.next), (2, Some(second)));
    let rest = w.listed("owner", page.next, 2).await;
    assert_eq!(
        (
            rest.contributions[0].id,
            rest.contributions.len(),
            rest.next
        ),
        (first, 1, None)
    );
}

#[tokio::test]
async fn a_citation_the_store_cannot_check_is_refused_and_writes_nothing() {
    let w = World::new("feed_citation").await;
    let (turn, source) = w.news("alpha").await;
    let (_, others) = w.news("beta").await;
    let (_, earlier) = w.news("alpha").await;
    let kept = async |tool, kind, origin, body| {
        w.keep(Read {
            agent: "alpha",
            holder: "owner",
            turn,
            tool,
            kind,
            origin,
            body,
            published: None,
        })
        .await
    };
    for unread in [i64::MAX, others, earlier] {
        assert!(
            matches!(
                w.propose("alpha", turn, unread, &festival()).await,
                Err(Error::UnknownSource)
            ),
            "{unread}"
        );
    }
    for (tool, kind, origin) in [
        ("world_timeline", "tool_result", "world_timeline"),
        ("mcp__site_news", "tool_result", "https://example.com/tool"),
        ("read", "file", "notes/news.md"),
        ("read", "pasted_text", "chat"),
        ("read", "channel_message", "room"),
        (
            "mcp__pages_web_fetch_exa",
            "web_page",
            "https://example.com/mcp",
        ),
        (
            "read",
            "web_page",
            "http://localhost:8080/api/lina/world/posts",
        ),
        ("read", "web_page", "http://127.0.0.1/news"),
        ("read", "web_page", "http://[::1]/news"),
        ("read", "web_page", "https://lina.tail1234.ts.net/app/"),
        ("read", "web_page", "https://reader:pw@example.com/news"),
        (
            "read",
            "web_page",
            "https://example.com/a https://example.com/b",
        ),
    ] {
        let id = kept(tool, kind, origin, Some(PAGE)).await;
        assert!(
            matches!(
                w.propose("alpha", turn, id, &festival()).await,
                Err(Error::NotOutside)
            ),
            "{kind} {origin}"
        );
    }
    let huge = kept("read", "web_page", "https://example.com/huge", None).await;
    assert!(matches!(
        w.propose("alpha", turn, huge, &festival()).await,
        Err(Error::NotHeld)
    ));
    let absent = Proposal {
        passage: "Harbor Festival opens on 6 March 2027.",
        ..festival()
    };
    assert!(matches!(
        w.propose("alpha", turn, source, &absent).await,
        Err(Error::PassageMissing)
    ));

    let gone = kept("read", "web_page", "https://example.com/gone", Some(PAGE)).await;
    run(&w.o, "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = (SELECT message_id FROM memory.sources WHERE source_id = $1)", &[&gone]).await;
    assert!(matches!(
        w.propose("alpha", turn, gone, &festival()).await,
        Err(Error::SourceGone)
    ));
    let changed = kept(
        "read",
        "web_page",
        "https://example.com/changed",
        Some(PAGE),
    )
    .await;
    run(
        &w.o,
        "UPDATE memory.sources SET body = body || 'x' WHERE source_id = $1",
        &[&changed],
    )
    .await;
    assert!(matches!(
        w.propose("alpha", turn, changed, &festival()).await,
        Err(Error::SourceChanged)
    ));

    check! { w.rows().await => 0; count_of(&w.o, "SELECT count(*) FROM memory.spans", &[]).await => 0; }
}

#[tokio::test]
async fn a_page_an_mcp_tool_answered_counts_only_once_the_web_reader_reads_the_same_page() {
    let w = World::new("feed_mcp").await;
    let turn = w.turn("alpha", "owner").await;
    let answer = Read {
        agent: "alpha",
        holder: "owner",
        turn,
        tool: "mcp__pages_web_fetch_exa",
        kind: "web_page",
        origin: NEWS,
        body: Some(PAGE),
        published: None,
    };
    let source = w.keep(answer).await;
    assert!(matches!(
        w.propose("alpha", turn, source, &festival()).await,
        Err(Error::NotOutside)
    ));
    run(&w.o, "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id, tool_name, native)
        VALUES ('agent:reread', 'agent', 'alpha', 'tool', 'result', 'x', $1, 'read', jsonb_build_object('repeated_sources', jsonb_build_array($2::bigint)))", &[&turn, &source]).await;
    w.added("alpha", turn, source, &festival()).await;
}

#[tokio::test]
async fn a_claim_the_passage_does_not_support_is_refused_with_what_is_missing() {
    let w = World::new("feed_support").await;
    let (turn, source) = w.news("alpha").await;
    for (summary, missing) in [
        ("Tickets cost 50,000 won.", "50000"),
        ("Refunds follow within 14 days.", "14"),
        ("It opens on 3 May 2027.", "5-3, month 5"),
        ("It opens in April 2027.", "month 4"),
        ("It opens at 9:00.", "9:00"),
        ("It is held with the “Winter Gala”.", "winter gala"),
        ("It is held in 'Pier Nine'.", "pier nine"),
    ] {
        let refused = w
            .propose(
                "alpha",
                turn,
                source,
                &Proposal {
                    summary,
                    ..festival()
                },
            )
            .await;
        assert!(
            matches!(&refused, Err(Error::UnsupportedText(what)) if what == missing),
            "{summary}: {refused:?}"
        );
    }
    let title = Proposal {
        title: "3 stages at the harbor",
        ..festival()
    };
    assert!(matches!(
        w.propose("alpha", turn, source, &title).await,
        Err(Error::UnsupportedText(_))
    ));
    for event in ["River Festival", "Harbor Parade"] {
        assert!(
            matches!(
                w.propose(
                    "alpha",
                    turn,
                    source,
                    &Proposal {
                        event,
                        ..festival()
                    }
                )
                .await,
                Err(Error::UnsupportedEvent)
            ),
            "{event}"
        );
    }
    for event_on in [day(2027, 3, 6), day(2027, 5, 3), day(2028, 3, 5)] {
        assert!(
            matches!(
                w.propose(
                    "alpha",
                    turn,
                    source,
                    &Proposal {
                        event_on,
                        ..festival()
                    }
                )
                .await,
                Err(Error::UnsupportedEventDate)
            ),
            "{event_on:?}"
        );
    }
    for link in [
        "https://example.com/other",
        "https://example.com/har",
        "http://localhost/harbor",
    ] {
        assert!(
            matches!(
                w.propose(
                    "alpha",
                    turn,
                    source,
                    &Proposal {
                        link: Some(link),
                        ..festival()
                    }
                )
                .await,
                Err(Error::UnsupportedLink)
            ),
            "{link}"
        );
    }
    let secret = Proposal {
        reason: "password=hunter2hunter2",
        ..festival()
    };
    assert!(matches!(
        w.propose("alpha", turn, source, &secret).await,
        Err(Error::Secret)
    ));
    let empty = Proposal {
        reason: " ",
        ..festival()
    };
    assert!(matches!(
        w.propose("alpha", turn, source, &empty).await,
        Err(Error::Invalid)
    ));
    assert_eq!(w.rows().await, 0);
}

#[tokio::test]
async fn a_replay_has_one_effect_and_each_agent_s_contribution_is_taken_back_on_its_own() {
    let w = World::new("feed_replay").await;
    let (turn, source) = w.news("alpha").await;
    let first = w.added("alpha", turn, source, &festival()).await;
    let reworded = Proposal {
        summary: "It opens on March 5th.",
        ..festival()
    };
    assert_eq!(
        w.propose("alpha", turn, source, &reworded).await.unwrap(),
        Contributed::Repeated(first)
    );
    let relabelled = Proposal {
        change: Change::Changed,
        ..festival()
    };
    assert_eq!(
        w.propose("alpha", turn, source, &relabelled).await.unwrap(),
        Contributed::Repeated(first)
    );
    let (later, again) = w.news("alpha").await;
    assert_eq!(
        w.propose("alpha", later, again, &festival()).await.unwrap(),
        Contributed::Repeated(first)
    );
    let (b_turn, b_source) = w.news("beta").await;
    let second = w.added("beta", b_turn, b_source, &festival()).await;
    assert_eq!(w.ids("owner").await, [second, first]);
    assert_eq!(
        w.listed("owner", None, 200).await.contributions[1].source_id,
        source
    );

    check! {
        w.withdraw(Some("beta"), first).await => false;
        w.withdraw(Some("alpha"), first).await => true;
        w.withdraw(Some("alpha"), first).await => false;
        w.ids("owner").await => [second];
    }
    assert!(matches!(
        w.propose("alpha", later, again, &festival()).await,
        Err(Error::Withdrawn)
    ));
    check! { w.withdraw(None, second).await => true; w.ids("owner").await => Vec::<i64>::new(); }
    assert!(matches!(
        w.propose("beta", b_turn, b_source, &festival()).await,
        Err(Error::Withdrawn)
    ));
    let by = q1::<String>(
        &w.o,
        "SELECT withdrawn_by FROM memory.feed_contributions ORDER BY contribution_id",
        &[],
    )
    .await;
    assert_eq!(by, ["agent", "person"]);
}

#[tokio::test]
async fn forgetting_the_source_or_the_passage_removes_only_the_contributions_that_rest_on_it() {
    let w = World::new("feed_forget").await;
    let (turn, source) = w.news("alpha").await;
    let first = w.added("alpha", turn, source, &festival()).await;
    let second = w.added("alpha", turn, source, &gala()).await;
    let (b_turn, b_source) = w.news("beta").await;
    let kept = w.added("beta", b_turn, b_source, &festival()).await;
    run(&w.o, "DELETE FROM memory.spans WHERE span_id = (SELECT span_id FROM memory.feed_contributions WHERE contribution_id = $1)", &[&first]).await;
    assert_eq!(w.ids("owner").await, [kept, second]);
    let a = agent(&w.db, "alpha").await;
    run(
        &a,
        "DELETE FROM memory.sources WHERE source_id = $1",
        &[&source],
    )
    .await;
    check! { w.ids("owner").await => [kept]; w.rows().await => 1; }
}

#[tokio::test]
async fn another_person_a_nonmember_and_another_agent_read_nothing_and_the_app_role_writes_nothing()
{
    let w = World::new("feed_access").await;
    let (turn, source) = w.news("alpha").await;
    let mine = w.added("alpha", turn, source, &festival()).await;
    let person: i64 = one(&w.o, "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id", &[]).await;
    let second = format!("roster:{person}");
    let their_turn = w.turn("alpha", &second).await;
    let theirs = Read {
        agent: "alpha",
        holder: &second,
        turn: their_turn,
        tool: "read",
        kind: "web_page",
        origin: NEWS,
        body: Some(PAGE),
        published: None,
    };
    let their_source = w.keep(theirs).await;
    for (holder, turn, source) in [
        ("owner", their_turn, their_source),
        (second.as_str(), turn, source),
    ] {
        assert!(
            matches!(
                w.propose_for("alpha", holder, turn, source, &gala()).await,
                Err(Error::UnknownSource)
            ),
            "{holder}"
        );
    }
    let Ok(Contributed::Added(their_item)) = w
        .propose_for("alpha", &second, their_turn, their_source, &festival())
        .await
    else {
        panic!("the second person's own item");
    };

    let group: i64 = one(
        &w.o,
        "INSERT INTO memory.groups (name) VALUES ('Harbor club') RETURNING group_id",
        &[],
    )
    .await;
    run(&w.o, "INSERT INTO memory.group_members (group_id, person_id) SELECT $1, person_id FROM memory.people WHERE owner", &[&group]).await;
    let shared: i64 = one(&w.o, "INSERT INTO memory.feed_contributions (agent_id, holder, turn_id, source_id, span_id, link, title, event,
            change, summary, reason, read_at, announcement_key)
        SELECT agent_id, $1, turn_id, source_id, span_id, link, title, event, change, summary, reason, read_at, announcement_key
        FROM memory.feed_contributions WHERE contribution_id = $2 RETURNING contribution_id", &[&format!("group:{group}"), &mine]).await;
    check! {
        w.ids("owner").await => [shared, mine];
        w.ids(&second).await => [their_item];
        w.ids("roster:999999").await => Vec::<i64>::new();
        w.withdraw(None, their_item).await => false;
        w.withdraw(None, shared).await => false;
    }

    let (a, b) = (agent(&w.db, "alpha").await, agent(&w.db, "beta").await);
    let direct = "SELECT contribution_id FROM memory.feed_contributions ORDER BY contribution_id";
    check! {
        q1::<i64>(&a, direct, &[]).await => [mine, shared];
        q1::<i64>(&b, direct, &[]).await => Vec::<i64>::new();
        count_of(&b, "SELECT count(*) FROM memory.spans", &[]).await => 0;
        count_of(&b, "SELECT count(*) FROM memory.sources", &[]).await => 0;
    }
    run(
        &a,
        "SELECT set_config('lina.holder', $1, false)",
        &[&second],
    )
    .await;
    assert_eq!(q1::<i64>(&a, direct, &[]).await, [their_item]);
    run(&a, "SELECT set_config('lina.holder', '', false)", &[]).await;

    let refused = w
        .store
        .scoped(&AgentId::new("beta"), async |tx| {
            feed::owner_contributions(tx, None, 10).await
        })
        .await;
    assert!(
        matches!(refused, Err(StoreError::Postgres(e)) if e.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE))
    );
    let nobody = connect(&w.db.app_dsn()).await;
    assert_eq!(q1::<i64>(&nobody, direct, &[]).await, Vec::<i64>::new());
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.feed_contributions (title) VALUES ('other')";
        "UPDATE memory.feed_contributions SET title = 'other'";
        "DELETE FROM memory.feed_contributions";
        "SELECT * FROM memory.feed_owner_contributions(NULL, 10)";
    }
    errs! { nobody.query("SELECT * FROM memory.feed_contribute(gen_random_uuid(), 1, 'x', NULL, 'x', 'x', 'announced', NULL, 'x', 'x')", &[]).await => SqlState::INSUFFICIENT_PRIVILEGE; }
}

#[tokio::test]
async fn an_excluded_source_leaves_every_agents_contributions_out_until_it_is_undone() {
    use lina_core::memory::feed::preferences::{Signal, Target, signal, undo};
    let w = World::new("feed_excluded_source").await;
    let (a_turn, a_page) = w.news("alpha").await;
    let (b_turn, b_page) = w.news("beta").await;
    let first = w.added("alpha", a_turn, a_page, &festival()).await;
    let second = w.added("beta", b_turn, b_page, &gala()).await;
    let elsewhere = Read {
        agent: "beta",
        holder: "owner",
        turn: b_turn,
        tool: "read",
        kind: "web_page",
        origin: "https://example.org/news",
        body: Some(PAGE),
        published: None,
    };
    let elsewhere = w.keep(elsewhere).await;
    let other = w.added("beta", b_turn, elsewhere, &gala()).await;

    let given = w
        .store
        .shared(async |tx| {
            signal(
                tx,
                Uuid::new_v4(),
                Signal::Exclude,
                Target::Source,
                "example.com",
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w.ids("owner").await, [other]);
    // What arrives after the exclusion stays out too.
    let late = w.added("alpha", a_turn, a_page, &gala()).await;
    assert_eq!(w.ids("owner").await, [other]);

    w.store
        .shared(async |tx| undo(tx, Uuid::new_v4(), given.feedback.id).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w.ids("owner").await, [late, other, second, first]);
}
