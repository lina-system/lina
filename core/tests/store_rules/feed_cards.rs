//! Cards of the feed (migration 0459, lina#818): one announcement and its change, grouped by what each report says and
//! only from what the reader may read. fixtures/feed_cards.json holds the reviewed grouping.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use lina_core::memory::feed::cards::{self, Card, Cards, Corrected, Refused};
use lina_core::memory::feed::preferences::{self, FeedbackChange, Signal, Target};
use lina_core::memory::feed::{self, Change, Contributed, Error, Proposal};
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use serde::Deserialize;
use tokio::sync::Barrier;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::feed::{FORGET, Read, World};
use crate::*;

#[derive(Deserialize)]
struct Examples {
    reports: Vec<Report>,
}

#[derive(Clone, Deserialize)]
struct Report {
    id: String,
    card: String,
    unsure_with: Option<String>,
    agent: String,
    page: String,
    published_on: Option<String>,
    event: String,
    change: Change,
    event_on: Option<String>,
    title: String,
    summary: String,
    passage: String,
    #[serde(default)]
    topics: Vec<String>,
    #[serde(default)]
    publisher: String,
}

fn examples() -> Vec<Report> {
    let read: Examples = serde_json::from_str(include_str!("../fixtures/feed_cards.json")).unwrap();
    read.reports
}

fn example(id: &str) -> Report {
    examples().into_iter().find(|r| r.id == id).unwrap()
}

impl Report {
    fn about(self, topics: &[&str], publisher: &str) -> Self {
        Self {
            topics: topics.iter().map(|t| (*t).to_owned()).collect(),
            publisher: publisher.to_owned(),
            ..self
        }
    }

    fn proposal(&self) -> Proposal<'_> {
        Proposal {
            passage: &self.passage,
            link: None,
            title: &self.title,
            event: &self.event,
            change: self.change,
            event_on: self
                .event_on
                .as_ref()
                .map(|day| day.parse::<NaiveDate>().unwrap()),
            summary: &self.summary,
            reason: "You asked for news like this.",
            entry: None,
            topics: &self.topics,
            publisher: &self.publisher,
        }
    }
}

impl World {
    /// The agent of *report* reads its page for *holder*, in a turn of its own.
    async fn reads(&self, holder: &str, report: &Report) -> (Uuid, i64) {
        let turn = self.turn(&report.agent, holder).await;
        let body = format!("# Notices\n\n{}\n", report.passage);
        let read = Read {
            agent: &report.agent,
            holder,
            turn,
            tool: "read",
            kind: "web_page",
            origin: &report.page,
            body: Some(&body),
            published: report.published_on.as_deref(),
        };
        (turn, self.keep(read).await)
    }

    async fn reported_for(&self, holder: &str, report: &Report) -> i64 {
        let (turn, source) = self.reads(holder, report).await;
        match self
            .propose_for(&report.agent, holder, turn, source, &report.proposal())
            .await
        {
            Ok(Contributed::Added(id) | Contributed::Repeated(id)) => id,
            Err(error) => panic!("{}: {error}", report.id),
        }
    }

    async fn reported(&self, id: &str) -> i64 {
        self.reported_for("owner", &example(id)).await
    }

    async fn as_reader<R>(
        &self,
        holder: &str,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> R {
        self.store
            .shared(async |tx| {
                tx.execute("SELECT set_config('lina.holder', $1, true)", &[&holder])
                    .await?;
                work(tx).await
            })
            .await
            .unwrap()
    }

    async fn cards(&self, holder: &str, hidden: bool) -> Vec<Card> {
        self.as_reader(holder, async |tx| cards::cards(tx, None, 200, hidden).await)
            .await
            .cards
    }

    async fn card(&self, id: &str) -> Option<Card> {
        self.as_reader("owner", async |tx| cards::card(tx, id).await)
            .await
    }

    /// The owner's card that holds *report*.
    async fn card_of(&self, report: i64) -> Card {
        let mut all = self.cards("owner", false).await;
        all.extend(self.cards("owner", true).await);
        all.into_iter()
            .find(|card| reports(card).contains(&report))
            .unwrap()
    }

    async fn say(&self, signal: Signal, kind: Target, target: &str) -> FeedbackChange {
        self.as_reader("owner", async |tx| {
            preferences::signal(tx, Uuid::new_v4(), signal, kind, target).await
        })
        .await
        .unwrap()
    }

    async fn say_for(&self, holder: &str, signal: Signal, item: &str) -> FeedbackChange {
        self.as_reader(holder, async |tx| {
            preferences::signal(tx, Uuid::new_v4(), signal, Target::Item, item).await
        })
        .await
        .unwrap()
    }

    async fn take_back(&self, feedback: i64) -> FeedbackChange {
        self.as_reader("owner", async |tx| {
            preferences::undo(tx, Uuid::new_v4(), feedback).await
        })
        .await
        .unwrap()
    }

    async fn join(&self, card: &str, other: &str) -> Result<Corrected, Refused> {
        self.as_reader("owner", async |tx| {
            cards::join(tx, Uuid::new_v4(), card, other).await
        })
        .await
    }

    async fn split(&self, card: &str, reports: &[i64]) -> Result<Corrected, Refused> {
        self.as_reader("owner", async |tx| {
            cards::split(tx, Uuid::new_v4(), card, reports).await
        })
        .await
    }

    async fn undo(&self, correction: i64) -> Result<Corrected, Refused> {
        self.as_reader("owner", async |tx| {
            cards::undo(tx, Uuid::new_v4(), correction).await
        })
        .await
    }

    /// The agent says what its contribution is about.
    async fn label(&self, agent: &str, contribution: i64, topics: &[&str], publisher: &str) {
        let topics: Vec<String> = topics.iter().map(|t| (*t).to_owned()).collect();
        self.store
            .scoped(&AgentId::new(agent), async |tx| {
                cards::label(tx, contribution, &topics, publisher).await
            })
            .await
            .unwrap();
    }
}

fn reports(card: &Card) -> BTreeSet<i64> {
    card.reports.iter().map(|r| r.id).collect()
}

/// What a reader sees of a card, without the ids and times that differ between two stores.
fn seen(card: &Card) -> (String, String, Vec<String>, usize, Option<String>, usize) {
    (
        card.id.clone(),
        card.title.clone(),
        card.contributors.clone(),
        card.reports.len(),
        card.published_on.clone(),
        card.linked.len(),
    )
}

#[tokio::test]
async fn every_example_is_on_its_reviewed_card_in_either_order() {
    let mut ids: Vec<BTreeMap<String, String>> = Vec::new();
    for (name, reverse) in [("feed_cards_order", false), ("feed_cards_reverse", true)] {
        let w = World::new(name).await;
        let mut examples = examples();
        if reverse {
            examples.reverse();
        }
        let mut made = Vec::new();
        for report in &examples {
            made.push((report, w.reported_for("owner", report).await));
        }
        let all = w.cards("owner", false).await;
        let mut wrong = Vec::new();
        let mut named: BTreeMap<String, String> = BTreeMap::new();
        for (report, id) in &made {
            let card = all.iter().find(|c| reports(c).contains(id)).unwrap();
            named.insert(report.card.clone(), card.id.clone());
            let expected: BTreeSet<i64> = made
                .iter()
                .filter(|(r, _)| r.card == report.card)
                .map(|(_, id)| *id)
                .collect();
            if reports(card) != expected {
                wrong.push(format!("{} is with {:?}", report.id, card.reports));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert_eq!(all.len(), named.len());
        for (report, id) in &made {
            let card = all.iter().find(|c| reports(c).contains(id)).unwrap();
            if let Some(other) = &report.unsure_with {
                let linked = card.linked.iter().find(|l| l.card == named[other]);
                assert!(linked.is_some_and(|l| l.unsure), "{}", report.id);
            }
        }
        let opening = &named["harbor-opening"];
        let linked: BTreeSet<&str> = all
            .iter()
            .filter(|c| c.linked.iter().any(|l| l.card == *opening && !l.unsure))
            .map(|c| c.change.as_str())
            .collect();
        assert_eq!(
            linked,
            BTreeSet::from(["announced", "cancelled", "changed", "postponed"])
        );
        let food = all.iter().find(|c| c.id == named["food-opening"]).unwrap();
        assert_eq!(food.linked, []);
        ids.push(named);
    }
    assert_eq!(ids[0], ids[1]);
}

#[tokio::test]
async fn two_agents_that_report_at_once_make_one_card_with_both_reports() {
    let w = World::new("feed_cards_at_once").await;
    // The first proposal for a person makes this row, and another waits for it.
    exec(
        &w.o,
        "INSERT INTO memory.feed_settings (holder) VALUES ('owner')",
    )
    .await;
    let pair = [example("opening-venue"), example("opening-seller")];
    let pages = [
        w.reads("owner", &pair[0]).await,
        w.reads("owner", &pair[1]).await,
    ];
    let stores = [
        Store::connect(&w.db.app_dsn(), 1).await.unwrap(),
        Store::connect(&w.db.app_dsn(), 1).await.unwrap(),
    ];
    // Both have written before either commits.
    let written = Barrier::new(2);
    let report = async |n: usize| {
        stores[n]
            .scoped_attempt(&AgentId::new(&pair[n].agent), async |tx| {
                let done = feed::contribute(tx, pages[n].0, pages[n].1, &pair[n].proposal()).await;
                written.wait().await;
                match done {
                    Err(Error::Store(error)) => Err(error),
                    answer => Ok(answer),
                }
            })
            .await
            .unwrap()
            .unwrap()
    };
    let both = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(report(0), report(1))
    })
    .await
    .expect("neither waits for the other");
    let (Contributed::Added(first), Contributed::Added(second)) = both else {
        panic!("{both:?}");
    };

    let [card] = &w.cards("owner", false).await[..] else {
        panic!("one card");
    };
    let from: BTreeMap<i64, (&str, &str, Option<&str>)> = card
        .reports
        .iter()
        .map(|r| {
            (
                r.id,
                (r.agent.as_str(), r.link.as_str(), r.published_on.as_deref()),
            )
        })
        .collect();
    assert_eq!(
        from,
        BTreeMap::from([
            (
                first,
                (
                    "alpha",
                    "https://harbor.example.com/festival",
                    Some("2027-01-10")
                )
            ),
            (
                second,
                ("beta", "https://tickets.example.net/e/harbor-2027", None)
            ),
        ])
    );
    assert_eq!(card.contributors, ["alpha", "beta"]);
    assert_eq!(
        (card.event_on.as_deref(), card.published_on.as_deref()),
        (Some("2027-03-05"), Some("2027-01-10"))
    );
    let read: Vec<&String> = card.reports.iter().map(|r| &r.read_at).collect();
    assert_eq!(Some(&&card.read_at), read.iter().max());
}

#[tokio::test]
async fn what_the_person_said_outlasts_a_new_report_and_a_replay_and_hides_no_cancellation() {
    let w = World::new("feed_cards_state").await;
    let first = w.reported("opening-venue").await;
    let id = w.card_of(first).await.id;
    for signal in [Signal::Read, Signal::Save, Signal::Hide] {
        w.say(signal, Target::Item, &id).await;
    }
    assert_eq!(w.cards("owner", false).await, []);

    let second = w.reported("opening-paper").await;
    assert_eq!(w.reported("opening-venue").await, first);
    assert_eq!(w.cards("owner", false).await, []);
    // The page has other words now. They join the card, which appears again as unread and stays saved.
    let edited = w.reported("opening-minor-edit").await;
    let shown = w.cards("owner", false).await;
    let [card] = &shown[..] else {
        panic!("{shown:?}");
    };
    assert_eq!(
        (card.state.read, card.state.saved, card.state.hidden),
        (false, true, false)
    );
    assert_eq!(card.feedback.len(), 1);
    for signal in [Signal::Read, Signal::Hide] {
        w.say(signal, Target::Item, &id).await;
    }
    assert_eq!(w.cards("owner", false).await, []);
    let hidden = w.cards("owner", true).await;
    let [card] = &hidden[..] else {
        panic!("{hidden:?}");
    };
    check! {
        &w.card(&id).await.unwrap().id => &card.id;
        reports(card) => BTreeSet::from([first, second, edited]);
        (card.state.read, card.state.saved, card.state.hidden) => (true, true, true);
        card.feedback.len() => 3;
        // A minor edit shows its own words on the same card.
        &card.title => "Harbor Festival opens its doors";
    }

    let off = w.reported("cancelled-venue").await;
    let visible = w.cards("owner", false).await;
    let [cancelled] = &visible[..] else {
        panic!("{visible:?}");
    };
    check! {
        reports(cancelled) => BTreeSet::from([off]);
        cancelled.change.as_str() => "cancelled";
        cancelled.state => preferences::TargetState::default();
        cancelled.linked.iter().map(|l| (l.card.as_str(), l.change.as_str(), l.hidden, l.unsure)).collect::<Vec<_>>()
            => [(card.id.as_str(), "announced", true, false)];
    }

    let hide = card.feedback.iter().find(|g| g.signal == Signal::Hide);
    w.take_back(hide.unwrap().id).await;
    let back = w.card(&id).await.unwrap();
    assert!(back.state.read && back.state.saved && !back.state.hidden);
    assert_eq!(w.cards("owner", false).await.len(), 2);
}

#[tokio::test]
async fn a_split_and_a_join_correct_a_grouping_and_lose_no_report() {
    let w = World::new("feed_cards_correct").await;
    let venue = w.reported("opening-venue").await;
    let paper = w.reported("opening-paper").await;
    let short = w.reported("opening-without-time").await;
    let opening = w.card_of(venue).await.id;
    let apart = w.card_of(short).await.id;
    w.say(Signal::Save, Target::Item, &opening).await;
    w.say(Signal::Hide, Target::Item, &apart).await;

    // Join: the person knows better than the uncertain match. Both parts' signals hold, and hiding wins.
    let joined = w.join(&opening, &apart).await.unwrap();
    assert_eq!(joined.card, opening);
    let card = w.card(&opening).await.unwrap();
    check! {
        reports(&card) => BTreeSet::from([venue, paper, short]);
        (card.state.saved, card.state.hidden) => (true, true);
        card.corrections.iter().map(|c| (c.id, c.kind)).collect::<Vec<_>>() => [(joined.correction, cards::Kind::Join)];
        w.card(&apart).await => Some(card.clone());
        w.cards("owner", false).await => [];
    }
    // Each id names the joined card for the feedback too.
    let hide = card.feedback.iter().find(|g| g.signal == Signal::Hide);
    let shown = w.take_back(hide.unwrap().id).await;
    assert!(shown.state.saved && !shown.state.hidden);
    w.say(Signal::Read, Target::Item, &apart).await;
    assert!(w.card(&opening).await.unwrap().state.read);
    // A later report of the joined part finds the joined card.
    let mut reprint = example("opening-without-time");
    reprint.page = "https://reprint.example.org/list".to_owned();
    let reprint = w.reported_for("owner", &reprint).await;
    assert!(reports(&w.card(&opening).await.unwrap()).contains(&reprint));

    // Split: the paper's report was another announcement after all.
    let split = w.split(&opening, &[paper]).await.unwrap();
    let (rest, new) = (
        w.card(&opening).await.unwrap(),
        w.card(&split.card).await.unwrap(),
    );
    check! {
        reports(&rest) => BTreeSet::from([venue, short, reprint]);
        reports(&new) => BTreeSet::from([paper]);
        rest.contributors.clone() => ["alpha", "beta"];
        new.contributors.clone() => ["beta"];
        &new.title => "항구의 밤이 돌아온다";
        new.state => preferences::TargetState::default();
        rest.linked.iter().map(|l| &l.card).collect::<Vec<_>>() => [&split.card];
        count_of(&w.o, "SELECT count(*) FROM memory.feed_contributions WHERE withdrawn_at IS NULL", &[]).await => 4;
    }

    // Undo in the order they were made: each card has its own reports and id again.
    w.undo(joined.correction).await.unwrap();
    check! {
        reports(&w.card(&opening).await.unwrap()) => BTreeSet::from([venue]);
        reports(&w.card(&apart).await.unwrap()) => BTreeSet::from([short, reprint]);
        reports(&w.card(&split.card).await.unwrap()) => BTreeSet::from([paper]);
    }
    w.undo(split.correction).await.unwrap();
    check! {
        reports(&w.card(&opening).await.unwrap()) => BTreeSet::from([venue, paper]);
        w.card(&split.card).await => None;
        w.card(&opening).await.unwrap().corrections => [];
    }
}

#[tokio::test]
async fn a_correction_is_made_once_for_one_person_and_refused_where_it_fits_no_card() {
    let w = World::new("feed_cards_refuse").await;
    let venue = w.reported("opening-venue").await;
    let paper = w.reported("opening-paper").await;
    let food = w.reported("food-festival").await;
    let (opening, other) = (w.card_of(venue).await.id, w.card_of(food).await.id);
    let none = "card:none";
    check! {
        w.join(&opening, &opening).await => Err(Refused::SameCard);
        w.join(&opening, none).await => Err(Refused::UnknownCard);
        w.split(none, &[venue]).await => Err(Refused::UnknownCard);
        w.split(&opening, &[]).await => Err(Refused::NotInCard);
        w.split(&opening, &[venue, food]).await => Err(Refused::NotInCard);
        w.split(&opening, &[paper, venue]).await => Err(Refused::NothingLeft);
        w.undo(i64::MAX).await => Err(Refused::UnknownCorrection);
        count_of(&w.o, "SELECT count(*) FROM memory.feed_card_corrections", &[]).await => 0;
    }

    let request = Uuid::new_v4();
    let again = async |card: &str, reports: &[i64]| {
        w.as_reader("owner", async |tx| {
            cards::split(tx, request, card, reports).await
        })
        .await
    };
    let made = again(&opening, &[paper]).await.unwrap();
    check! {
        again(&opening, &[paper]).await => Ok(made.clone());
        again(&opening, &[venue]).await => Err(Refused::RequestReused);
        count_of(&w.o, "SELECT count(*) FROM memory.feed_card_corrections", &[]).await => 1;
    }
    let joined = w.join(&opening, &other).await.unwrap();
    // Both ids open one card now, so joins form no circle.
    check! {
        w.join(&other, &opening).await => Err(Refused::SameCard);
        w.undo(joined.correction).await.is_ok() => true;
        w.undo(joined.correction).await.is_ok() => true;
        w.join(&other, &opening).await.unwrap().card => other.clone();
        w.card(&opening).await.unwrap().id => other;
    }

    let second = second_person(&w).await;
    let theirs = w.as_reader(&second, async |tx| {
        cards::undo(tx, Uuid::new_v4(), made.correction).await
    });
    assert_eq!(theirs.await, Err(Refused::UnknownCorrection));
}

#[tokio::test]
async fn a_removed_report_leaves_nothing_of_itself_on_its_card() {
    let w = World::new("feed_cards_removed").await;
    let venue = w.reported("opening-venue").await;
    let before = w.card_of(venue).await;
    let seller = w.reported("opening-seller").await;
    let both = w.card_of(venue).await;
    check! {
        (both.title.as_str(), both.reports.len()) => ("Harbor Festival 2027 on sale", 2);
        both.contributors.clone() => ["alpha", "beta"];
    }
    assert!(w.withdraw(Some("beta"), seller).await);
    assert_eq!(w.card_of(venue).await, before);

    // Taken from the front and by forgetting the page, the other report is what the card would be without it.
    let paper = w.reported("opening-paper").await;
    assert!(w.withdraw(None, venue).await);
    let left = w.card(&before.id).await.unwrap();
    check! {
        left.title.as_str() => "항구의 밤이 돌아온다";
        reports(&left) => BTreeSet::from([paper]);
        left.contributors.clone() => ["beta"];
        left.published_on.as_deref() => Some("2027-01-11");
        &left.read_at => &left.reports[0].read_at;
    }
    let beta = agent(&w.db, "beta").await;
    run(
        &beta,
        "DELETE FROM memory.sources WHERE source_id = $1",
        &[&left.reports[0].source_id],
    )
    .await;
    assert_eq!(w.card(&before.id).await, None);
}

async fn second_person(w: &World) -> String {
    let person: i64 = one(
        &w.o,
        "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
        &[],
    )
    .await;
    format!("roster:{person}")
}

#[tokio::test]
async fn a_card_shows_each_reader_only_what_they_may_read() {
    let w = World::new("feed_cards_readers").await;
    let second = second_person(&w).await;
    // What the second person sees before anyone else has anything.
    w.reported_for(&second, &example("opening-venue")).await;
    let alone: Vec<_> = w.cards(&second, false).await.iter().map(seen).collect();

    let mine = w.reported("opening-venue").await;
    w.reported("cancelled-venue").await;
    let group: i64 = one(
        &w.o,
        "INSERT INTO memory.groups (name) VALUES ('Harbor club') RETURNING group_id",
        &[],
    )
    .await;
    run(
        &w.o,
        "INSERT INTO memory.group_members (group_id, person_id) SELECT $1, person_id FROM memory.people WHERE owner",
        &[&group],
    )
    .await;
    let shared: i64 = one(&w.o, "INSERT INTO memory.feed_contributions (agent_id, holder, turn_id, source_id, span_id, link, title,
            event, change, summary, reason, event_on, read_at, announcement_key)
        SELECT agent_id, $1, turn_id, source_id, span_id, link, 'The club''s title', event, change, summary, reason, event_on,
            read_at + interval '1 minute', announcement_key
        FROM memory.feed_contributions WHERE contribution_id = $2 RETURNING contribution_id",
        &[&format!("group:{group}"), &mine]).await;

    // The member of the group sees its report on the card, with its title. The other person's card is as it was alone.
    let member = w.card_of(mine).await;
    check! {
        reports(&member) => BTreeSet::from([mine, shared]);
        member.title.as_str() => "The club's title";
        w.cards(&second, false).await.iter().map(seen).collect::<Vec<_>>() => alone;
        w.cards("roster:999999", false).await => [];
    }
    // The owner's corrections and signals are not the other person's.
    w.split(&member.id, &[shared]).await.unwrap();
    w.say(Signal::Hide, Target::Item, &member.id).await;
    let theirs = w.cards(&second, false).await;
    assert_eq!(theirs.iter().map(seen).collect::<Vec<_>>(), alone);
    assert_eq!(theirs[0].id, member.id);
    run(
        &w.o,
        "DELETE FROM memory.group_members WHERE group_id = $1",
        &[&group],
    )
    .await;
    assert_eq!(reports(&w.card_of(mine).await), BTreeSet::from([mine]));

    // An agent reads no card, not even one of its own reports.
    let refused = w
        .store
        .scoped(&AgentId::new("alpha"), async |tx| {
            cards::card(tx, &member.id).await
        })
        .await;
    assert!(
        matches!(refused, Err(StoreError::Postgres(e)) if e.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE))
    );
    let alpha = agent(&w.db, "alpha").await;
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT memory.feed_card_join(gen_random_uuid(), 'a', 'b')";
        "SELECT memory.feed_card_split(gen_random_uuid(), 'a', ARRAY[1]::bigint[])";
        "SELECT memory.feed_card_undo(gen_random_uuid(), 1)";
        "SELECT * FROM memory.feed_card_items(NULL, true)";
        "SELECT memory.feed_card_of('a')";
        "SELECT * FROM memory.feed_corrections()";
        "SELECT * FROM memory.feed_card_facts('a', 'announced', NULL, 'a', now())";
        "SELECT memory.feed_event_name('a')";
        "SELECT memory.feed_minor_edit_in_place()";
        "SELECT memory.feed_fewer_figures(ARRAY['1'], ARRAY['1'])";
        "SELECT memory.feed_same_quote(NULL, NULL)";
        "SELECT memory.feed_same_report(NULL, NULL)";
        "SELECT * FROM memory.feed_quote(NULL)";
        "SELECT memory.feed_on_page(ARRAY['1'], NULL)";
        "SELECT memory.feed_figures_of_page('a')";
        "SELECT * FROM memory.feed_page_figures";
        "SELECT memory.feed_news(NULL, ARRAY[1]::bigint[], NULL)";
        "SELECT memory.feed_cover_card(1, 'owner', 'a')";
        "SELECT memory.feed_states('a', 'b')";
        "SELECT memory.feed_prices('a')";
        "SELECT * FROM memory.feed_signal_parts";
        "SELECT * FROM memory.feed_card_corrections";
        "SELECT * FROM memory.feed_item_labels";
    }
}

#[tokio::test]
async fn an_exclusion_applies_to_the_cards_of_every_agent_until_it_is_undone() {
    let w = World::new("feed_cards_excluded").await;
    let news = example("opening-paper").about(&["Evenings out", "  Live   Music"], "Example  News");
    let venue = example("opening-venue").about(&["Concerts"], "Harbor Hall");
    let venue = w.reported_for("owner", &venue).await;
    let paper = w.reported_for("owner", &news).await;
    let food = w.reported("food-festival").await;
    // The first answer stays, and nobody speaks for another agent.
    let again = news.about(&["Chess"], "Chess Weekly");
    assert_eq!(w.reported_for("owner", &again).await, paper);
    w.label("alpha", food, &["Chess"], "Chess Weekly").await;

    let everything = BTreeSet::from([venue, paper, food]);
    let mut wrong = Vec::new();
    for (kind, name, left) in [
        // One agent's topic takes the card with the reports of both.
        (Target::Topic, "live music", BTreeSet::from([food])),
        (Target::Topic, "concerts", BTreeSet::from([food])),
        // An event's name counts without a label, and a similar name does not.
        (Target::Topic, "HARBOR festival", BTreeSet::from([food])),
        (
            Target::Topic,
            "Harbor Food Festival",
            BTreeSet::from([venue, paper]),
        ),
        (Target::Topic, "Harbor", everything.clone()),
        (Target::Topic, "Chess", everything.clone()),
        // A source takes its own reports, and the card keeps the others.
        (
            Target::Source,
            "example news",
            BTreeSet::from([venue, food]),
        ),
        (Target::Source, "news.example.org", BTreeSet::from([venue])),
        (Target::Source, "Chess Weekly", everything.clone()),
    ] {
        let out = w.say(Signal::Exclude, kind, name).await;
        let cards = w.cards("owner", false).await;
        let shown: BTreeSet<i64> = cards.iter().flat_map(reports).collect();
        if shown != left {
            wrong.push(format!("{name}: {shown:?}, not {left:?}"));
        }
        w.take_back(out.feedback.id).await;
        let back: BTreeSet<i64> = w
            .cards("owner", false)
            .await
            .iter()
            .flat_map(reports)
            .collect();
        if back != everything {
            wrong.push(format!("{name} undone: {back:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // A new report of an excluded topic brings nothing back.
    w.say(Signal::Exclude, Target::Topic, "Live Music").await;
    w.reported("opening-seller").await;
    let shown: BTreeSet<i64> = w
        .cards("owner", false)
        .await
        .iter()
        .flat_map(reports)
        .collect();
    assert_eq!(shown, BTreeSet::from([food]));
}

#[tokio::test]
async fn the_pages_of_cards_show_each_card_once() {
    let w = World::new("feed_cards_pages").await;
    for report in examples() {
        w.reported_for("owner", &report).await;
    }
    let whole: Vec<String> = w
        .cards("owner", false)
        .await
        .into_iter()
        .map(|c| c.id)
        .collect();
    let mut paged = Vec::new();
    let mut before = None;
    loop {
        let Cards { cards, next } = w
            .as_reader("owner", async |tx| cards::cards(tx, before, 5, false).await)
            .await;
        // A report whose page no longer matches its digest drops out and ends no list.
        if before.is_none() {
            let last = cards.last().unwrap();
            for report in &last.reports {
                run(
                    &w.o,
                    "UPDATE memory.sources SET body = body || 'x' WHERE source_id = $1",
                    &[&report.source_id],
                )
                .await;
            }
        }
        paged.extend(cards.into_iter().map(|c| c.id));
        before = next;
        if before.is_none() {
            break;
        }
    }
    assert_eq!(paged, whole);
    let now: Vec<String> = w
        .cards("owner", false)
        .await
        .into_iter()
        .map(|c| c.id)
        .collect();
    let mut without = whole;
    without.remove(4);
    assert_eq!(now, without);
    let first = w
        .as_reader("owner", async |tx| cards::cards(tx, None, 5, false).await)
        .await;
    assert_eq!((first.cards.len(), first.next.is_some()), (4, true));
}

#[tokio::test]
async fn a_report_the_person_split_from_a_hidden_card_is_shown() {
    let w = World::new("feed_cards_split_hidden").await;
    let mut copy = example("opening-venue");
    copy.agent = "beta".to_owned();
    let first = w.reported("opening-venue").await;
    let second = w.reported_for("owner", &copy).await;
    let id = w.card_of(first).await.id;
    w.say(Signal::Hide, Target::Item, &id).await;
    let new = w.split(&id, &[second]).await.unwrap();
    let shown = w.cards("owner", false).await;
    assert_eq!(shown.iter().map(|c| &c.id).collect::<Vec<_>>(), [&new.card]);
}

#[derive(Deserialize)]
struct Pairs {
    pairs: Vec<Pair>,
}

#[derive(Deserialize)]
struct Pair {
    id: String,
    one_card: bool,
    #[serde(default)]
    shown_again: bool,
    event: String,
    a: Quote,
    b: Quote,
}

#[derive(Deserialize)]
struct Quote {
    address: Option<String>,
    page: String,
    passage: String,
    change: Change,
    event_on: Option<String>,
    event: Option<String>,
}

/// What *agent* reports of the Harbor Festival on 5 March, from a page of its own.
fn harbor(agent: &str, site: &str, passage: &str) -> Report {
    Report {
        id: site.to_owned(),
        page: format!("https://{site}.example.com/"),
        agent: agent.to_owned(),
        passage: passage.to_owned(),
        summary: "It opens on March 5.".to_owned(),
        ..example("opening-venue")
    }
}

const SHORT: &str = "Harbor Festival opens on 5 March 2027 at 19:00.";
const PRICED: &str = "On March 5, 2027 at 7 pm the Harbor Festival begins; tickets are 55,000 won.";
const SEATED: &str = "The Harbor Festival has 800 seats at 55,000 won each on 5 March 2027, 19:00.";
const DEARER: &str = "Harbor Festival, 5 March 2027 at 19:00, tickets 60,000 won.";

impl World {
    async fn shown(&self) -> BTreeSet<i64> {
        self.cards("owner", false)
            .await
            .iter()
            .flat_map(reports)
            .collect()
    }

    async fn harbor(&self, agent: &str, site: &str, passage: &str) -> i64 {
        self.reported_for("owner", &harbor(agent, site, passage))
            .await
    }

    /// Takes back every report whose own key is *id*.
    async fn withdraw_key(&self, id: &str) -> u64 {
        run(&self.o, "UPDATE memory.feed_contributions SET withdrawn_at = now(), withdrawn_by = 'person' WHERE card = $1", &[&id]).await
    }
}

#[tokio::test]
async fn a_pair_shares_a_card_only_where_one_report_says_less_and_neither_says_otherwise() {
    let w = World::new("feed_cards_pairs").await;
    let Pairs { pairs } =
        serde_json::from_str(include_str!("../fixtures/feed_card_pairs.json")).unwrap();
    let mut wrong = Vec::new();
    for pair in &pairs {
        // A person of its own, so that no pair meets another.
        let holder = second_person(&w).await;
        let mut made = Vec::new();
        for (agent, quote) in [("alpha", &pair.a), ("beta", &pair.b)] {
            // The person hides the first report before the second comes.
            if let [first] = &w.cards(&holder, false).await[..] {
                w.say_for(&holder, Signal::Hide, &first.id).await;
            }
            let turn = w.turn(agent, &holder).await;
            let body = format!("# News\n\n{}\n", quote.page);
            let source = w
                .keep(Read {
                    agent,
                    holder: &holder,
                    turn,
                    tool: "read",
                    kind: "web_page",
                    origin: quote
                        .address
                        .as_deref()
                        .unwrap_or("https://example.com/news"),
                    body: Some(&body),
                    published: None,
                })
                .await;
            let proposal = Proposal {
                passage: &quote.passage,
                link: None,
                title: "News",
                event: quote.event.as_ref().unwrap_or(&pair.event),
                change: quote.change,
                event_on: quote.event_on.as_ref().map(|day| day.parse().unwrap()),
                summary: "It takes place.",
                reason: "You asked.",
                entry: None,
                topics: &[],
                publisher: "",
            };
            match w.propose_for(agent, &holder, turn, source, &proposal).await {
                Ok(Contributed::Added(id)) => made.push(id),
                other => panic!("{}: {other:?}", pair.id),
            }
        }
        // Which report comes first is up to their keys, so the quote rule must answer the same both ways.
        let quotes = r2::<bool, bool>(&w.o, "SELECT memory.feed_same_quote(a, b), memory.feed_same_quote(b, a)
            FROM memory.feed_contributions AS a, memory.feed_contributions AS b WHERE a.contribution_id = $1 AND b.contribution_id = $2",
            &[&made[0], &made[1]]).await;
        if quotes.0 != quotes.1 || (quotes.0 && !pair.one_card) {
            wrong.push(format!("{}: the same quote {quotes:?}", pair.id));
        }
        let mut cards = w.cards(&holder, false).await;
        cards.extend(w.cards(&holder, true).await);
        if (cards.len() == 1) != pair.one_card {
            wrong.push(format!("{}: {} cards", pair.id, cards.len()));
        }
        let left: BTreeSet<i64> = w
            .cards(&holder, false)
            .await
            .iter()
            .flat_map(reports)
            .collect();
        let want = match (pair.one_card, pair.shown_again) {
            (true, false) => BTreeSet::new(),
            (true, true) => BTreeSet::from([made[0], made[1]]),
            (false, _) => BTreeSet::from([made[1]]),
        };
        if left != want {
            wrong.push(format!(
                "{}: hiding the first leaves {left:?}, not {want:?}",
                pair.id
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn every_order_of_reports_gives_the_same_cards_and_ids() {
    let w = World::new("feed_cards_orders").await;
    let all = [
        ("short", SHORT),
        ("priced", PRICED),
        ("seated", SEATED),
        ("dearer", DEARER),
    ];
    let mut found = BTreeSet::new();
    for n in 0..24 {
        let mut left = all.to_vec();
        let order: Vec<_> = [n / 6, n / 2 % 3, n % 2, 0]
            .map(|at| left.remove(at))
            .into();
        let holder = second_person(&w).await;
        let mut names = BTreeMap::new();
        for (site, passage) in &order {
            let id = w
                .reported_for(&holder, &harbor("alpha", site, passage))
                .await;
            names.insert(id, *site);
        }
        let cards: BTreeMap<String, BTreeSet<&str>> = w
            .cards(&holder, false)
            .await
            .iter()
            .map(|c| {
                (
                    c.id.clone(),
                    reports(c).iter().map(|id| names[id]).collect(),
                )
            })
            .collect();
        found.insert(cards);
    }
    assert_eq!(found.len(), 1, "{found:#?}");
    let groups: BTreeSet<_> = found.first().unwrap().values().cloned().collect();
    // The short one fits both prices, so it stays alone.
    assert_eq!(
        groups,
        BTreeSet::from([
            BTreeSet::from(["short"]),
            BTreeSet::from(["priced", "seated"]),
            BTreeSet::from(["dearer"]),
        ])
    );
}

#[tokio::test]
async fn a_conflicting_report_takes_a_card_apart_and_shows_only_itself() {
    let w = World::new("feed_cards_conflict").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let id = w.card_of(short).await.id;
    for signal in [Signal::Read, Signal::Save, Signal::Hide] {
        w.say(signal, Target::Item, &id).await;
    }
    // Both came after the signals and joined the hidden card.
    let priced = w.harbor("beta", "priced", PRICED).await;
    let seated = w.harbor("alpha", "seated", SEATED).await;
    assert_eq!(
        reports(&w.card(&id).await.unwrap()),
        BTreeSet::from([short, priced, seated])
    );
    assert_eq!(w.shown().await, BTreeSet::new());

    let dearer = w.harbor("beta", "dearer", DEARER).await;
    assert_eq!(w.shown().await, BTreeSet::from([dearer]));
    let new = w.card_of(dearer).await;
    assert_eq!(new.state, preferences::TargetState::default());
    assert_eq!(
        new.linked.iter().filter(|l| l.unsure && l.hidden).count(),
        2
    );
    for (report, card) in [(short, vec![short]), (priced, vec![priced, seated])] {
        let kept = w.card_of(report).await;
        assert_eq!(reports(&kept), card.into_iter().collect());
        assert!(kept.state.read && kept.state.saved && kept.state.hidden);
        assert_eq!(kept.feedback.len(), 3);
    }
    // Without the dearer report they are one card again. Without the others, the short one no longer hides the price.
    assert!(w.withdraw(None, dearer).await);
    assert_eq!(
        reports(&w.card(&id).await.unwrap()),
        BTreeSet::from([short, priced, seated])
    );
    let again = w.harbor("alpha", "again", DEARER).await;
    for old in [priced, seated] {
        assert!(w.withdraw(None, old).await);
    }
    assert_eq!(w.shown().await, BTreeSet::from([short, again]));
}

#[tokio::test]
async fn an_id_once_seen_opens_its_card_and_keeps_its_signals_when_a_report_is_taken_back() {
    let w = World::new("feed_cards_alias").await;
    let mut made = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for (agent, site, passage) in [
        ("alpha", "short", SHORT),
        ("beta", "priced", PRICED),
        ("alpha", "seated", SEATED),
    ] {
        let id = w.harbor(agent, site, passage).await;
        made.insert(id);
        seen.insert(w.card_of(id).await.id);
        seen.insert(
            one(
                &w.o,
                "SELECT card FROM memory.feed_contributions WHERE contribution_id = $1",
                &[&id],
            )
            .await,
        );
    }
    assert_eq!(seen.len(), 3);
    for id in &seen {
        assert_eq!(reports(&w.card(id).await.unwrap()), made);
    }
    let shown = w.card(seen.first().unwrap()).await.unwrap().id;
    w.say(Signal::Save, Target::Item, &shown).await;
    w.say(Signal::Hide, Target::Item, seen.last().unwrap())
        .await;
    assert_eq!(w.withdraw_key(&shown).await, 1);
    let left = w.card(&shown).await.unwrap();
    assert!(left.id != shown && left.reports.len() == 2);
    assert!(left.state.saved && left.state.hidden);
    assert_eq!(w.shown().await, BTreeSet::new());
    // A signal given by the old id counts for the card too.
    assert!(w.say(Signal::Read, Target::Item, &shown).await.state.read);
    assert!(w.card(&left.id).await.unwrap().state.read);
}

#[tokio::test]
async fn a_report_the_reader_may_not_see_changes_nothing_they_see() {
    let w = World::new("feed_cards_unseen").await;
    let second = second_person(&w).await;
    let short = w.harbor("alpha", "short", SHORT).await;
    w.harbor("beta", "priced", PRICED).await;
    let id = w.card_of(short).await.id;
    w.say(Signal::Hide, Target::Item, &id).await;
    let before = w.cards("owner", true).await;
    for (site, passage) in [("dearer", DEARER), ("seated", SEATED), ("short", SHORT)] {
        w.reported_for(&second, &harbor("alpha", site, passage))
            .await;
    }
    assert_eq!(w.cards("owner", true).await, before);
    assert_eq!(w.shown().await, BTreeSet::new());
    let theirs = w.cards(&second, false).await;
    assert_eq!(theirs.len(), 3);
    assert!(theirs.iter().all(|c| c.feedback.is_empty()));
}

#[tokio::test]
async fn a_split_stands_against_the_rules_and_later_reports() {
    let w = World::new("feed_cards_split_stands").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let priced = w.harbor("beta", "priced", PRICED).await;
    let id = w.card_of(short).await.id;
    let split = w.split(&id, &[priced]).await.unwrap();
    let seated = w.harbor("alpha", "seated", SEATED).await;
    check! {
        reports(&w.card_of(short).await) => BTreeSet::from([short, seated]);
        reports(&w.card(&split.card).await.unwrap()) => BTreeSet::from([priced]);
        w.card_of(short).await.corrections.len() => 1;
    }
    w.undo(split.correction).await.unwrap();
    assert_eq!(
        reports(&w.card_of(short).await),
        BTreeSet::from([short, priced, seated])
    );
}

#[tokio::test]
async fn joins_hold_through_a_removed_report_and_each_is_undone_alone() {
    let w = World::new("feed_cards_joins").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let food = w.reported("food-festival").await;
    let gala = w.reported("grant-city").await;
    let id = w.card_of(short).await.id;
    let first = w.join(&id, &w.card_of(food).await.id).await.unwrap();
    let second = w.join(&w.card_of(gala).await.id, &id).await.unwrap();
    assert_eq!(
        reports(&w.card(&id).await.unwrap()),
        BTreeSet::from([short, food, gala])
    );
    assert_eq!(w.card(&id).await.unwrap().id, second.card);
    // The report both joins name goes, and the other two stay joined.
    assert!(w.withdraw(None, short).await);
    assert_eq!(
        reports(&w.card(&id).await.unwrap()),
        BTreeSet::from([food, gala])
    );
    w.undo(first.correction).await.unwrap();
    assert_eq!(reports(&w.card_of(gala).await), BTreeSet::from([gala]));
    assert_eq!(reports(&w.card_of(food).await), BTreeSet::from([food]));
}

#[tokio::test]
async fn one_persons_corrections_and_signals_reach_no_card_of_another_with_the_same_id() {
    let w = World::new("feed_cards_two_persons").await;
    let second = second_person(&w).await;
    let holders = ["owner", second.as_str()];
    let mut made = Vec::new();
    for holder in holders {
        let mut ids = Vec::new();
        for (agent, site, passage) in [("alpha", "short", SHORT), ("beta", "priced", PRICED)] {
            ids.push(w.reported_for(holder, &harbor(agent, site, passage)).await);
        }
        ids.push(w.reported_for(holder, &example("food-festival")).await);
        made.push(ids);
    }
    let of = async |holder: &str| w.cards(holder, false).await;
    let ids = |cards: &[Card]| cards.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&of(holders[0]).await), ids(&of(holders[1]).await));
    for (n, other) in [(0, 1), (1, 0)] {
        let (me, them) = (holders[n], holders[other]);
        let before = of(them).await;
        let mine = of(me).await;
        let festival = mine
            .iter()
            .find(|c| reports(c).contains(&made[n][0]))
            .unwrap();
        let food = mine
            .iter()
            .find(|c| reports(c).contains(&made[n][2]))
            .unwrap();
        w.as_reader(me, async |tx| {
            cards::split(tx, Uuid::new_v4(), &festival.id, &made[n][1..2])
                .await
                .map(Result::unwrap)?;
            cards::join(tx, Uuid::new_v4(), &food.id, &festival.id)
                .await
                .map(Result::unwrap)?;
            preferences::signal(tx, Uuid::new_v4(), Signal::Save, Target::Item, &food.id).await
        })
        .await
        .unwrap();
        assert_ne!(of(me).await, mine);
        assert_eq!(of(them).await, before, "{me}");
    }
}

#[tokio::test]
async fn of_two_conflicting_reports_at_once_only_one_joins_a_hidden_card() {
    let w = World::new("feed_cards_turns").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let id = w.card_of(short).await.id;
    w.say(Signal::Hide, Target::Item, &id).await;
    let pair = [
        harbor("alpha", "priced", PRICED),
        harbor("beta", "dearer", DEARER),
    ];
    let pages = [
        w.reads("owner", &pair[0]).await,
        w.reads("owner", &pair[1]).await,
    ];
    let stores = [
        Store::connect(&w.db.app_dsn(), 1).await.unwrap(),
        Store::connect(&w.db.app_dsn(), 1).await.unwrap(),
    ];
    let (first_wrote, wrote) = tokio::sync::oneshot::channel();
    let (go, may_go) = tokio::sync::oneshot::channel();
    let report = async |n: usize, tx: &Transaction<'_>| match feed::contribute(
        tx,
        pages[n].0,
        pages[n].1,
        &pair[n].proposal(),
    )
    .await
    {
        Ok(Contributed::Added(id)) => id,
        other => panic!("{other:?}"),
    };
    let alpha = AgentId::new("alpha");
    let first = stores[0].scoped(&alpha, async |tx| {
        let id = report(0, tx).await;
        first_wrote.send(()).unwrap();
        may_go.await.unwrap();
        Ok::<_, StoreError>(id)
    });
    let second = async {
        wrote.await.unwrap();
        stores[1]
            .scoped(&AgentId::new("beta"), async |tx| {
                Ok::<_, StoreError>(report(1, tx).await)
            })
            .await
    };
    let release = async {
        w.waiting(1).await;
        go.send(()).unwrap();
    };
    let (priced, dearer, ()) = tokio::join!(first, second, release);
    priced.unwrap();
    assert_eq!(w.shown().await, BTreeSet::from([dearer.unwrap()]));
}

/// A group of everyone there is.
async fn club(w: &World) -> String {
    let group: i64 = one(
        &w.o,
        "INSERT INTO memory.groups (name) VALUES ('Harbor club') RETURNING group_id",
        &[],
    )
    .await;
    run(&w.o, "INSERT INTO memory.group_members (group_id, person_id) SELECT $1, person_id FROM memory.people", &[&group]).await;
    format!("group:{group}")
}

/// Nothing writes a group's row yet, so the store's owner does, as an agent of *holder* would.
async fn group_writer(w: &World, holder: Option<&str>) -> Client {
    let writer = connect(&w.db.owner_dsn()).await;
    act_as(&writer, "beta").await;
    if let Some(holder) = holder {
        run(
            &writer,
            "SELECT set_config('lina.holder', $1, false)",
            &[&holder],
        )
        .await;
    }
    writer
}

/// Gives *group* a report like *report*.
async fn share(writer: &Client, group: &str, report: i64) -> Result<i64, tokio_postgres::Error> {
    let row = writer
        .query_one("INSERT INTO memory.feed_contributions (agent_id, holder, turn_id, source_id, span_id, link, title,
                event, change, summary, reason, event_on, read_at, announcement_key, places)
            SELECT agent_id, $1, turn_id, source_id, span_id, link, title, event, change, summary, reason, event_on, read_at,
                encode(sha256(gen_random_uuid()::text::bytea), 'hex'), places
            FROM memory.feed_contributions WHERE contribution_id = $2 RETURNING contribution_id", &[&group, &report])
        .await?;
    Ok(row.get(0))
}

#[tokio::test]
async fn a_group_s_report_by_another_person_keeps_what_the_owner_said() {
    let w = World::new("feed_cards_group").await;
    let second = second_person(&w).await;
    let group = club(&w).await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let id = w.card_of(short).await.id;
    for signal in [Signal::Read, Signal::Save, Signal::Hide] {
        w.say(signal, Target::Item, &id).await;
    }
    let theirs = w
        .reported_for(&second, &harbor("beta", "priced", PRICED))
        .await;
    let writer = group_writer(&w, Some(&second)).await;
    let shared = share(&writer, &group, theirs).await.unwrap();
    let card = w.card(&id).await.unwrap();
    assert_eq!(reports(&card), BTreeSet::from([short, shared]));
    assert!(card.state.read && card.state.saved && card.state.hidden);
    // The second person said nothing, and sees no trace of what the owner did.
    let seen = w.cards(&second, false).await;
    assert_eq!(
        seen.iter().flat_map(reports).collect::<BTreeSet<_>>(),
        BTreeSet::from([theirs, shared])
    );
    assert!(seen.iter().all(|c| c.feedback.is_empty()));
}

#[tokio::test]
async fn a_third_report_that_agrees_with_one_of_two_leaves_the_hidden_ones_hidden() {
    let w = World::new("feed_cards_three").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let priced = w.harbor("beta", "priced", PRICED).await;
    let id = w.card_of(short).await.id;
    assert_eq!(
        reports(&w.card(&id).await.unwrap()),
        BTreeSet::from([short, priced])
    );
    w.say(Signal::Hide, Target::Item, &id).await;
    // Another time is a card of its own and takes nothing apart.
    let doors = w
        .harbor(
            "alpha",
            "doors",
            "Harbor Festival, 5 March 2027, 19:00, doors 18:00.",
        )
        .await;
    assert_eq!(
        reports(&w.card(&id).await.unwrap()),
        BTreeSet::from([short, priced])
    );
    let seats = w
        .harbor(
            "alpha",
            "seats",
            "Harbor Festival, 5 March 2027, 19:00, 800 seats.",
        )
        .await;
    for report in [short, priced, seats] {
        assert_eq!(reports(&w.card_of(report).await), BTreeSet::from([report]));
    }
    assert_eq!(w.shown().await, BTreeSet::from([doors, seats]));
}

#[tokio::test]
async fn the_id_a_split_card_had_opens_what_stayed_whichever_report_moved() {
    let w = World::new("feed_cards_split_id").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let priced = w.harbor("beta", "priced", PRICED).await;
    let food = w.reported("food-festival").await;
    let other = w.card_of(food).await.id;
    let id = w.card_of(short).await.id;
    for (moved, stayed) in [(short, priced), (priced, short)] {
        let split = w.split(&id, &[moved]).await.unwrap();
        assert_eq!(
            reports(&w.card(&id).await.unwrap()),
            BTreeSet::from([stayed])
        );
        assert_eq!(
            reports(&w.card(&split.card).await.unwrap()),
            BTreeSet::from([moved])
        );
        let hide = w.say(Signal::Hide, Target::Item, &id).await;
        assert!(hide.state.hidden);
        assert_eq!(w.shown().await, BTreeSet::from([moved, food]));
        assert!(!w.take_back(hide.feedback.id).await.state.hidden);
        let joined = w.join(&id, &other).await.unwrap();
        assert_eq!(
            reports(&w.card(&id).await.unwrap()),
            BTreeSet::from([stayed, food])
        );
        w.undo(joined.correction).await.unwrap();
        w.undo(split.correction).await.unwrap();
        assert_eq!(
            reports(&w.card(&id).await.unwrap()),
            BTreeSet::from([short, priced])
        );
    }
}

#[tokio::test]
async fn a_group_s_report_leaves_its_writer_who_they_were() {
    let w = World::new("feed_cards_writer").await;
    let second = second_person(&w).await;
    let group = club(&w).await;
    // Comes last among the persons with signals, and is in no group.
    let outsider = second_person(&w).await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let id = w.card_of(short).await.id;
    w.say(Signal::Hide, Target::Item, &id).await;
    w.reported_for(&outsider, &harbor("alpha", "short", SHORT))
        .await;
    w.as_reader(&outsider, async |tx| {
        preferences::signal(tx, Uuid::new_v4(), Signal::Save, Target::Item, &id).await
    })
    .await
    .unwrap();
    let theirs = w
        .reported_for(&second, &harbor("beta", "priced", PRICED))
        .await;
    const WHO: &str = "SELECT coalesce(current_setting('lina.holder', true), ''), public.lina_current_person() || ' ' || public.lina_current_agent()";

    for (holder, setting, who) in [
        (
            Some(second.as_str()),
            second.clone(),
            format!("{second} beta"),
        ),
        (None, String::new(), "owner beta".to_owned()),
    ] {
        let writer = group_writer(&w, holder).await;
        let expected = (setting, who);
        exec(&writer, "BEGIN").await;
        share(&writer, &group, theirs).await.unwrap();
        assert_eq!(r2::<String, String>(&writer, WHO, &[]).await, expected);

        // It fails while it acts for the owner, whose turn another session holds, and the transaction goes on.
        exec(
            &writer,
            "ROLLBACK; BEGIN; SAVEPOINT before; SET LOCAL lock_timeout = '50ms'",
        )
        .await;
        let other = connect(&w.db.owner_dsn()).await;
        exec(&other, "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('memory.feed_signal_parts owner', 0))").await;
        let failed = share(&writer, &group, theirs).await.unwrap_err();
        assert_eq!(failed.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
        exec(&writer, "ROLLBACK TO before").await;
        exec(&other, "COMMIT").await;
        assert_eq!(r2::<String, String>(&writer, WHO, &[]).await, expected);
        share(&writer, &group, theirs).await.unwrap();
        exec(&writer, "COMMIT").await;
        assert_eq!(r2::<String, String>(&writer, WHO, &[]).await, expected);
    }
    assert_eq!(w.shown().await, BTreeSet::new());
}

#[tokio::test]
async fn group_reports_and_the_owner_s_own_signal_at_once_take_turns() {
    let w = World::new("feed_cards_group_turns").await;
    let second = second_person(&w).await;
    let group = club(&w).await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let id = w.card_of(short).await.id;
    w.say(Signal::Save, Target::Item, &id).await;
    let theirs = w
        .reported_for(&second, &harbor("beta", "priced", PRICED))
        .await;
    w.as_reader(&second, async |tx| {
        preferences::signal(tx, Uuid::new_v4(), Signal::Save, Target::Item, &id).await
    })
    .await
    .unwrap();
    let (one_writer, other_writer) = (
        group_writer(&w, Some(&second)).await,
        group_writer(&w, None).await,
    );
    exec(&one_writer, "BEGIN").await;
    let first = share(&one_writer, &group, theirs).await.unwrap();
    let (other, hide, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(
            share(&other_writer, &group, theirs),
            w.say(Signal::Hide, Target::Item, &id),
            async {
                w.waiting(2).await;
                exec(&one_writer, "COMMIT").await;
            }
        )
    })
    .await
    .expect("nobody waits for ever");
    assert!(hide.state.hidden);
    assert_eq!(w.shown().await, BTreeSet::new());
    let card = w.card(&id).await.unwrap();
    assert_eq!(
        reports(&card),
        BTreeSet::from([short, first, other.unwrap()])
    );
}

const VENUE: &str = "https://harbor.example.com/festival";

/// What *agent* reports from the festival's own page, which holds *page* now.
fn venue(agent: &str, passage: &str, page: &str) -> (Report, String) {
    let report = Report {
        page: VENUE.to_owned(),
        ..harbor(agent, "venue", passage)
    };
    (report, page.to_owned())
}

impl World {
    async fn reported_from(&self, (report, page): (Report, String)) -> i64 {
        let turn = self.turn(&report.agent, "owner").await;
        let source = self
            .keep(Read {
                agent: &report.agent,
                holder: "owner",
                turn,
                tool: "read",
                kind: "web_page",
                origin: &report.page,
                body: Some(&page),
                published: None,
            })
            .await;
        self.taken(&report, turn, source).await
    }

    /// Of a report that its agent made before, the first one.
    async fn taken(&self, report: &Report, turn: Uuid, source: i64) -> i64 {
        let p = report.proposal();
        match self
            .propose_for(&report.agent, "owner", turn, source, &p)
            .await
        {
            Ok(Contributed::Added(id) | Contributed::Repeated(id)) => id,
            other => panic!("{other:?}"),
        }
    }

    async fn hide_all(&self) {
        for card in self.cards("owner", false).await {
            self.say(Signal::Hide, Target::Item, &card.id).await;
        }
        assert_eq!(self.shown().await, BTreeSet::new());
    }
}

#[tokio::test]
async fn new_words_of_a_hidden_page_are_shown_until_the_person_hides_them_too() {
    let w = World::new("feed_cards_reworded").await;
    let main = "Harbor Festival opens on 5 March 2027 at 19:00 in the main hall.";
    let east = "Harbor Festival opens on 5 March 2027 at 19:00 in the east hall.";
    let first = w.reported_from(venue("alpha", main, main)).await;
    let id = w.card_of(first).await.id;
    for signal in [Signal::Read, Signal::Save, Signal::Hide] {
        w.say(signal, Target::Item, &id).await;
    }
    // The same words again, and a longer quote of an unchanged page, are no news.
    let again = w.reported_from(venue("beta", main, main)).await;
    assert_eq!(w.shown().await, BTreeSet::new());

    let moved = w.reported_from(venue("beta", east, east)).await;
    let card = w.card_of(first).await;
    assert_eq!(reports(&card), BTreeSet::from([first, again, moved]));
    assert_eq!(
        (card.state.read, card.state.saved, card.state.hidden),
        (false, true, false)
    );
    // Another agent's read of the new page hides nothing the person has not hidden.
    w.reported_from(venue("alpha", east, east)).await;
    w.harbor(
        "alpha",
        "other",
        "The Harbor Festival starts on 5 March 2027, 19:00.",
    )
    .await;
    assert_eq!(w.shown().await.len(), 5);

    // The hide already stands. Saying it again covers the new words, and one undo takes it back whole.
    let hide = w.say(Signal::Hide, Target::Item, &card.id).await;
    assert!(hide.state.hidden);
    assert_eq!(w.shown().await, BTreeSet::new());
    let page = format!("{east} Bring a coat.");
    w.reported_from(venue("beta", &page, &page)).await;
    assert_eq!(w.shown().await.len(), 6);
}

#[tokio::test]
async fn free_entry_that_a_second_site_adds_is_shown() {
    let w = World::new("feed_cards_free").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    w.say(Signal::Hide, Target::Item, &w.card_of(short).await.id)
        .await;
    let free = w
        .harbor(
            "beta",
            "free",
            "Harbor Festival, 5 March 2027, 19:00. Entry is free.",
        )
        .await;
    assert_eq!(w.shown().await, BTreeSet::from([short, free]));
    // Beside a price it is another announcement.
    let priced = w.harbor("beta", "priced", PRICED).await;
    assert_ne!(w.card_of(priced).await.id, w.card_of(free).await.id);
}

#[tokio::test]
async fn a_first_hide_covers_a_report_that_arrives_at_the_same_moment() {
    let w = World::new("feed_cards_first_hide").await;
    let second = second_person(&w).await;
    let group = club(&w).await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let theirs = w
        .reported_for(&second, &harbor("beta", "priced", PRICED))
        .await;
    let id = w.card_of(short).await.id;

    // The person's own report, and then one of their group. Each is written and not yet committed when they hide.
    let pair = harbor("beta", "priced", PRICED);
    let (turn, source) = w.reads("owner", &pair).await;
    let writer = Store::connect(&w.db.app_dsn(), 1).await.unwrap();
    let (wrote, written) = tokio::sync::oneshot::channel();
    let (go, may_go) = tokio::sync::oneshot::channel();
    let beta = AgentId::new("beta");
    let report = writer.scoped(&beta, async |tx| {
        let done = feed::contribute(tx, turn, source, &pair.proposal()).await;
        assert!(matches!(done, Ok(Contributed::Added(_))), "{done:?}");
        wrote.send(()).unwrap();
        may_go.await.unwrap();
        Ok::<_, StoreError>(())
    });
    let hide = async {
        written.await.unwrap();
        tokio::join!(w.say(Signal::Hide, Target::Item, &id), async {
            w.waiting(1).await;
            go.send(()).unwrap();
        })
        .0
    };
    let (report, hide) = tokio::join!(report, hide);
    report.unwrap();
    assert!(hide.state.hidden);
    assert_eq!(w.shown().await, BTreeSet::new());
    w.take_back(hide.feedback.id).await;
    run(&w.o, "DELETE FROM memory.feed_signal_parts", &[]).await;

    let member = group_writer(&w, Some(&second)).await;
    exec(&member, "BEGIN").await;
    share(&member, &group, theirs).await.unwrap();
    let (hide, ()) = tokio::join!(w.say(Signal::Hide, Target::Item, &id), async {
        w.waiting(1).await;
        exec(&member, "COMMIT").await;
    });
    assert!(hide.state.hidden);
    assert_eq!(w.shown().await, BTreeSet::new());
}

#[tokio::test]
async fn an_exclusion_changes_no_hidden_card_for_the_time_after_it() {
    let w = World::new("feed_cards_excluded_hidden").await;
    let short = harbor("alpha", "short", SHORT).about(&["Live Music"], "Harbor Hall");
    let short = w.reported_for("owner", &short).await;
    w.say(Signal::Hide, Target::Item, &w.card_of(short).await.id)
        .await;
    let topic = w.say(Signal::Exclude, Target::Topic, "Live Music").await;
    w.harbor("beta", "priced", PRICED).await;
    w.take_back(topic.feedback.id).await;
    assert_eq!(w.shown().await, BTreeSet::new());

    // The price it conflicts with is out of sight, but the new one is news all the same.
    let source = w
        .say(Signal::Exclude, Target::Source, "priced.example.com")
        .await;
    let dearer = w.harbor("beta", "dearer", DEARER).await;
    assert!(w.shown().await.contains(&dearer));
    w.take_back(source.feedback.id).await;
    assert_eq!(w.shown().await, BTreeSet::from([dearer]));
}

#[tokio::test]
async fn an_excluded_topic_takes_every_card_of_its_event_whichever_report_named_it() {
    let w = World::new("feed_cards_excluded_event").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let priced = harbor("beta", "priced", PRICED).about(&["Live Music"], "Paper");
    let priced = w.reported_for("owner", &priced).await;
    let food = w.reported("food-festival").await;
    let topic = w.say(Signal::Exclude, Target::Topic, "Live Music").await;
    assert_eq!(w.shown().await, BTreeSet::from([food]));
    // These take the card apart or are cards of their own, and name no topic.
    let dearer = w.harbor("beta", "dearer", DEARER).await;
    let off = w.reported("cancelled-venue").await;
    assert_eq!(w.shown().await, BTreeSet::from([food]));
    // Nor does leaving out the source that named it bring the event back.
    let source = w
        .say(Signal::Exclude, Target::Source, "priced.example.com")
        .await;
    assert_eq!(w.shown().await, BTreeSet::from([food]));
    w.take_back(source.feedback.id).await;
    w.take_back(topic.feedback.id).await;
    assert_eq!(
        w.shown().await,
        BTreeSet::from([short, priced, food, dearer, off])
    );
}

#[tokio::test]
async fn a_report_without_the_day_joins_the_one_card_whose_words_it_quotes() {
    let w = World::new("feed_cards_dayless").await;
    let dayless = |agent: &str, site: &str| Report {
        event_on: None,
        ..harbor(agent, site, SHORT)
    };
    let short = w.harbor("alpha", "short", SHORT).await;
    let priced = w.harbor("alpha", "priced", PRICED).await;
    w.say(Signal::Hide, Target::Item, &w.card_of(short).await.id)
        .await;
    let same = w.reported_for("owner", &dayless("beta", "short")).await;
    assert_eq!(
        reports(&w.card_of(short).await),
        BTreeSet::from([short, priced, same])
    );
    assert_eq!(w.shown().await, BTreeSet::new());

    // Other words may be about another day, so alone they stay apart, marked unsure.
    assert!(w.withdraw(None, same).await);
    let reworded = Report {
        event_on: None,
        ..harbor(
            "beta",
            "other",
            "At 19:00 on 5 March 2027 the Harbor Festival begins.",
        )
    };
    let other = w.reported_for("owner", &reworded).await;
    let card = w.card_of(other).await;
    assert_eq!(reports(&card), BTreeSet::from([other]));
    assert!(card.linked.iter().all(|l| l.unsure));
    assert_eq!(card.linked.len(), 1);
}

#[tokio::test]
async fn a_later_report_of_split_out_words_follows_the_split() {
    let w = World::new("feed_cards_split_follow").await;
    let concert = |agent: &str, city: &str, more: &str| Report {
        id: city.to_owned(),
        page: format!("https://{}.example.com/", city.to_lowercase()),
        agent: agent.to_owned(),
        passage: format!(
            "The Spring Concert takes place in {city} on 10 April 2027 at 19:00.{more}"
        ),
        summary: "It takes place.".to_owned(),
        ..example("spring-busan")
    };
    let add = async |r: Report| w.reported_for("owner", &r).await;
    let busan = add(concert("alpha", "Busan", "")).await;
    let seoul = add(concert("beta", "Seoul", "")).await;
    let card = w.card_of(busan).await;
    assert_eq!(reports(&card), BTreeSet::from([busan, seoul]));
    let split = w.split(&card.id, &[seoul]).await.unwrap();
    w.say(Signal::Hide, Target::Item, &w.card_of(busan).await.id)
        .await;
    let again = add(concert("alpha", "Seoul", "")).await;
    let priced = add(concert("beta", "Seoul", " Tickets cost 40,000 won.")).await;
    let stays = add(concert("beta", "Busan", "")).await;
    assert_eq!(
        reports(&w.card(&split.card).await.unwrap()),
        BTreeSet::from([seoul, again])
    );
    assert_eq!(w.shown().await, BTreeSet::from([seoul, again, priced]));
    assert_eq!(
        reports(&w.card_of(busan).await),
        BTreeSet::from([busan, stays])
    );
    assert!(w.withdraw(None, priced).await);
    w.undo(split.correction).await.unwrap();
    assert_eq!(
        reports(&w.card_of(seoul).await),
        BTreeSet::from([busan, seoul, again, stays])
    );
}

#[tokio::test]
async fn a_year_in_the_passage_comes_before_the_year_of_the_read() {
    let w = World::new("feed_cards_year").await;
    let grant = Report {
        passage: "Applications for the Riverside Grant open on 1 February 2027 at 9:00.".to_owned(),
        ..example("grant-city")
    };
    let first = w.reported_for("owner", &grant).await;
    w.say(Signal::Hide, Target::Item, &w.card_of(first).await.id)
        .await;
    let later = Report {
        agent: "beta".to_owned(),
        page: "https://blog.example.net/money".to_owned(),
        ..grant
    };
    let (turn, source) = w.reads("owner", &later).await;
    run(
        &w.o,
        "UPDATE memory.sources SET read_at = read_at + interval '1 year' WHERE source_id = $1",
        &[&source],
    )
    .await;
    let second = w.added("beta", turn, source, &later.proposal()).await;
    assert_eq!(w.shown().await, BTreeSet::new());
    assert_eq!(
        reports(&w.card_of(first).await),
        BTreeSet::from([first, second])
    );
}

#[tokio::test]
async fn a_signal_reaches_a_new_report_only_through_a_card_it_covers_whole() {
    let w = World::new("feed_cards_partly").await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let priced = w.harbor("beta", "priced", PRICED).await;
    let id = w.card_of(short).await.id;
    for signal in [Signal::Read, Signal::Hide] {
        w.say(signal, Target::Item, &id).await;
    }
    let dearer = w.harbor("alpha", "dearer", DEARER).await;
    assert!(w.withdraw(None, priced).await);
    // The new price shares a card with a report the person read, but they have not read the price.
    let card = w.card_of(dearer).await;
    assert_eq!(reports(&card), BTreeSet::from([short, dearer]));
    assert!(!card.state.read && !card.state.hidden);
    let more = w
        .harbor(
            "beta",
            "more",
            "Harbor Festival, 5 March 2027 at 19:00, tickets 60,000 won, 800 seats.",
        )
        .await;
    assert!(w.withdraw(None, dearer).await);
    assert_eq!(w.shown().await, BTreeSet::from([short, more]));
}

#[tokio::test]
async fn the_id_of_another_persons_withdrawn_report_opens_nothing() {
    let w = World::new("feed_cards_gone").await;
    let second = second_person(&w).await;
    let short = w.harbor("alpha", "short", SHORT).await;
    let theirs = w
        .reported_for(&second, &harbor("beta", "priced", PRICED))
        .await;
    let key: String = one(
        &w.o,
        "SELECT card FROM memory.feed_contributions WHERE contribution_id = $1",
        &[&theirs],
    )
    .await;
    assert_eq!(w.withdraw_key(&key).await, 1);
    assert_eq!(w.card(&key).await, None);
    // The reader's own withdrawn report does open the card.
    let mine = w.harbor("beta", "priced", PRICED).await;
    assert!(w.withdraw(None, mine).await);
    assert_eq!(
        reports(&w.card(&key).await.unwrap()),
        BTreeSet::from([short])
    );
}

#[tokio::test]
async fn another_sites_copy_of_the_old_words_does_not_hide_that_the_page_changed() {
    let w = World::new("feed_cards_copied").await;
    let first = w.reported_from(venue("alpha", SHORT, SHORT)).await;
    let copy = w.harbor("beta", "copy", SHORT).await;
    let id = w.card_of(first).await.id;
    w.say(Signal::Hide, Target::Item, &id).await;
    // Beside the copy alone this would only say more. The venue's own page had no price before.
    let priced = w.reported_from(venue("beta", PRICED, PRICED)).await;
    assert_eq!(
        reports(&w.card_of(first).await),
        BTreeSet::from([first, copy])
    );
    assert_eq!(w.shown().await, BTreeSet::from([priced]));
}

const MAIN: &str = "Harbor Festival opens on 5 March 2027 at 19:00 in the main hall.";
const EAST: &str = "Harbor Festival opens on 5 March 2027 at 19:00 in the east hall.";

#[tokio::test]
async fn a_page_that_returns_to_its_first_words_is_shown_again_once() {
    let w = World::new("feed_cards_back").await;
    let dear = "Harbor Festival opens on 5 March 2027 at 19:00. Tickets cost 60,000 won.";
    let cheap = "Harbor Festival opens on 5 March 2027 at 19:00. Tickets cost 55,000 won.";
    let mut wrong = Vec::new();
    for (n, (first, then)) in [(MAIN, EAST), (cheap, dear)].into_iter().enumerate() {
        for (m, back) in ["alpha", "beta"].into_iter().enumerate() {
            let read = async |agent: &str, passage: &str| {
                let (mut report, page) = venue(agent, passage, passage);
                report.page = format!("https://harbor{n}{m}.example.com/");
                report.event = "Harbor Festival".to_owned();
                w.reported_from((report, page)).await
            };
            read("alpha", first).await;
            w.hide_all().await;
            read("alpha", then).await;
            w.hide_all().await;
            let again = read(back, first).await;
            let shown = w.shown().await;
            if !shown.contains(&again) {
                wrong.push(format!("{first} by {back}: {shown:?}"));
            }
            // It shows the words the page has now, unread.
            let card = w.card_of(again).await;
            if card.reports[0].passage != first || card.state.read {
                wrong.push(format!("{first} by {back}: {:?}", card.reports[0].passage));
            }
            w.hide_all().await;
            for agent in ["alpha", "beta", "alpha"] {
                read(agent, first).await;
            }
            let shown = w.shown().await;
            if !shown.is_empty() {
                wrong.push(format!("{first} unchanged after {back}: {shown:?}"));
            }
            w.hide_all().await;
            // Nobody would meet the next page's reports beside these.
            run(&w.o, "UPDATE memory.feed_contributions SET withdrawn_at = now(), withdrawn_by = 'person' WHERE withdrawn_at IS NULL", &[]).await;
            run(&w.o, "DELETE FROM memory.feed_signal_parts", &[]).await;
            run(&w.o, "DELETE FROM memory.feed_feedback", &[]).await;
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_page_that_now_says_what_another_site_said_first_is_shown_again() {
    let w = World::new("feed_cards_said_first").await;
    let first = w.reported_from(venue("alpha", MAIN, MAIN)).await;
    w.say(Signal::Read, Target::Item, &w.card_of(first).await.id)
        .await;
    w.hide_all().await;
    let site = w.harbor("beta", "paper", EAST).await;
    assert_eq!(w.shown().await, BTreeSet::new());
    let page = w.reported_from(venue("alpha", EAST, EAST)).await;
    assert_eq!(w.shown().await, BTreeSet::from([first, site, page]));
    assert!(!w.card_of(page).await.state.read);
}

#[tokio::test]
async fn every_quote_of_a_changed_page_is_news_also_the_second() {
    let w = World::new("feed_cards_two_quotes").await;
    let first = w.reported_from(venue("alpha", MAIN, MAIN)).await;
    w.hide_all().await;
    // One read of the new page brings two reports, and only the second belongs on the hidden card.
    let lost = "The Harbor Festival on 5 March 2027 at 19:00 has lost its headliner.";
    let page = format!("{lost}\n{EAST}");
    let (mut changed, page) = venue("alpha", lost, &page);
    changed.change = Change::Changed;
    let turn = w.turn("alpha", "owner").await;
    let source = w
        .keep(Read {
            agent: "alpha",
            holder: "owner",
            turn,
            tool: "read",
            kind: "web_page",
            origin: VENUE,
            body: Some(&page),
            published: None,
        })
        .await;
    let changed = w.taken(&changed, turn, source).await;
    let moved = w.taken(&venue("alpha", EAST, "").0, turn, source).await;
    assert_eq!(w.shown().await, BTreeSet::from([first, changed, moved]));
}

#[tokio::test]
async fn a_report_of_an_older_read_is_news_only_if_no_known_page_says_it() {
    let w = World::new("feed_cards_late").await;
    let late = async |passage: &str| {
        let report = venue("beta", passage, "").0;
        let (turn, source) = w.reads("owner", &report).await;
        run(
            &w.o,
            "UPDATE memory.sources SET read_at = read_at - interval '1 hour' WHERE source_id = $1",
            &[&source],
        )
        .await;
        w.taken(&report, turn, source).await
    };
    w.reported_from(venue("alpha", MAIN, MAIN)).await;
    w.hide_all().await;
    w.reported_from(venue("alpha", EAST, EAST)).await;
    w.hide_all().await;
    late(MAIN).await;
    assert_eq!(w.shown().await, BTreeSet::new());
    let west = late("Harbor Festival opens on 5 March 2027 at 19:00 in the west hall.").await;
    assert!(w.shown().await.contains(&west));
}

#[tokio::test]
async fn news_on_one_half_of_a_joined_card_shows_the_card_again() {
    let w = World::new("feed_cards_joined_news").await;
    let first = w.reported_from(venue("alpha", MAIN, MAIN)).await;
    let food = w.reported("food-festival").await;
    let (id, other) = (w.card_of(first).await.id, w.card_of(food).await.id);
    let join = w.join(&id, &other).await.unwrap();
    w.hide_all().await;
    let moved = w.reported_from(venue("alpha", EAST, EAST)).await;
    assert_eq!(w.shown().await, BTreeSet::from([first, food, moved]));
    w.hide_all().await;
    w.undo(join.correction).await.unwrap();
    assert_eq!(w.shown().await, BTreeSet::new());
}

#[tokio::test]
async fn an_unchanged_page_stays_hidden_when_two_agents_quote_more_and_less_of_it() {
    let w = World::new("feed_cards_in_turn").await;
    let longer = format!("{MAIN} Doors open early.");
    w.reported_from(venue("alpha", MAIN, MAIN)).await;
    w.hide_all().await;
    // The page has got a line. It is news once.
    w.reported_from(venue("beta", &longer, &longer)).await;
    assert_eq!(w.shown().await.len(), 2);
    w.hide_all().await;
    for (agent, passage) in [("alpha", MAIN), ("beta", &longer), ("alpha", MAIN)] {
        w.reported_from(venue(agent, passage, &longer)).await;
        assert_eq!(w.shown().await, BTreeSet::new(), "{agent}");
    }
}

#[tokio::test]
async fn a_report_without_the_day_does_not_join_another_year_that_no_passage_names() {
    let w = World::new("feed_cards_next_year").await;
    let words = "Harbor Festival opens on 5 March at 19:00.";
    let first = w
        .reported_from(venue("alpha", words, &format!("2027\n\n{words}")))
        .await;
    w.hide_all().await;
    let (mut report, _) = venue("beta", words, "");
    report.event_on = None;
    let (turn, source) = w.reads("owner", &report).await;
    run(
        &w.o,
        "UPDATE memory.sources SET read_at = '2028-01-10' WHERE source_id = $1",
        &[&source],
    )
    .await;
    let next = w.taken(&report, turn, source).await;
    let card = w.card_of(next).await;
    assert_eq!(reports(&card), BTreeSet::from([next]));
    assert!(!card.state.hidden);
    assert!(card.linked[0].unsure);
    assert!(w.card_of(first).await.state.hidden);
}

#[tokio::test]
async fn two_hidden_halves_are_one_hidden_card_after_the_split_is_undone() {
    let w = World::new("feed_cards_undone_split").await;
    let main = w.harbor("alpha", "main", MAIN).await;
    let east = w.harbor("beta", "east", EAST).await;
    let id = w.card_of(main).await.id;
    let split = w.split(&id, &[east]).await.unwrap();
    w.hide_all().await;
    // It follows the split, and the hide covers it too.
    w.harbor("alpha", "copy", EAST).await;
    assert_eq!(w.shown().await, BTreeSet::new());
    w.undo(split.correction).await.unwrap();
    assert_eq!(w.shown().await, BTreeSet::new());

    // Of two reports of the same words, hiding the one split out says nothing of the other.
    let food = w.reported("food-festival").await;
    let mut copy = example("food-festival");
    copy.agent = "alpha".to_owned();
    let copy = w.reported_for("owner", &copy).await;
    let split = w.split(&w.card_of(food).await.id, &[copy]).await.unwrap();
    w.say(Signal::Hide, Target::Item, &split.card).await;
    assert_eq!(w.shown().await, BTreeSet::from([food]));
}

#[tokio::test]
async fn a_read_moves_only_the_agents_own_report_and_forgetting_leaves_nothing_of_a_page() {
    let w = World::new("feed_cards_read_again").await;
    let second = second_person(&w).await;
    let first = w.reported_from(venue("alpha", MAIN, MAIN)).await;
    w.hide_all().await;
    w.reported_from(venue("beta", EAST, EAST)).await;
    w.hide_all().await;
    let report = venue("alpha", MAIN, MAIN).0;
    let (_, mine) = w.reads("owner", &report).await;
    let (_, for_second) = w.reads(&second, &report).await;
    let betas = Report {
        agent: "beta".to_owned(),
        ..report
    };
    let (_, betas) = w.reads("owner", &betas).await;
    let again = async |agent: &str, holder: &str, source: i64| {
        w.store
            .scoped(&AgentId::new(agent), async |tx| {
                tx.execute("SELECT set_config('lina.holder', $1, true)", &[&holder])
                    .await?;
                tx.execute("SELECT memory.feed_read_again($1, $2)", &[&first, &source])
                    .await
                    .map_err(StoreError::from)
            })
            .await
            .unwrap();
    };
    let moved = "SELECT count(*) FROM memory.feed_contributions WHERE card_source IS NOT NULL";
    for (agent, holder, source) in [
        ("beta", "owner", betas),
        ("beta", "owner", mine),
        ("alpha", "owner", betas),
        ("alpha", "owner", for_second),
        ("alpha", second.as_str(), for_second),
        ("alpha", second.as_str(), mine),
    ] {
        again(agent, holder, source).await;
        assert_eq!(count_of(&w.o, moved, &[]).await, 0, "{agent} {holder}");
        assert_eq!(w.shown().await, BTreeSet::new());
    }
    w.as_reader("owner", async |tx| {
        tx.execute("SELECT memory.feed_read_again($1, $2)", &[&first, &mine])
            .await
            .map_err(StoreError::from)
    })
    .await;
    assert_eq!(count_of(&w.o, moved, &[]).await, 0);
    again("alpha", "owner", mine).await;
    assert_eq!(count_of(&w.o, moved, &[]).await, 1);
    assert!(w.shown().await.contains(&first));

    // The later read is forgotten: the report is again as its first read left it.
    let delete = "DELETE FROM memory.sources WHERE source_id = $1";
    run(&w.o, delete, &[&mine]).await;
    let as_made = "SELECT count(*) FROM memory.feed_contributions WHERE card_source IS NULL AND card_read_at = read_at";
    assert_eq!(count_of(&w.o, as_made, &[]).await, 2);
    // Then the page itself.
    let page = "SELECT source_id FROM memory.feed_contributions WHERE contribution_id = $1";
    let page: i64 = one(&w.o, page, &[&first]).await;
    let figures = "SELECT count(*) FROM memory.feed_page_figures WHERE source_id = $1";
    assert_eq!(count_of(&w.o, figures, &[&page]).await, 1);
    run(&w.o, delete, &[&page]).await;
    assert_eq!(count_of(&w.o, figures, &[&page]).await, 0);
    assert_eq!(
        count_of(&w.o, "SELECT count(*) FROM memory.feed_page_figures", &[]).await,
        1
    );
}

impl World {
    /// *agent* reads *page* of *event* once and reports each of *passages* from it, in that order.
    async fn quotes(&self, agent: &str, event: &str, page: &str, passages: &[&str]) -> Vec<i64> {
        let of = |passage: &str| Report {
            page: format!("https://{}.example.com/", event.replace(' ', "-")),
            event: event.to_owned(),
            title: event.to_owned(),
            ..harbor(agent, "own", passage)
        };
        let turn = self.turn(agent, "owner").await;
        let source = self
            .keep(Read {
                agent,
                holder: "owner",
                turn,
                tool: "read",
                kind: "web_page",
                origin: &of("").page,
                body: Some(page),
                published: None,
            })
            .await;
        let mut made = Vec::new();
        for passage in passages {
            made.push(self.taken(&of(passage), turn, source).await);
        }
        made
    }
}

#[tokio::test]
async fn a_new_line_is_news_also_when_its_agent_first_repeats_the_old_line_of_the_page() {
    let w = World::new("feed_cards_old_line_first").await;
    let mut wrong = Vec::new();
    for (event, agent, old_first, reads_before) in [
        ("Harbor Festival", "alpha", true, 0),
        ("Canal Festival", "beta", true, 0),
        ("River Festival", "alpha", false, 0),
        // Two reads of the changed page bring only the old line.
        ("Bridge Festival", "alpha", true, 2),
    ] {
        let old = format!("{event} opens on 5 March 2027 at 19:00 in the main hall.");
        let new = format!("The {event} on 5 March 2027 at 19:00 has lost its headliner.");
        let page = format!("{old}\n{new}");
        w.quotes("alpha", event, &old, &[&old]).await;
        w.hide_all().await;
        for _ in 0..reads_before {
            w.quotes("alpha", event, &page, &[&old]).await;
        }
        let both = if old_first {
            [&*old, &*new]
        } else {
            [&*new, &*old]
        };
        let made = w.quotes(agent, event, &page, &both).await;
        if !w.shown().await.contains(&made[usize::from(old_first)]) {
            wrong.push(format!("{event}: the new line is hidden"));
        }
        w.hide_all().await;
        for agent in ["beta", "alpha"] {
            w.quotes(agent, event, &page, &both).await;
            if !w.shown().await.is_empty() {
                wrong.push(format!("{event}: unchanged, shown to {agent}"));
            }
            w.hide_all().await;
        }
    }

    // Beta read the page with both lines. It has not changed since, so its second line is no news from alpha.
    let old = "Garden Festival opens on 5 March 2027 at 19:00 in the main hall.";
    let new = "The Garden Festival on 5 March 2027 at 19:00 has lost its headliner.";
    let page = format!("{old}\n{new}");
    w.quotes("alpha", "Garden Festival", old, &[old]).await;
    w.quotes("beta", "Garden Festival", &page, &[old]).await;
    w.hide_all().await;
    w.quotes("alpha", "Garden Festival", &page, &[old, new])
        .await;
    if !w.shown().await.is_empty() {
        wrong.push("Garden Festival: beta's read had the line".to_owned());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_page_with_other_spacing_or_quote_marks_stays_hidden_in_every_round() {
    let w = World::new("feed_cards_spacing").await;
    let mut wrong = Vec::new();
    for (event, from, to) in [
        ("Harbor Festival", "", ""),
        ("Canal Festival", " in the", "\nin the"),
        ("River Festival", " in the", "  in the"),
        ("Bridge Festival", " in the", "\u{a0}in the"),
        ("Garden Festival", "owner's", "owner\u{2019}s"),
    ] {
        let first = format!("{event} opens on 5 March 2027 at 19:00 in the owner's hall.");
        let page = first.replace(from, to);
        w.quotes("alpha", event, &first, &[&first]).await;
        w.hide_all().await;
        // From here on the page never changes.
        for round in 1..=2 {
            for agent in ["beta", "alpha"] {
                w.quotes(agent, event, &page, &[&page]).await;
                if !w.shown().await.is_empty() {
                    wrong.push(format!("{to:?}: shown in round {round} of {agent}"));
                }
                w.hide_all().await;
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn forgetting_the_message_of_a_read_leaves_none_of_its_words_in_the_feed() {
    let w = World::new("feed_cards_forget_message").await;
    let words = "Harbor Festival opens on 5 March 2027 at 19:00 on the quayside stage.";
    let page = format!("{words} Booking code 44719302.");
    let first = w.reported_from(venue("alpha", words, &page)).await;
    let copy = w.harbor("beta", "copy", SHORT).await;
    w.hide_all().await;
    w.reported_from(venue("alpha", words, &page)).await;
    assert_eq!(
        reports(&w.card_of(first).await),
        BTreeSet::from([first, copy])
    );
    let mut kept = Vec::new();
    for table in [
        "feed_contributions",
        "feed_page_figures",
        "feed_signal_parts",
        "feed_feedback",
        "sources",
        "spans",
    ] {
        kept.push(format!("SELECT t::text AS row FROM memory.{table} AS t"));
    }
    let kept = format!(
        "SELECT count(*) FROM ({}) AS k WHERE row ~ 'quayside|44719302'",
        kept.join(" UNION ALL ")
    );
    // The report, the figures of its page and the two reads.
    assert_eq!(count_of(&w.o, &kept, &[]).await, 4);

    let alpha = agent(&w.db, "alpha").await;
    let order = w.order().await;
    let forget = async |read: &str| {
        let message = format!(
            "SELECT m.uid FROM talk.messages AS m JOIN memory.sources AS s USING (message_id)
             JOIN memory.feed_contributions AS f ON f.{read} = s.source_id WHERE f.contribution_id = $1"
        );
        let uid: String = one(&w.o, &message, &[&first]).await;
        assert_eq!(
            one::<String>(&alpha, FORGET, &[&uid, &order]).await,
            "forgotten"
        );
    };
    forget("card_source").await;
    let as_made = "SELECT count(*) FROM memory.feed_contributions WHERE card_source IS NULL AND card_read_at = read_at";
    assert_eq!(count_of(&w.o, as_made, &[]).await, 2);
    assert_eq!(count_of(&w.o, &kept, &[]).await, 3);
    forget("source_id").await;
    assert_eq!(count_of(&w.o, &kept, &[]).await, 0);
    assert_eq!(reports(&w.card_of(copy).await), BTreeSet::from([copy]));
    assert_eq!(w.shown().await, BTreeSet::new());
}
