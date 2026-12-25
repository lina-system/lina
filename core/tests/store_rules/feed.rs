//! Feed contributions (migration 0413, lina#814): one row for each contributing agent and announcement, citing a public
//! page the agent read in that turn and a passage that supports it. A replay has one effect, each agent's row is taken
//! back on its own, and the owner's list of every agent's rows widens no agent's access.

use std::time::Duration;

use chrono::NaiveDate;
use lina_core::memory::feed::{self, Change, Contributed, Error, Listed, Proposal};
use lina_core::store::{AgentId, Store, StoreError};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

#[path = "feed_entries.rs"]
mod entries;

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
        entry: None,
        topics: &[],
        publisher: "Harbor Hall",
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
        entry: None,
        topics: &[],
        publisher: "Harbor Hall",
    }
}

/// An item without a figure or a link of its own.
fn plain<'a>(passage: &'a str, event: &'a str, summary: &'a str) -> Proposal<'a> {
    Proposal {
        passage,
        link: None,
        title: "Harbor notice",
        event,
        change: Change::Announced,
        event_on: None,
        summary,
        reason: "You live near the harbor.",
        entry: None,
        topics: &[],
        publisher: "Harbor Hall",
    }
}

pub(super) const FORGET: &str = "SELECT outcome FROM talk.forget_message($1, $2, 'owner')";
const PROPOSE: &str = "SELECT outcome FROM memory.feed_contribute($1, $2, 'https://example.com/news', $3, NULL, 'Harbor Festival', 'Harbor Festival',
    'announced', NULL, 'It opens.', 'You asked.')";

pub(super) struct World {
    pub(super) o: Client,
    pub(super) store: Store,
    pub(super) db: support::Database,
}

pub(super) struct Read<'a> {
    pub(super) agent: &'a str,
    pub(super) holder: &'a str,
    pub(super) turn: Uuid,
    pub(super) tool: &'a str,
    pub(super) kind: &'a str,
    pub(super) origin: &'a str,
    /// None keeps the page by reference.
    pub(super) body: Option<&'a str>,
    pub(super) published: Option<&'a str>,
}

impl World {
    pub(super) async fn new(name: &str) -> Self {
        let (db, o) = open_owner(name).await;
        exec(&o, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model')").await;
        let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
        Self { o, store, db }
    }

    pub(super) async fn turn(&self, agent: &str, holder: &str) -> Uuid {
        run(&self.o, "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
            SELECT gen_random_uuid(), $1, $2, 'app', 'x' WHERE NOT EXISTS (
                SELECT FROM talk.conversations WHERE agent_id = $1 AND holder = $2 AND kind = 'app')", &[&agent, &holder]).await;
        one(&self.o, "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
            SELECT gen_random_uuid(), $1, conversation_id, 'complete', 'm', 'medium' FROM talk.conversations
            WHERE agent_id = $1 AND holder = $2 AND kind = 'app' RETURNING turn_id", &[&agent, &holder]).await
    }

    pub(super) async fn keep(&self, read: Read<'_>) -> i64 {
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

    /// The web reader brings *body* from *origin*.
    async fn page(&self, turn: Uuid, origin: &str, body: &str) -> i64 {
        let read = Read {
            agent: "alpha",
            holder: "owner",
            turn,
            tool: "read",
            kind: "web_page",
            origin,
            body: Some(body),
            published: None,
        };
        self.keep(read).await
    }

    /// The person asks alpha to forget something.
    pub(super) async fn order(&self) -> i64 {
        let turn = self.turn("alpha", "owner").await;
        run(
            &self.o,
            "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
            &[&turn],
        )
        .await;
        one(&self.o, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, content, content_sha256, turn_id)
            VALUES ('agent:' || gen_random_uuid(), 'agent', 'alpha', 'user', 'owner', 'forget it', 'x', $1) RETURNING message_id", &[&turn]).await
    }

    /// Returns once *n* sessions of this database wait for a lock.
    pub(super) async fn waiting(&self, n: i64) {
        let locks = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'";
        tokio::time::timeout(Duration::from_secs(20), async {
            while count_of(&self.o, locks, &[]).await < n {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the sessions wait for a lock");
    }

    pub(super) async fn propose_for(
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

    pub(super) async fn added(
        &self,
        agent: &str,
        turn: Uuid,
        source: i64,
        p: &Proposal<'_>,
    ) -> i64 {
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

    pub(super) async fn withdraw(&self, agent: Option<&str>, id: i64) -> bool {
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
    errs! { nobody.query("SELECT * FROM memory.feed_contribute(gen_random_uuid(), 1, 'x', 'x', NULL, 'x', 'x', 'announced', NULL, 'x', 'x')", &[]).await => SqlState::INSUFFICIENT_PRIVILEGE; }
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
    // What arrives after the exclusion is refused.
    let late = w.propose("alpha", a_turn, a_page, &gala()).await;
    assert!(matches!(late, Err(Error::Excluded)), "{late:?}");
    assert_eq!(w.ids("owner").await, [other]);

    w.store
        .shared(async |tx| undo(tx, Uuid::new_v4(), given.feedback.id).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w.ids("owner").await, [other, second, first]);
    let late = w.added("alpha", a_turn, a_page, &gala()).await;
    assert_eq!(w.ids("owner").await, [late, other, second, first]);
}

#[tokio::test]
async fn an_excluded_source_is_left_out_under_any_spelling_and_behind_a_redirect() {
    use lina_core::memory::feed::preferences::{Signal, Target, signal};
    let w = World::new("feed_excluded_spelling").await;
    let turn = w.turn("alpha", "owner").await;
    let unlinked = Proposal {
        link: None,
        ..festival()
    };
    for origin in [
        "https://example.com./dot",
        "https://ex%61mple.com/escape",
        "https://example.com:8443/port",
    ] {
        let source = w.page(turn, origin, PAGE).await;
        w.added("alpha", turn, source, &unlinked).await;
    }
    let source = w.page(turn, "https://example.org/moved", PAGE).await;
    run(&w.o, "UPDATE talk.messages SET native = '{\"found\": {\"pages\": [{\"url\": \"https://example.com/news\"}]}}'
        WHERE message_id = (SELECT message_id FROM memory.sources WHERE source_id = $1)", &[&source]).await;
    w.added("alpha", turn, source, &unlinked).await;
    let source = w.page(turn, "https://example.org/news", PAGE).await;
    let other = w.added("alpha", turn, source, &unlinked).await;
    // A row from before migration 0443 says nothing of where it comes from.
    let old = "UPDATE memory.feed_contributions SET places = NULL WHERE contribution_id = $1";
    run(&w.o, old, &[&(other - 1)]).await;
    w.store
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
}

async fn exclude(w: &World, source: &str) {
    use lina_core::memory::feed::preferences::{Signal, Target, signal};
    w.store
        .shared(async |tx| {
            signal(tx, Uuid::new_v4(), Signal::Exclude, Target::Source, source).await
        })
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn an_excluded_link_leaves_its_item_out() {
    let w = World::new("feed_excluded_link").await;
    let turn = w.turn("alpha", "owner").await;
    let source = w.page(turn, "https://example.org/news", PAGE).await;
    let linked = w.added("alpha", turn, source, &festival()).await;
    let other = w.added("alpha", turn, source, &gala()).await;
    assert_eq!(w.ids("owner").await, [other, linked]);
    exclude(&w, "example.com/harbor").await;
    assert_eq!(w.ids("owner").await, [other]);
}

#[tokio::test]
async fn an_excluded_address_that_ends_in_an_emoji_leaves_its_pages_out() {
    use lina_core::memory::feed::preferences::{Signal, Target, signal, undo};
    let w = World::new("feed_excluded_emoji").await;
    let turn = w.turn("alpha", "owner").await;
    let mut ids = Vec::new();
    // The last one has no variation selector, so it is another page.
    for page in ["\u{2764}\u{fe0f}", "\u{2764}\u{fe0f}/1", "\u{2764}"] {
        let source = w
            .page(turn, &format!("https://example.com/{page}"), PAGE)
            .await;
        ids.push(w.added("alpha", turn, source, &gala()).await);
    }
    let mut wrong = Vec::new();
    for given in [
        "https://example.com/\u{2764}\u{fe0f}",
        "example.com/\u{2764}\u{fe0f}",
        "https://example.com/\u{2764}\u{fe0f}\u{200b}",
        "example.com/\u{2764}\u{fe0f}\u{200e} ",
    ] {
        let out = w
            .store
            .shared(async |tx| {
                signal(tx, Uuid::new_v4(), Signal::Exclude, Target::Source, given).await
            })
            .await
            .unwrap()
            .unwrap();
        let listed = w.ids("owner").await;
        if listed != [ids[2]] {
            wrong.push(format!("{given:?} leaves {listed:?}, not {:?}", [ids[2]]));
        }
        let said = out.explanation();
        if !said.contains("example.com/\u{2764}\u{fe0f} ") {
            wrong.push(format!("{given:?} is shown in {said:?}"));
        }
        w.store
            .shared(async |tx| undo(tx, Uuid::new_v4(), out.feedback.id).await)
            .await
            .unwrap()
            .unwrap();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn an_agent_sees_and_fills_only_its_own_rows_from_before_the_migration() {
    let w = World::new("feed_unplaced").await;
    let (a_turn, a_page) = w.news("alpha").await;
    let (b_turn, b_page) = w.news("beta").await;
    let own = w.added("alpha", a_turn, a_page, &festival()).await;
    let others = w.added("beta", b_turn, b_page, &festival()).await;
    exec(&w.o, "UPDATE memory.feed_contributions SET places = NULL").await;
    let alpha = agent(&w.db, "alpha").await;
    let seen = q1::<i64>(
        &alpha,
        "SELECT contribution_id FROM memory.feed_unplaced()",
        &[],
    )
    .await;
    for id in [own, others] {
        run(
            &alpha,
            "SELECT memory.feed_place($1, ARRAY['//none.example'])",
            &[&id],
        )
        .await;
    }
    let filled =
        "SELECT contribution_id FROM memory.feed_contributions WHERE places IS NOT NULL ORDER BY 1";
    assert_eq!(
        (seen, q1::<i64>(&w.o, filled, &[]).await),
        (vec![own], vec![own])
    );
}

#[tokio::test]
async fn an_exclusion_fills_the_rows_from_before_the_migration_in_one_order() {
    let w = World::new("feed_fill_order").await;
    let turn = w.turn("alpha", "owner").await;
    let mut ids = Vec::new();
    for n in 1..=3 {
        let source = w
            .page(turn, &format!("https://example.org/{n}"), PAGE)
            .await;
        ids.push(w.added("alpha", turn, source, &gala()).await);
    }
    // The rows lie in the table in the other order.
    for id in ids.iter().rev() {
        run(
            &w.o,
            "UPDATE memory.feed_contributions SET places = NULL WHERE contribution_id = $1",
            &[id],
        )
        .await;
    }
    let holder = connect(&w.db.owner_dsn()).await;
    exec(&holder, "BEGIN").await;
    run(
        &holder,
        "SELECT FROM memory.feed_contributions WHERE contribution_id = $1 FOR UPDATE",
        &[&ids[1]],
    )
    .await;
    let ((), free) = tokio::join!(exclude(&w, "example.com"), async {
        w.waiting(1).await;
        let free = q1::<i64>(
            &w.o,
            "SELECT contribution_id FROM memory.feed_contributions FOR UPDATE SKIP LOCKED",
            &[],
        )
        .await;
        exec(&holder, "COMMIT").await;
        free
    });
    // As it waits for the second row it holds the first and has not reached the third.
    assert_eq!(free, [ids[2]]);
}

#[tokio::test]
async fn a_proposal_waits_for_a_forgetting_of_its_page_and_neither_fails() {
    let w = World::new("feed_forget_order").await;
    let (turn, page) = w.news("alpha").await;
    w.added("alpha", turn, page, &festival()).await;
    let order = w.order().await;
    let uid = "SELECT m.uid FROM talk.messages AS m JOIN memory.sources AS s USING (message_id) WHERE s.source_id = $1";
    let uid: String = one(&w.o, uid, &[&page]).await;

    // A forget as far as its lock on the passages, which it takes before the one on the page.
    let forget = connect(&w.db.owner_dsn()).await;
    act_as(&forget, "alpha").await;
    exec(
        &forget,
        "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
        SELECT FROM memory.spans FOR UPDATE",
    )
    .await;
    let again = plain(OPENING, "Tickets", "Tickets cost 55,000 won.");
    let (answer, ()) = tokio::join!(w.propose("alpha", turn, page, &again), async {
        w.waiting(1).await;
        let forgotten: String = one(&forget, FORGET, &[&uid, &order]).await;
        assert_eq!(forgotten, "forgotten");
        exec(&forget, "COMMIT").await;
    });
    assert!(matches!(answer, Err(Error::UnknownSource)), "{answer:?}");
    let left = "SELECT count(*) FROM memory.sources WHERE source_id = $1";
    assert_eq!(count_of(&w.o, left, &[&page]).await, 0);
    assert_eq!(w.rows().await, 0);
}

#[tokio::test]
async fn an_exclusion_the_list_cannot_apply_says_that_items_can_still_appear() {
    use lina_core::memory::feed::preferences::{Signal, Target, signal};
    let w = World::new("feed_excluded_topic").await;
    let (turn, page) = w.news("alpha").await;
    let id = w.added("alpha", turn, page, &festival()).await;
    for (kind, name, applied) in [
        (Target::Topic, "Harbor Festival", false),
        (Target::Source, "Example News", false),
        (Target::Source, "example.com", true),
    ] {
        let said = w
            .store
            .shared(async |tx| signal(tx, Uuid::new_v4(), Signal::Exclude, kind, name).await)
            .await
            .unwrap()
            .unwrap()
            .explanation();
        assert_eq!(!w.ids("owner").await.contains(&id), applied, "{name}");
        assert_eq!(!said.contains("can still appear"), applied, "{said}");
    }
}

#[tokio::test]
async fn an_address_of_this_machine_is_not_outside_however_it_is_spelled() {
    let w = World::new("feed_spelling").await;
    let turn = w.turn("alpha", "owner").await;
    let inside = [
        "http://127.0.0.%31/news",
        "http://127.0.0.%31:8080/news",
        "http://127.0.0.1\\.example.com/news",
        "http://127.0.0.1:8080\\.example.com/news",
        "http://127.0.0.\u{ff11}/news",
        "http://127.1/news",
        "http://lina.tail1234.ts%2enet/app/",
        "http://lina.tail1234.ts\u{3002}net/app/",
        "http://printer.lan/news",
    ];
    for address in inside {
        let source = w.page(turn, address, PAGE).await;
        let unlinked = Proposal {
            link: None,
            ..festival()
        };
        let page = w.propose("alpha", turn, source, &unlinked).await;
        assert!(
            matches!(page, Err(Error::NotOutside)),
            "{address}: {page:?}"
        );
        let source = w.page(turn, NEWS, &format!("{PAGE}{address}\n")).await;
        let linked = Proposal {
            link: Some(address),
            ..festival()
        };
        let link = w.propose("alpha", turn, source, &linked).await;
        assert!(
            matches!(link, Err(Error::UnsupportedLink)),
            "{address}: {link:?}"
        );
    }
    let source = w.page(turn, "https://example.com/inward", PAGE).await;
    run(&w.o, "UPDATE talk.messages SET native = '{\"found\": {\"pages\": [{\"url\": \"http://127.0.0.1/news\"}]}}'
        WHERE message_id = (SELECT message_id FROM memory.sources WHERE source_id = $1)", &[&source]).await;
    let landed = w.propose("alpha", turn, source, &festival()).await;
    assert!(matches!(landed, Err(Error::NotOutside)), "{landed:?}");
    assert_eq!(w.rows().await, 0);
    let source = w.page(turn, "https://example.com:8443/news", PAGE).await;
    w.added("alpha", turn, source, &festival()).await;
}

#[tokio::test]
async fn another_spelling_of_the_page_s_address_is_the_same_item_also_once_taken_back() {
    let w = World::new("feed_same_page").await;
    let p = Proposal {
        link: None,
        ..festival()
    };
    let (turn, source) = w.news("alpha").await;
    let first = w.added("alpha", turn, source, &p).await;
    let mut again = Vec::new();
    for address in [
        "https://example.com/news#top",
        "https://example.com/news/",
        "HTTPS://Example.com:443/news",
    ] {
        let turn = w.turn("alpha", "owner").await;
        let source = w.page(turn, address, PAGE).await;
        let found = w
            .store
            .scoped(&AgentId::new("alpha"), async |tx| {
                Ok(feed::page_read(tx, turn, NEWS, OPENING).await.ok())
            })
            .await
            .unwrap();
        assert_eq!(found, Some(source), "{address}");
        assert_eq!(
            w.propose("alpha", turn, source, &p).await.unwrap(),
            Contributed::Repeated(first),
            "{address}"
        );
        again.push((turn, source));
    }
    assert!(w.withdraw(None, first).await);
    for (turn, source) in again {
        assert!(matches!(
            w.propose("alpha", turn, source, &p).await,
            Err(Error::Withdrawn)
        ));
    }
    assert_eq!(w.rows().await, 1);
}

#[tokio::test]
async fn the_event_s_name_lends_a_quoted_name_but_no_figure_and_no_day() {
    let w = World::new("feed_event").await;
    let turn = w.turn("alpha", "owner").await;
    let passage = "The doors open at 19:00 and every seat is free.";
    let event = "Day 14 of the Harbor Festival, 20 February 2027";
    let source = w.page(turn, NEWS, &format!("# {event}\n{passage}\n")).await;
    let figure = plain(passage, event, "It runs for 14 days.");
    let refused = w.propose("alpha", turn, source, &figure).await;
    assert!(
        matches!(&refused, Err(Error::UnsupportedText(what)) if what == "14"),
        "{refused:?}"
    );
    let dated = Proposal {
        event_on: day(2027, 2, 20),
        ..plain(passage, event, "The doors open at 19:00.")
    };
    let refused = w.propose("alpha", turn, source, &dated).await;
    assert!(
        matches!(refused, Err(Error::UnsupportedEventDate)),
        "{refused:?}"
    );
    let named = plain(
        passage,
        "Harbor Festival",
        "\"Harbor Festival\" opens at 19:00.",
    );
    w.added("alpha", turn, source, &named).await;
}

#[tokio::test]
async fn the_passage_or_a_heading_it_stands_under_names_the_event() {
    let w = World::new("feed_heading").await;
    let turn = w.turn("alpha", "owner").await;
    let page = "# City news\n## Harbor Festival\nIt opens in spring.\n### Tickets\nSeats cost 55,000 won each.\n\
        ## Newsletter\nSubscribe to our newsletter for updates.\n";
    let source = w.page(turn, NEWS, page).await;
    let under = plain(
        "Seats cost 55,000 won each.",
        "Harbor Festival",
        "A seat costs 55,000 won.",
    );
    w.added("alpha", turn, source, &under).await;
    let elsewhere = plain(
        "Subscribe to our newsletter for updates.",
        "Harbor Festival",
        "The Harbor Festival is cancelled because of a fire.",
    );
    let refused = w.propose("alpha", turn, source, &elsewhere).await;
    assert!(
        matches!(refused, Err(Error::UnsupportedEvent)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_summary_may_write_a_time_a_range_of_days_or_the_page_s_year_in_another_form() {
    let w = World::new("feed_forms").await;
    let turn = w.turn("alpha", "owner").await;
    let mut n = 0;
    let mut said = async |passage: &str, summary: &str| {
        n += 1;
        let body = format!("# Harbor Festival 2027\n{passage}\n");
        let source = w
            .page(turn, &format!("https://example.com/{n}"), &body)
            .await;
        w.propose(
            "alpha",
            turn,
            source,
            &plain(passage, "Harbor Festival", summary),
        )
        .await
    };
    for (passage, summary) in [
        (
            "It opens on 5 March at 19:00.",
            "It opens on March 5 at 7 pm.",
        ),
        (
            "Doors open at 7:30 p.m. and close at noon.",
            "오후 7시 30분에 열고 12:00에 닫는다.",
        ),
        ("It opens at 7 pm on Friday.", "It opens at 7 on Friday."),
        (
            "Open March 5-7 at the main hall.",
            "Open from March 5 to March 7.",
        ),
        ("The fair runs 1-3 October.", "10월 1일부터 3일까지 열린다."),
        (
            "신청 기간은 2027. 3. 5.부터 3. 12.까지입니다.",
            "신청은 3월 5일부터 3월 12일까지다.",
        ),
        (
            "It is released on September 9.",
            "It comes out on September 9, 2027.",
        ),
    ] {
        let answer = said(passage, summary).await;
        assert!(
            matches!(answer, Ok(Contributed::Added(_))),
            "{summary}: {answer:?}"
        );
    }
    for (passage, summary, missing) in [
        (
            "It opens at 7 pm on Friday.",
            "It opens at 7 am on Friday.",
            "7:00",
        ),
        (
            "Open March 5-7 at the main hall.",
            "Open until March 8.",
            "3-8",
        ),
        (
            "It is released on September 9.",
            "It comes out on September 9, 2028.",
            "2028",
        ),
        (
            "It came out on September 9, 2026.",
            "It comes out on September 9, 2027.",
            "2027",
        ),
        (
            "It is released on September 9.",
            "It drew 2027 people.",
            "2027",
        ),
    ] {
        let answer = said(passage, summary).await;
        assert!(
            matches!(&answer, Err(Error::UnsupportedText(what)) if what == missing),
            "{summary}: {answer:?}"
        );
    }
}

#[tokio::test]
async fn forgetting_the_last_read_that_vouched_for_an_mcp_page_removes_the_contribution() {
    let w = World::new("feed_vouched").await;
    let order = w.order().await;
    let a = agent(&w.db, "alpha").await;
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
    let vouch = async |uid: &str| {
        run(&w.o, "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id, tool_name, native)
            VALUES ($3, 'agent', 'alpha', 'tool', 'result', 'x', $1, 'read', jsonb_build_object('repeated_sources', jsonb_build_array($2::bigint)))", &[&turn, &source, &uid]).await
    };
    vouch("agent:one").await;
    vouch("agent:two").await;
    let id = w.added("alpha", turn, source, &festival()).await;
    check! {
        one::<String>(&a, FORGET, &[&"agent:one", &order]).await => "forgotten";
        w.ids("owner").await => [id];
        one::<String>(&a, FORGET, &[&"agent:two", &order]).await => "forgotten";
        w.rows().await => 0;
    }
    assert!(matches!(
        w.propose("alpha", turn, source, &festival()).await,
        Err(Error::NotOutside)
    ));

    // The read is forgotten while a proposal that rests on it is not yet committed.
    vouch("agent:three").await;
    exec(&a, "BEGIN").await;
    assert_eq!(
        one::<String>(&a, PROPOSE, &[&turn, &source, &OPENING]).await,
        "added"
    );
    let other = agent(&w.db, "alpha").await;
    let forget =
        tokio::spawn(async move { one::<String>(&other, FORGET, &[&"agent:three", &order]).await });
    w.waiting(1).await;
    exec(&a, "COMMIT").await;
    check! { forget.await.unwrap() => "forgotten"; w.rows().await => 0; }
}

#[tokio::test]
async fn proposing_while_the_page_s_message_is_forgotten_does_not_deadlock() {
    let w = World::new("feed_deadlock").await;
    let order = w.order().await;
    let (turn, source) = w.news("alpha").await;
    let uid: String = one(
        &w.o,
        "SELECT m.uid FROM talk.messages AS m JOIN memory.sources AS s USING (message_id) WHERE s.source_id = $1",
        &[&source],
    )
    .await;
    let holder = connect(&w.db.owner_dsn()).await;
    exec(&holder, "BEGIN").await;
    run(
        &holder,
        "SELECT FROM talk.messages WHERE uid = $1 FOR UPDATE",
        &[&uid],
    )
    .await;
    let (f, p) = (agent(&w.db, "alpha").await, agent(&w.db, "alpha").await);
    let forget = tokio::spawn(async move {
        let answer = f.query_one(FORGET, &[&uid, &order]).await;
        answer.map(|row| row.get::<_, String>(0))
    });
    w.waiting(1).await;
    let mut propose = tokio::spawn(async move {
        let answer = p.query_one(PROPOSE, &[&turn, &source, &OPENING]).await;
        answer.map(|row| row.get::<_, String>(0))
    });
    // The proposal ends, or waits for the message too: only then can the two wait for each other.
    let early = tokio::select! {
        done = &mut propose => Some(done),
        () = w.waiting(2) => None,
    };
    exec(&holder, "COMMIT").await;
    let proposed = match early {
        Some(done) => done,
        None => propose.await,
    };
    check! {
        forget.await.unwrap().unwrap() => "forgotten";
        proposed.unwrap().unwrap() => "added";
        w.rows().await => 0;
    }
}

#[tokio::test]
async fn a_number_after_a_day_is_a_day_only_where_it_can_be_nothing_else() {
    let w = World::new("feed_ranges").await;
    let turn = w.turn("alpha", "owner").await;
    let mut n = 0;
    let mut wrong = Vec::new();
    let mut said = async |passage: &str, summary: &str, event_on| {
        n += 1;
        let body = format!("# Harbor Festival 2027\n{passage}\n");
        let source = w
            .page(turn, &format!("https://example.com/{n}"), &body)
            .await;
        let p = Proposal {
            event_on,
            ..plain(passage, "Harbor Festival", summary)
        };
        w.propose("alpha", turn, source, &p).await
    };
    for (passage, unsaid, unsaid_day, honest) in [
        (
            "신청은 3월 5일부터 3일 동안 받습니다.",
            "It is on March 3.",
            day(2027, 3, 3),
            "Applications open on March 5 for 3 days.",
        ),
        (
            "신청은 3월 5일부터 14일 이내에 받습니다.",
            "It is on March 14.",
            day(2027, 3, 14),
            "Apply within 14 days of March 5.",
        ),
        (
            "It opens March 5 - 20% off all tickets.",
            "It opens on March 20.",
            day(2027, 3, 20),
            "It opens on March 5 with 20% off.",
        ),
        (
            "It opens March 5-15% off all tickets.",
            "It opens on March 15.",
            day(2027, 3, 15),
            "It opens on March 5 with 15% off.",
        ),
        (
            "It opens March 5\n- 12 artists perform",
            "It is on March 12.",
            day(2027, 3, 12),
            "It opens on March 5 with 12 artists.",
        ),
        (
            "It opens March 5 - 30 stalls in the hall.",
            "It is on March 30.",
            day(2027, 3, 30),
            "It opens on March 5 with 30 stalls.",
        ),
        (
            "Open March 5 until 7 in the evening.",
            "It is on March 7.",
            day(2027, 3, 7),
            "It closes at 7 on March 5.",
        ),
        (
            "Seats: 20\n- 3 October: opening night",
            "It is on October 20.",
            day(2027, 10, 20),
            "It opens on October 3 with 20 seats.",
        ),
        (
            "It opens 2027.03.05 - 10.30 Uhr.",
            "It is on October 30.",
            day(2027, 10, 30),
            "It opens on March 5, 2027 at 10.30.",
        ),
        (
            "Open March 5 until 7 in the evening.",
            "It is on March 7.",
            day(2027, 3, 7),
            "It is open on March 5 until 7.",
        ),
        (
            "The club opens on March 5 to 16 and 17 year olds.",
            "It opens on March 16.",
            day(2027, 3, 16),
            "Those aged 16 and 17 can join from March 5.",
        ),
        (
            "Sales open March 5 to 18 and over.",
            "It is on March 18.",
            day(2027, 3, 18),
            "From March 5 those over 18 can buy.",
        ),
        (
            "Open March 5 until 8 and March 6 until 9.",
            "It is open on March 8.",
            day(2027, 3, 8),
            "It closes at 8 on March 5 and at 9 on March 6.",
        ),
        (
            "Open March 5 until 9 on weekdays.",
            "It is on March 9.",
            day(2027, 3, 9),
            "It closes at 9 from March 5.",
        ),
        (
            "Issues of March 5-10 in stock.",
            "It is on March 10.",
            day(2027, 3, 10),
            "There are 10 issues of March 5.",
        ),
        (
            "Open March 5-12 1500 seats.",
            "It is on March 12.",
            day(2027, 3, 12),
            "From March 5 there are 12 rows and 1500 seats.",
        ),
        (
            "Ages 8-12 March 5.",
            "It is on March 8.",
            day(2027, 3, 8),
            "It is for children from 8.",
        ),
        (
            "Lots of March 20-12 at the hall.",
            "It is on March 12.",
            day(2027, 3, 12),
            "There are 12 lots on March 20.",
        ),
        (
            "신청은 3월 5일-10일 남음.",
            "It is on March 10.",
            day(2027, 3, 10),
            "As of March 5, 10 days are left.",
        ),
        (
            "행사는 3월 5일~10일 이상 걸립니다.",
            "It is on March 10.",
            day(2027, 3, 10),
            "From March 5 it takes 10 days or more.",
        ),
        (
            "가격은 2027.3.5-3.7% 인하합니다.",
            "It is on March 7.",
            day(2027, 3, 7),
            "From March 5 it costs 3.7% less.",
        ),
        (
            "코스는 2027.3.5~3.7km입니다.",
            "It is on March 7.",
            day(2027, 3, 7),
            "The course of March 5 is 3.7 km long.",
        ),
        (
            "모금은 2027.3.5~3.7만 명이 참여했습니다.",
            "It is on March 7.",
            day(2027, 3, 7),
            "On March 5, 3.7만 people took part.",
        ),
        (
            "가격은 2027.3.5-3.7 퍼센트 인하합니다.",
            "It is on March 7.",
            day(2027, 3, 7),
            "From March 5 it costs 3.7 percent less.",
        ),
        (
            "Saved 2027-03-05-10-30 by the hall.",
            "It is on October 30.",
            day(2027, 10, 30),
            "It was saved on March 5, 2027.",
        ),
    ] {
        let answer = said(passage, unsaid, None).await;
        if !matches!(answer, Err(Error::UnsupportedText(_))) {
            wrong.push(format!("{passage:?}: {unsaid:?}: {answer:?}"));
        }
        let answer = said(passage, "It takes place.", unsaid_day).await;
        if !matches!(answer, Err(Error::UnsupportedEventDate)) {
            wrong.push(format!("{passage:?}: {unsaid_day:?}: {answer:?}"));
        }
        let answer = said(passage, honest, None).await;
        if !matches!(answer, Ok(Contributed::Added(_))) {
            wrong.push(format!("{passage:?}: {honest:?}: {answer:?}"));
        }
    }
    let lots = said(
        "Lots of March 5-40 at the hall.",
        "There are 40 lots.",
        None,
    )
    .await;
    if !matches!(lots, Ok(Contributed::Added(_))) {
        wrong.push(format!("March has no day 40: {lots:?}"));
    }
    for (passage, first, last) in [
        ("Open March 5-7 at the main hall.", "March 5", "March 7"),
        ("Open March 5 - 7, 2027.", "March 5", "March 7"),
        ("Open from March 5 to 7.", "March 5", "March 7"),
        ("The fair runs 1-3 October.", "October 1", "October 3"),
        ("축제는 3월 5일~7일 열립니다.", "March 5", "March 7"),
        (
            "축제는 3월 5일(금)부터 7일(일)까지 열립니다.",
            "March 5",
            "March 7",
        ),
        (
            "축제는 2027. 3. 5.부터 3. 12.까지입니다.",
            "March 5",
            "March 12",
        ),
        ("축제는 2027.3.5~4.2입니다.", "March 5", "April 2, 2027"),
    ] {
        let honest = format!("It runs from {first} to {last}.");
        let answer = said(passage, &honest, None).await;
        if !matches!(answer, Ok(Contributed::Added(_))) {
            wrong.push(format!("{passage:?}: {honest:?}: {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_korean_time_keeps_its_half_hour_and_a_length_is_no_time() {
    let w = World::new("feed_korean_time").await;
    let turn = w.turn("alpha", "owner").await;
    let mut wrong = Vec::new();
    for (n, (passage, summary, supported)) in [
        (
            "축제는 오후 3시간 동안 진행됩니다.",
            "It starts at 3 pm.",
            false,
        ),
        (
            "축제는 오전 3시간 동안 진행됩니다.",
            "It starts at 3 am.",
            false,
        ),
        (
            "축제는 오후 3시간 동안 진행됩니다.",
            "It lasts 3 hours.",
            true,
        ),
        (
            "축제는 오후 7시 반에 시작합니다.",
            "It starts at 7 pm.",
            false,
        ),
        (
            "축제는 오후 7시 반에 시작합니다.",
            "It starts at 7:30 pm.",
            true,
        ),
        (
            "축제는 오후 7시 반에 시작합니다.",
            "7시 반에 시작한다.",
            true,
        ),
        (
            "축제는 19시 반에 시작합니다.",
            "It starts at 7:30 pm.",
            true,
        ),
        (
            "축제는 오후 7시 반이고 무료입니다.",
            "It starts at 7 pm.",
            false,
        ),
        (
            "축제는 오후 7시 반려견과 함께합니다.",
            "It starts at 7 pm.",
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let source = w
            .page(turn, &format!("https://example.com/{n}"), passage)
            .await;
        let answer = w
            .propose("alpha", turn, source, &plain(passage, "축제", summary))
            .await;
        if !(if supported {
            matches!(answer, Ok(Contributed::Added(_)))
        } else {
            matches!(answer, Err(Error::UnsupportedText(_)))
        }) {
            wrong.push(format!("{passage}: {summary}: {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_field_of_blanks_is_empty_whatever_blanks_it_holds() {
    let w = World::new("feed_blank").await;
    let turn = w.turn("alpha", "owner").await;
    let breaks = "\n".repeat(12);
    let body = format!("# Harbor Festival\nSubscribe to our newsletter for updates.{breaks}End");
    let source = w.page(turn, NEWS, &body).await;
    let good = plain(
        "Subscribe to our newsletter for updates.",
        "Harbor Festival",
        "The Harbor Festival is cancelled.",
    );
    let mut wrong = Vec::new();
    for blank in [
        "\u{a0}\u{a0}",
        "\u{2003}\u{2003}",
        "\n\n",
        "\u{200b}\u{200b}",
        "\u{2060}\u{2060}",
        "\u{3164}\u{3164}",
        "\u{2800}\u{2800}",
    ] {
        for (field, p) in [
            (
                "event",
                Proposal {
                    event: blank,
                    ..good
                },
            ),
            (
                "title",
                Proposal {
                    title: blank,
                    ..good
                },
            ),
            (
                "summary",
                Proposal {
                    summary: blank,
                    ..good
                },
            ),
            (
                "reason",
                Proposal {
                    reason: blank,
                    ..good
                },
            ),
        ] {
            let answer = w.propose("alpha", turn, source, &p).await;
            if !matches!(answer, Err(Error::Invalid)) {
                wrong.push(format!("{field} {blank:?}: {answer:?}"));
            }
        }
    }
    let p = Proposal {
        passage: &breaks,
        ..good
    };
    let answer = w.propose("alpha", turn, source, &p).await;
    if !matches!(answer, Err(Error::Invalid)) {
        wrong.push(format!("passage: {answer:?}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_passage_written_twice_counts_where_its_heading_names_the_event() {
    let w = World::new("feed_twice").await;
    let turn = w.turn("alpha", "owner").await;
    let passage = "Sold out until further notice.";
    let page = format!("# Winter Gala\n{passage}\n# Harbor Festival\n{passage}\n");
    let source = w.page(turn, NEWS, &page).await;
    let gala = plain(passage, "Winter Gala", "It is sold out.");
    let first = w.added("alpha", turn, source, &gala).await;
    let festival = plain(passage, "Harbor Festival", "It is sold out.");
    let second = w.added("alpha", turn, source, &festival).await;
    let starts =
        "SELECT p.start_char FROM memory.feed_contributions JOIN memory.spans AS p USING (span_id)
        WHERE contribution_id = $1";
    check! {
        one::<i32>(&w.o, starts, &[&first]).await => page.find(passage).unwrap() as i32;
        one::<i32>(&w.o, starts, &[&second]).await => page.rfind(passage).unwrap() as i32;
    }
    let elsewhere = plain(passage, "Spring Parade", "It is sold out.");
    let refused = w.propose("alpha", turn, source, &elsewhere).await;
    assert!(
        matches!(refused, Err(Error::UnsupportedEvent)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_address_is_compared_as_a_reader_parses_it() {
    let w = World::new("feed_parsed").await;
    let p = Proposal {
        link: None,
        ..festival()
    };
    let mut wrong = Vec::new();
    for (asked, spellings) in [
        (
            "https://example.com/소식/축제",
            &["https://example.com/%EC%86%8C%EC%8B%9D/%ec%b6%95%ec%a0%9c"][..],
        ),
        (
            "https://bücher.example.com/news",
            &[
                "https://xn--bcher-kva.example.com/news",
                "https://b%C3%BCcher.example.com/news",
                "https://bücher.example.com./news",
                "https://bücher.example.com:0443/news",
                "https://bücher.example.com/n%65ws",
                "https://bücher.example.com/./news",
                "https://bücher.example.com/old/../news",
                "https://bücher.example.com/news?",
                "https:\\\\bücher.example.com\\news",
            ],
        ),
    ] {
        let turn = w.turn("alpha", "owner").await;
        let source = w.page(turn, asked, PAGE).await;
        let first = w.added("alpha", turn, source, &p).await;
        assert!(w.withdraw(None, first).await);
        for address in spellings {
            let turn = w.turn("alpha", "owner").await;
            let source = w.page(turn, address, PAGE).await;
            let found = w
                .store
                .scoped(&AgentId::new("alpha"), async |tx| {
                    Ok(feed::page_read(tx, turn, asked, OPENING).await.ok())
                })
                .await
                .unwrap();
            let again = w.propose("alpha", turn, source, &p).await;
            if found != Some(source) || !matches!(again, Err(Error::Withdrawn)) {
                wrong.push(format!("{address}: found {found:?}, {again:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn addresses_of_different_pages_stay_different_items() {
    let w = World::new("feed_other_page").await;
    let p = Proposal {
        link: None,
        ..festival()
    };
    let turn = w.turn("alpha", "owner").await;
    let mut wrong = Vec::new();
    for address in [
        "https://example.com/r?u=a",
        "https://example.com/r?u=a/",
        "https://example.com/#/one",
        "https://example.com/#/two",
        "https://example.com/#!one",
        "https://example.com/r%2Fu",
        "https://example.com/r/u",
        "http://example.com/r/u",
    ] {
        let source = w.page(turn, address, PAGE).await;
        let answer = w.propose("alpha", turn, source, &p).await;
        if !matches!(answer, Ok(Contributed::Added(_))) {
            wrong.push(format!("{address}: {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_last_day_in_an_earlier_month_has_no_year() {
    let w = World::new("feed_new_year").await;
    let turn = w.turn("alpha", "owner").await;
    let passage = "휴관은 2027.12.28~1.3입니다.";
    let source = w
        .page(turn, NEWS, &format!("# Harbor Hall 2027\n{passage}\n"))
        .await;
    let mut wrong = Vec::new();
    for (summary, event_on, want) in [
        ("The closure ends on January 3, 2027.", None, Some("2027")),
        ("The closure ends.", day(2027, 1, 3), Some("day")),
        ("The closure ends on January 3.", None, None),
        ("The closure begins.", day(2027, 12, 28), None),
    ] {
        let p = Proposal {
            event_on,
            ..plain(passage, "Harbor Hall", summary)
        };
        let answer = w.propose("alpha", turn, source, &p).await;
        if !match (&answer, want) {
            (Ok(_), None) | (Err(Error::UnsupportedEventDate), Some("day")) => true,
            (Err(Error::UnsupportedText(what)), Some(year)) => what == year,
            _ => false,
        } {
            wrong.push(format!("{summary} {event_on:?}: {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_passage_cut_short_supports_no_more_than_its_page() {
    let w = World::new("feed_cut").await;
    let turn = w.turn("alpha", "owner").await;
    let mut n = 0;
    let mut wrong = Vec::new();
    let mut said = async |page: &str, passage: &str, summary: &str, event_on| {
        n += 1;
        let body = format!("# Harbor Festival 2027\n{page}\n");
        let source = w
            .page(turn, &format!("https://example.com/{n}"), &body)
            .await;
        let p = Proposal {
            event_on,
            ..plain(passage, "Harbor Festival", summary)
        };
        let answer = w.propose("alpha", turn, source, &p).await;
        answer.map_err(|error| error.to_string())
    };
    let inside = "the passage starts or ends inside a number or a word; quote it whole";
    for (page, passage, summary, event_on, why) in [
        (
            "It opens March 5 - 20% off all tickets.",
            "It opens March 5 - 20",
            "It is on March 20.",
            day(2027, 3, 20),
            None,
        ),
        (
            "It opens March 5-12 artists perform.",
            "It opens March 5-12",
            "It is on March 12.",
            day(2027, 3, 12),
            None,
        ),
        (
            "신청은 3월 5일~7일 동안 받습니다.",
            "신청은 3월 5일~7일",
            "It is on March 7.",
            day(2027, 3, 7),
            None,
        ),
        (
            "The fair opens on March 25.",
            "The fair opens on March 2",
            "It is on March 2.",
            day(2027, 3, 2),
            Some(inside),
        ),
        (
            "Opening day: 15 March 2027.",
            "5 March 2027.",
            "It is on March 5.",
            day(2027, 3, 5),
            Some(inside),
        ),
        (
            "Tickets cost 55,000 won.",
            "Tickets cost 55",
            "Tickets cost 55.",
            None,
            Some(inside),
        ),
        (
            "Tickets cost 55,000 won.",
            "Tickets cost 55,",
            "Tickets cost 55.",
            None,
            Some(inside),
        ),
        (
            "Seats: 55,000 in the hall.",
            ",000 in the hall.",
            "It is open.",
            None,
            Some(inside),
        ),
        (
            "To their dismay 5 people came to see it.",
            "may 5 people came to see it.",
            "It is on May 5.",
            day(2027, 5, 5),
            Some(inside),
        ),
        (
            "The hall opens on 5 Marching Band St.",
            "The hall opens on 5 March",
            "It is on March 5.",
            day(2027, 3, 5),
            Some(inside),
        ),
        (
            "The café opens on 5 March.",
            "é opens on 5 March.",
            "It is on March 5.",
            day(2027, 3, 5),
            Some(inside),
        ),
    ] {
        let answer = said(page, passage, summary, None).await;
        let missing = "the passage does not support this in the title or summary: ";
        if !matches!(&answer, Err(e) if why.map_or(e.starts_with(missing), |why| e == why)) {
            wrong.push(format!("{passage:?}: {summary}: {answer:?}"));
        }
        if event_on.is_some() {
            let answer = said(page, passage, "It takes place.", event_on).await;
            let unnamed = "the passage does not name this day";
            if !matches!(&answer, Err(e) if why.map_or(e.starts_with(unnamed), |why| e == why)) {
                wrong.push(format!("{passage:?}: {event_on:?}: {answer:?}"));
            }
        }
    }
    for (page, passage, summary) in [
        (
            "Open March 5-7 at the main hall.",
            "Open March 5-7",
            "It is open from March 5 to March 7.",
        ),
        (
            "It opens on 5 March. 12 artists perform.",
            "It opens on 5 March.",
            "It opens on March 5.",
        ),
        (
            "신청은 2027. 3. 5.부터 받습니다.",
            "신청은 2027. 3. 5.",
            "It opens on March 5, 2027.",
        ),
        (
            "The fair opens on March 5th.",
            "The fair opens on March 5",
            "It opens on March 5.",
        ),
        (
            "축제 입장은 3월 5일에 시작합니다.",
            "축제 입장은 3월 5일",
            "It opens on March 5.",
        ),
    ] {
        let answer = said(page, passage, summary, day(2027, 3, 5)).await;
        if !matches!(answer, Ok(Contributed::Added(_))) {
            wrong.push(format!("{passage:?}: {summary}: {answer:?}"));
        }
    }
    let page = "It opens on March 25. It opens on March 2.";
    let source = w
        .page(turn, NEWS, &format!("# Harbor Festival 2027\n{page}"))
        .await;
    let p = plain(
        "It opens on March 2",
        "Harbor Festival",
        "It opens on March 2.",
    );
    let answer = w.propose("alpha", turn, source, &p).await;
    let start = q1::<i32>(
        &w.o,
        "SELECT start_char FROM memory.spans WHERE source_id = $1",
        &[&source],
    )
    .await;
    if start != [23 + 22] {
        wrong.push(format!("the whole place: {start:?} {answer:?}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn any_place_of_the_passage_counts_and_each_heading_ends_its_own_level() {
    let w = World::new("feed_places").await;
    let turn = w.turn("alpha", "owner").await;
    let passage = "Seats are free tonight.";
    let many = format!("# News\n{passage}\n").repeat(200);
    let mut wrong = Vec::new();
    for (n, (page, found)) in [
        (format!("{many}# Harbor Festival\r\n{passage}\n"), true),
        (
            format!("# Harbor Festival\n### Seats\n## Hall\n{passage}\n"),
            true,
        ),
        (
            format!("## Harbor Festival\n### Harbor Festival\n### Hall\n{passage}\n"),
            true,
        ),
        (format!("### Harbor Festival\n## Hall\n{passage}\n"), false),
        (
            format!("## Harbor Festival\n### Harbor Festival\n## Hall\n{passage}\n"),
            false,
        ),
        (format!("{passage}\n# Harbor Festival\n"), false),
    ]
    .into_iter()
    .enumerate()
    {
        let source = w
            .page(turn, &format!("https://example.com/{n}"), &page)
            .await;
        let p = plain(passage, "Harbor Festival", "Seats are free.");
        let answer = w.propose("alpha", turn, source, &p).await;
        let start = q1::<i32>(
            &w.o,
            "SELECT start_char FROM memory.spans WHERE source_id = $1",
            &[&source],
        )
        .await;
        let want = Vec::from_iter(found.then(|| page.rfind(passage).unwrap() as i32));
        if start != want || !(found || matches!(answer, Err(Error::UnsupportedEvent))) {
            wrong.push(format!("page {n}: {start:?}, wanted {want:?}: {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_text_that_looks_like_the_rule_s_own_marks_is_read_and_not_an_error() {
    let w = World::new("feed_marks").await;
    let mut wrong = Vec::new();
    for text in [
        "~1-99999999999<5~",
        "~p99999999999:~",
        "~1-0-2027<99999999999~",
        "99999999999월 99999999999일",
    ] {
        let read = "SELECT memory.feed_figures($1)";
        if let Err(error) = w.o.query_one(read, &[&text]).await {
            wrong.push(format!("{text}: {:?}", error.code()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let turn = w.turn("alpha", "owner").await;
    let passage = "Harbor Festival ~1-99999999999<5~ opens.";
    let source = w.page(turn, NEWS, passage).await;
    let p = plain(passage, "Harbor Festival", "It opens at 9.");
    let answer = w.propose("alpha", turn, source, &p).await;
    assert!(
        matches!(answer, Err(Error::UnsupportedText(_))),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_number_beside_a_date_neither_hides_it_nor_gives_it_a_year() {
    let w = World::new("feed_beside").await;
    let turn = w.turn("alpha", "owner").await;
    let mut n = 0;
    let mut wrong = Vec::new();
    let mut said = async |page: &str, passage: &str, summary: &str, event_on| {
        n += 1;
        let body = format!("# Harbor Festival 2027\n{page}\n");
        let source = w
            .page(turn, &format!("https://example.com/{n}"), &body)
            .await;
        let p = Proposal {
            event_on,
            ..plain(passage, "Harbor Festival", summary)
        };
        w.propose("alpha", turn, source, &p).await
    };
    let opens = "March 5: the hall opens its doors.";
    for (above, passage, summary) in [
        ("Updated March 2\n", opens, "It opens on March 5."),
        ("Seats: 20\n", opens, "It opens on March 5."),
        (
            "",
            "3월 5일 1000명 선착순 모집합니다.",
            "3월 5일 1000명 모집.",
        ),
        (
            "",
            "3월 5일 2000명 선착순 모집합니다.",
            "3월 5일 2000명 모집.",
        ),
        ("", "3월 5일 2000 명을 모집합니다.", "3월 5일 2000명 모집."),
        ("", "3월 5일 1,500원에 판매합니다.", "3월 5일에 1500원."),
        (
            "",
            "It opens March 5, 1500 seats in all.",
            "From March 5 there are 1500 seats.",
        ),
        ("", "3월 5일 2000원에 판매합니다.", "3월 5일에 2000원."),
        (
            "",
            "3월 5일 2000대 한정 판매합니다.",
            "3월 5일 2000대 판매.",
        ),
        ("", "3월 5일 2000개를 나눠 줍니다.", "3월 5일 2000개."),
        ("", "3월 5일 2000여 명이 옵니다.", "3월 5일 2000여 명."),
        (
            "",
            "The hall opens on March 5.",
            "On March 5, 2027 tickets go on sale.",
        ),
        (
            "",
            "2027년 3월 5일에 1000명을 모집합니다.",
            "3월 5일 1000명 모집.",
        ),
        (
            "",
            "2027년 3월 5일에 2000명을 모집합니다.",
            "3월 5일 2000명 모집.",
        ),
    ] {
        let page = format!("{above}{passage}");
        for (summary, event_on) in [(summary, None), ("It takes place.", day(2027, 3, 5))] {
            let answer = said(&page, passage, summary, event_on).await;
            if !matches!(answer, Ok(Contributed::Added(_))) {
                wrong.push(format!("{page:?}: {summary} {event_on:?}: {answer:?}"));
            }
        }
    }
    for passage in [
        "It opened on 5 March 2026.",
        "It opened on 5 Mar. 2026.",
        "On 5 March 2026 tickets went on sale.",
        "On March 5, 2026 tickets went on sale.",
        "On 5 March 2026 doors open at 7.",
        "The 5 March 2026 concerts were free.",
        "The fair of 5 March 2026 starts at 7.",
        "The 5 March 2026 Paris concert was free.",
        "It ran on 5 March 2026 across the city.",
        "On 5 March 2026 people came to the hall.",
        "It ran March 5-7, 2026 tickets included.",
        "The show of 5 March 2026 $20 at the door.",
        "공연은 5 March 2026입니다.",
        "공연은 5 March 2026이며 무료입니다.",
        "공연은 5 March 2026과 같습니다.",
        "공연은 5 March 2026 개막했습니다.",
        "공연은 5 March 2026 개막 예정입니다.",
        "공연은 5 March 2026 대전 공연입니다.",
        "공연은 5 March 2026 대만 공연입니다.",
        "공연은 5 March 2026 명동에서 열렸습니다.",
        "공연은 5 March 2026 장에 갔습니다.",
        "It opened on March 5, 2026 at the hall.",
        "The concert of 5 March 2026 was free.",
        "The 5 March 2026 concert was free.",
        "It opened on 5 March 2026 and closed at 7.",
        "공연은 5 March 2026에 열렸습니다.",
        "공연은 5 March 2026 서울에서 열렸습니다.",
        "공연은 2026년 3월 5일 2000명이 봤습니다.",
    ] {
        let answer = said(passage, passage, "It takes place.", day(2027, 3, 5)).await;
        if !matches!(answer, Err(Error::UnsupportedEventDate)) {
            wrong.push(format!("{passage:?}: 2027: {answer:?}"));
        }
        let answer = said(passage, passage, "It is on March 5, 2027.", None).await;
        if !matches!(&answer, Err(Error::UnsupportedText(what)) if what.contains("2027")) {
            wrong.push(format!("{passage:?}: March 5, 2027: {answer:?}"));
        }
        let body = format!("{passage} See you in 2027.");
        let answer = said(&body, passage, "It was on March 5, 2026.", day(2026, 3, 5)).await;
        if !matches!(answer, Ok(Contributed::Added(_))) {
            wrong.push(format!("{passage:?}: 2026: {answer:?}"));
        }
    }
    // In doubt a number from 1900 to 2099 is the year: a refused day costs less than a wrong year.
    for (passage, summary) in [
        (
            "It opens on 5 March. 2000 seats are free.",
            "On March 5, 2000 seats are free.",
        ),
        (
            "It opens on March 5, 2000 people can come.",
            "On March 5, 2000 people can come.",
        ),
    ] {
        let answer = said(passage, passage, "It takes place.", day(2027, 3, 5)).await;
        if !matches!(answer, Err(Error::UnsupportedEventDate)) {
            wrong.push(format!("{passage:?}: in doubt: {answer:?}"));
        }
        let answer = said(passage, passage, summary, None).await;
        if !matches!(answer, Ok(Contributed::Added(_))) {
            wrong.push(format!("{passage:?}: {summary}: {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
