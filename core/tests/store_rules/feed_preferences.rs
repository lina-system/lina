//! What a person follows in their feed and their feedback on it (migration 0443, lina#815): the person's rows only, one
//! rule for contradictory signals, nothing disclosed to an agent that does not check it, and no publication after a
//! change made while a check is in flight. Item ids are samples: feed_cards.rs has the cards.

use std::time::Duration;

use lina_core::memory::feed::preferences::{
    self as feed, Action, Effect, FeedbackChange, Follow, Interval, Names, Refused, Signal, State,
    Subject, Target, TargetState, Verdict,
};
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use crate::*;

const AGENTS: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model')";

fn names() -> Names {
    ["alpha", "beta"]
        .map(|id| (id.to_owned(), id.to_owned()))
        .into()
}

async fn as_person<R>(
    s: &Store,
    holder: &str,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    s.shared(async |tx| {
        tx.execute("SELECT set_config('lina.holder', $1, true)", &[&holder])
            .await?;
        work(tx).await
    })
    .await
    .unwrap()
}

async fn follow(s: &Store, kind: Subject, subject: &str, agents: &[&str]) -> Follow {
    let agents: Vec<String> = agents.iter().map(|a| (*a).to_owned()).collect();
    as_person(s, "owner", async |tx| {
        feed::follow(
            tx,
            Uuid::new_v4(),
            kind,
            subject,
            &agents,
            Interval::Default,
            &names(),
        )
        .await
    })
    .await
    .unwrap()
    .follow
}

async fn say(s: &Store, signal: Signal, kind: Target, target: &str) -> FeedbackChange {
    as_person(s, "owner", async |tx| {
        feed::signal(tx, Uuid::new_v4(), signal, kind, target).await
    })
    .await
    .unwrap()
}

async fn take_back(s: &Store, id: i64) -> FeedbackChange {
    as_person(s, "owner", async |tx| {
        feed::undo(tx, Uuid::new_v4(), id).await
    })
    .await
    .unwrap()
}

async fn item(s: &Store, id: &str) -> TargetState {
    as_person(s, "owner", async |tx| {
        feed::item_states(tx, &[id.to_owned()]).await
    })
    .await[0]
        .1
}

async fn due(s: &Store, agent: &str) -> Vec<String> {
    s.scoped(&AgentId::new(agent), async |tx| feed::checks(tx).await)
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.subject)
        .collect()
}

async fn excluded(s: &Store, agent: &str, topics: &[&str], sources: &[&str]) -> bool {
    let own = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let (topics, sources) = (own(topics), own(sources));
    s.scoped(&AgentId::new(agent), async |tx| {
        feed::excluded(tx, &topics, &sources).await
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_follow_starts_from_nothing_and_is_edited_paused_resumed_and_removed_once_per_request() {
    let (db, o) = open_owner("feed_follow_life").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let empty = as_person(&s, "owner", async |tx| feed::settings(tx).await).await;
    assert_eq!((empty.revision, empty.follows.len()), (0, 0));
    assert!(empty.feedback.is_empty());

    let request = Uuid::new_v4();
    let alpha = ["alpha".to_owned()];
    let add = async |request: Uuid, subject: &str, interval: Interval| {
        as_person(&s, "owner", async |tx| {
            feed::follow(
                tx,
                request,
                Subject::Topic,
                subject,
                &alpha,
                interval,
                &names(),
            )
            .await
        })
        .await
    };
    let added = add(request, "City  Marathon", Interval::Default)
        .await
        .unwrap();
    assert_eq!(added.effect, Effect::Added);
    assert_eq!(
        (added.follow.check_minutes, added.follow.interval_chosen),
        (empty.default_check_minutes, false)
    );
    // A retry gets the first answer; another change may not reuse its id.
    assert_eq!(
        add(request, "City  Marathon", Interval::Default).await,
        Ok(added.clone())
    );
    assert_eq!(
        add(request, "Chess", Interval::Default).await,
        Err(Refused::RequestReused)
    );
    assert!(matches!(
        add(Uuid::new_v4(), "city marathon", Interval::Default).await,
        Err(Refused::AlreadyFollowed(held)) if held.id == added.follow.id
    ));
    assert_eq!(
        add(Uuid::new_v4(), "Chess", Interval::Minutes(14)).await,
        Err(Refused::TooOften)
    );

    let id = added.follow.id;
    let change = async |request: Uuid, revision: i64, action: Action<'_>| {
        as_person(&s, "owner", async |tx| {
            feed::change(tx, request, id, revision, action, &names()).await
        })
        .await
    };
    let both = ["beta".to_owned(), "alpha".to_owned()];
    let edited = change(
        Uuid::new_v4(),
        1,
        Action::Edit {
            agents: Some(&both),
            interval: Some(Interval::Minutes(15)),
        },
    )
    .await
    .unwrap()
    .follow;
    assert_eq!(edited.agents, ["alpha", "beta"]);
    assert_eq!((edited.check_minutes, edited.revision), (15, 2));
    assert!(matches!(
        change(Uuid::new_v4(), 1, Action::Pause).await,
        Err(Refused::Stale(now)) if *now == edited
    ));

    let pausing = Uuid::new_v4();
    let paused = change(pausing, 2, Action::Pause).await.unwrap();
    assert_eq!(paused.follow.state, State::Paused);
    assert_eq!(change(pausing, 2, Action::Pause).await, Ok(paused));
    assert!(due(&s, "beta").await.is_empty());
    change(Uuid::new_v4(), 3, Action::Resume).await.unwrap();
    assert_eq!(due(&s, "beta").await, ["City  Marathon"]);

    let kept = as_person(&s, "owner", async |tx| feed::settings(tx).await).await;
    assert_eq!((kept.revision, kept.follows[0].revision), (4, 4));
    change(Uuid::new_v4(), 4, Action::Remove).await.unwrap();
    assert_eq!(
        change(Uuid::new_v4(), 5, Action::Resume).await,
        Err(Refused::UnknownFollow)
    );
    let after = as_person(&s, "owner", async |tx| feed::settings(tx).await).await;
    assert_eq!((after.revision, after.follows.len()), (5, 0));
}

#[tokio::test]
async fn each_signal_has_its_own_effect_and_its_undo_restores_what_held_before() {
    let (db, o) = open_owner("feed_signals").await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let none = TargetState::default();
    let cases = [
        (
            Signal::Read,
            Target::Item,
            TargetState { read: true, ..none },
        ),
        (
            Signal::Save,
            Target::Item,
            TargetState {
                saved: true,
                ..none
            },
        ),
        (
            Signal::Hide,
            Target::Item,
            TargetState {
                hidden: true,
                ..none
            },
        ),
        (
            Signal::Fewer,
            Target::Item,
            TargetState {
                fewer: true,
                ..none
            },
        ),
        (
            Signal::Fewer,
            Target::Topic,
            TargetState {
                fewer: true,
                ..none
            },
        ),
        (
            Signal::Exclude,
            Target::Topic,
            TargetState {
                excluded: true,
                ..none
            },
        ),
        (
            Signal::Exclude,
            Target::Source,
            TargetState {
                excluded: true,
                ..none
            },
        ),
    ];
    for (signal, kind, want) in cases {
        let given = say(&s, signal, kind, "sample-1").await;
        assert_eq!(given.state, want, "{signal:?} {kind:?}");
        let undone = take_back(&s, given.feedback.id).await;
        assert_eq!(undone.state, none, "undo of {signal:?} {kind:?}");
        assert!(take_back(&s, given.feedback.id).await.repeated);
    }
    for (signal, kind) in [
        (Signal::Exclude, Target::Item),
        (Signal::Hide, Target::Topic),
    ] {
        let refused = as_person(&s, "owner", async |tx| {
            feed::signal(tx, Uuid::new_v4(), signal, kind, "sample-1").await
        })
        .await;
        assert_eq!(refused, Err(Refused::WrongTarget));
    }

    // Hiding wins over saving in either order, and a repeat is undone by one undo.
    say(&s, Signal::Read, Target::Item, "sample-2").await;
    let hide = say(&s, Signal::Hide, Target::Item, "sample-2").await;
    let again = say(&s, Signal::Hide, Target::Item, "sample-2").await;
    assert_eq!(
        (again.repeated, again.feedback.id),
        (true, hide.feedback.id)
    );
    let save = say(&s, Signal::Save, Target::Item, "sample-2").await;
    assert!(save.state.hidden && save.state.saved);
    assert!(save.explanation().contains("stays hidden"));
    let shown = TargetState {
        read: true,
        saved: true,
        ..none
    };
    assert_eq!(take_back(&s, hide.feedback.id).await.state, shown);
    assert_eq!(item(&s, "sample-2").await, shown);

    // An exclusion wins over a follow and over fewer, and its undo brings back the follow as it was.
    let held = follow(&s, Subject::Topic, "Chess", &["alpha"]).await;
    say(&s, Signal::Fewer, Target::Topic, "chess").await;
    let out = say(&s, Signal::Exclude, Target::Topic, " CHESS ").await;
    assert!(out.state.excluded && out.state.fewer && out.state.followed);
    assert!(due(&s, "alpha").await.is_empty());
    let back = take_back(&s, out.feedback.id).await;
    assert!(!back.state.excluded && back.state.fewer);
    assert_eq!(due(&s, "alpha").await, ["Chess"]);
    let settings = as_person(&s, "owner", async |tx| feed::settings(tx).await).await;
    assert_eq!(settings.follows, [held]);

    // No signal makes a rule, a permission, a to-do, a goal or a notice.
    assert_eq!(
        count_of(
            &o,
            "SELECT (SELECT count(*) FROM memory.standing_rules) + (SELECT count(*) FROM permissions.call_grants)
                + (SELECT count(*) FROM goals.todos) + (SELECT count(*) FROM goals.goals)
                + (SELECT count(*) FROM talk.notices) + (SELECT count(*) FROM talk.messages)",
            &[]
        )
        .await,
        0
    );
}

#[tokio::test]
async fn an_exclusion_holds_for_every_agent_and_names_no_source_to_one_that_does_not_check_it() {
    let (db, o) = open_owner("feed_agents").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    follow(&s, Subject::Topic, "Chess", &["alpha", "beta"]).await;
    let private = follow(
        &s,
        Subject::Source,
        "https://members.example/club",
        &["beta"],
    )
    .await;
    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;

    // Alpha reads its own follow and nothing of the private source, by table or by function.
    let subjects = "SELECT subject FROM memory.feed_follows ORDER BY subject";
    assert_eq!(query_strs(&alpha, subjects).await, ["Chess"]);
    assert_eq!(
        query_strs(&beta, subjects).await,
        ["Chess", "https://members.example/club"]
    );
    assert_eq!(due(&s, "alpha").await, ["Chess"]);
    let unassigned = s
        .scoped(&AgentId::new("alpha"), async |tx| {
            feed::publish_check(tx, private.id, &[], &[]).await
        })
        .await
        .unwrap();
    assert_eq!(
        (unassigned.verdict, unassigned.follow_revision),
        (Verdict::Unassigned, None)
    );

    let out = say(
        &s,
        Signal::Exclude,
        Target::Source,
        "http://www.members.example/",
    )
    .await;
    for name in ["alpha", "beta"] {
        assert!(excluded(&s, name, &["Chess"], &["https://members.example/club/42"]).await);
        assert!(excluded(&s, name, &[], &["https://members.example:8443/club"]).await);
        assert!(!excluded(&s, name, &["Chess"], &["https://members.example.org/"]).await);
    }
    assert_eq!(due(&s, "beta").await, ["Chess"]);
    assert_eq!(
        count_of(&alpha, "SELECT count(*) FROM memory.feed_feedback", &[]).await,
        0
    );
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT memory.feed_settings_read()";
        "SELECT * FROM memory.feed_item_states(ARRAY['sample-1'])";
        "SELECT memory.feed_standing('owner')";
        "SELECT * FROM memory.feed_requests";
        "SELECT * FROM memory.feed_settings";
        "SELECT memory.feed_follow_add(gen_random_uuid(), 'topic', 'Go', 'Go', ARRAY['alpha'], NULL, ARRAY['alpha'])";
        "SELECT memory.feed_feedback_add(gen_random_uuid(), 'exclude', 'topic', 'Go', 'Go')";
        "UPDATE memory.feed_follows SET agents = ARRAY['alpha']";
        "DELETE FROM memory.feed_feedback";
    }
    take_back(&s, out.feedback.id).await;
    assert!(!excluded(&s, "alpha", &[], &["https://members.example/club/42"]).await);
}

#[tokio::test]
async fn an_excluded_address_covers_every_spelling_of_the_addresses_below_it_and_no_other() {
    let (db, o) = open_owner("feed_spellings").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    for (given, asked, covered) in [
        ("example.com", "https://EXAMPLE.com:8443/news", true),
        ("example.com", "https://example.com./news", true),
        ("example.com", "https://ex%61mple.com/news", true),
        ("example.com", "https://\u{ff45}xample.com/news", true),
        ("example.com", "https://example.com\\@example.org/", true),
        ("https://example.com.", "https://example.com/news", true),
        ("https://example.com:443/", "https://example.com/news", true),
        (
            "\u{a0}https://example.com",
            "https://example.com/news",
            true,
        ),
        (
            "https://example.com\u{a0}",
            "https://example.com/news",
            true,
        ),
        ("example.com/club", "https://example.com:443/club/42", true),
        ("example.com/club", "https://example.com:8443/club/42", true),
        (
            "example.com/club",
            "https://example.com/cl%75b?page=2",
            true,
        ),
        (
            "example.com/club/",
            "https://example.com/news/../club#top",
            true,
        ),
        ("example.com/club", "https://example.com/clubs", false),
        ("example.com/club", "https://example.com/", false),
        ("example.com", "https://news.example.com/", false),
        ("example.com", "https://example.com.example.org/", false),
        ("example.com", "https://example.com@example.org/", false),
        ("example.com:8443", "https://example.com:8443/news", true),
        ("example.com:8443", "https://example.com/news", false),
        ("example.com:80", "http://example.com/news", true),
        (
            "example.com/소식",
            "https://example.com/%ec%86%8c%ec%8b%9d/1",
            true,
        ),
        ("example.com/@club", "https://example.com/@club/42", true),
        ("example.com/app", "https://example.com/app#/club", true),
        ("example.com/#/club", "https://example.com/#/club/42", true),
        ("example.com/#/club", "https://example.com/#/news", false),
        ("example.com/#/club", "https://example.com/news", false),
    ] {
        let out = say(&s, Signal::Exclude, Target::Source, given).await;
        assert_eq!(
            excluded(&s, "alpha", &[], &[asked]).await,
            covered,
            "{given:?} covers {asked:?}"
        );
        take_back(&s, out.feedback.id).await;
    }
    // A page may write any escape in its address, also one the store cannot hold.
    let out = say(&s, Signal::Exclude, Target::Source, "example.com/%00").await;
    assert!(excluded(&s, "alpha", &[], &["https://example.com/%00/a"]).await);
    take_back(&s, out.feedback.id).await;
}

#[tokio::test]
async fn a_source_named_in_words_keeps_what_follows_a_number_sign() {
    let (db, o) = open_owner("feed_number_sign").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    follow(&s, Subject::Source, "C# Digest", &["alpha"]).await;
    follow(&s, Subject::Source, "C# Weekly", &["alpha"]).await;
    say(&s, Signal::Exclude, Target::Source, "c#  weekly").await;
    assert_eq!(due(&s, "alpha").await, ["C# Digest"]);
    for (kind, name) in [
        (Target::Source, "/#top"),
        (Target::Source, "https:///#section"),
        (Target::Source, "https://"),
        (Target::Topic, "#"),
    ] {
        let refused = as_person(&s, "owner", async |tx| {
            feed::signal(tx, Uuid::new_v4(), Signal::Exclude, kind, name).await
        })
        .await;
        assert_eq!(refused, Err(Refused::Name), "{name}");
    }
}

#[tokio::test]
async fn an_exclusion_and_its_undo_name_the_follows_they_stop_and_start() {
    let (db, o) = open_owner("feed_stopped").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let (club, news) = ("https://example.com/club", "https://example.com/news");
    follow(&s, Subject::Source, club, &["alpha"]).await;
    follow(&s, Subject::Source, news, &["beta"]).await;
    follow(&s, Subject::Source, "https://example.org", &["beta"]).await;
    let site = say(&s, Signal::Exclude, Target::Source, "example.com").await;
    let said = site.explanation();
    assert!(said.contains(club) && said.contains(news), "{said}");
    assert!(!said.contains("example.org"), "{said}");
    let part = say(&s, Signal::Exclude, Target::Source, "example.com/club").await;
    assert!(part.state.followed && part.stops.is_empty());

    // The club stays excluded on its own, so only the news starts again.
    let said = take_back(&s, site.feedback.id).await.explanation();
    assert!(said.contains(news) && !said.contains(club), "{said}");
    assert_eq!(due(&s, "alpha").await, [""; 0]);
    assert_eq!(due(&s, "beta").await, [news, "https://example.org"]);
}

/// Every wrong answer of a test, so that one run shows them all.
#[derive(Default)]
struct Wrong(Vec<String>);

impl Wrong {
    fn names(&mut self, case: &str, said: &str, facts: &[&str]) {
        for fact in facts.iter().filter(|fact| !said.contains(**fact)) {
            self.0.push(format!("{case}: {fact:?} is not in {said:?}"));
        }
    }

    fn lists(&mut self, case: &str, stops: &[String], want: &[&str]) {
        if stops != want {
            self.0.push(format!("{case}: {stops:?}, not {want:?}"));
        }
    }

    fn none(self) {
        assert!(self.0.is_empty(), "{:#?}", self.0);
    }
}

const CLUB: &str = "https://example.com/club";
const SITE: &str = "\"example.com\"";

async fn pause(s: &Store, held: &Follow) {
    as_person(s, "owner", async |tx| {
        feed::change(
            tx,
            Uuid::new_v4(),
            held.id,
            held.revision,
            Action::Pause,
            &names(),
        )
        .await
    })
    .await
    .unwrap();
}

async fn explained(s: &Store, names: &Names) -> String {
    let held = as_person(s, "owner", async |tx| feed::settings(tx).await).await;
    held.follows[0].explanation(names)
}

#[tokio::test]
async fn an_explanation_names_every_step_that_a_stopped_follow_waits_for() {
    let (db, o) = open_owner("feed_steps").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let mut wrong = Wrong::default();
    let retired: Names = [("beta".to_owned(), "beta".to_owned())].into();
    let club = follow(&s, Subject::Source, CLUB, &["alpha"]).await;

    let site = say(&s, Signal::Exclude, Target::Source, "example.com").await;
    let said = explained(&s, &names()).await;
    wrong.names("a wider exclusion", &said, &[SITE, "alpha"]);
    let said = explained(&s, &retired).await;
    wrong.names("retired and excluded", &said, &[SITE, "another agent"]);
    let fewer = say(&s, Signal::Fewer, Target::Source, CLUB).await;
    wrong.names("fewer of an excluded source", &fewer.explanation(), &[SITE]);
    let both = say(&s, Signal::Exclude, Target::Source, CLUB).await;
    wrong.names("a second exclusion", &both.explanation(), &[SITE]);
    let said = explained(&s, &names()).await;
    wrong.names(
        "two exclusions",
        &said,
        &[SITE, "and \"https://example.com/club\""],
    );
    let one = take_back(&s, both.feedback.id).await;
    wrong.names("the undo of one of two", &one.explanation(), &[SITE]);
    take_back(&s, site.feedback.id).await;

    pause(&s, &club).await;
    let said = explained(&s, &retired).await;
    wrong.names("retired and paused", &said, &["resume", "another agent"]);
    let out = say(&s, Signal::Exclude, Target::Source, CLUB).await;
    wrong.names("paused, then excluded", &out.explanation(), &["resume"]);
    let said = explained(&s, &names()).await;
    wrong.names("paused and excluded", &said, &["resume", "exclusion"]);
    let back = take_back(&s, out.feedback.id).await;
    wrong.names(
        "the undo for a paused follow",
        &back.explanation(),
        &["resume"],
    );
    wrong.none();
}

#[tokio::test]
async fn an_exclusion_lists_only_the_follows_it_changes() {
    let (db, o) = open_owner("feed_changes").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let mut wrong = Wrong::default();
    let club = follow(&s, Subject::Source, CLUB, &["alpha"]).await;
    let site = async || say(&s, Signal::Exclude, Target::Source, "example.com").await;

    let out = site().await;
    wrong.lists("a new exclusion", &out.stops, &[CLUB]);
    wrong.lists("the same again", &site().await.stops, &[]);
    let back = take_back(&s, out.feedback.id).await;
    wrong.lists("its undo", &back.stops, &[CLUB]);
    let back = take_back(&s, out.feedback.id).await;
    wrong.lists("its undo again", &back.stops, &[]);

    let own = say(&s, Signal::Exclude, Target::Source, CLUB).await;
    let out = site().await;
    wrong.lists("a follow excluded before", &out.stops, &[]);
    take_back(&s, out.feedback.id).await;
    take_back(&s, own.feedback.id).await;

    pause(&s, &club).await;
    let out = site().await;
    wrong.lists("a paused follow", &out.stops, &[]);
    let back = take_back(&s, out.feedback.id).await;
    wrong.lists("the undo for a paused follow", &back.stops, &[]);
    wrong.none();
}

#[tokio::test]
async fn an_exclusion_shows_how_its_name_was_understood() {
    let (db, _o) = open_owner("feed_understood").await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let mut wrong = Wrong::default();
    for (given, understood) in [
        ("Node.js", "pages at node.js"),
        (
            "https://www.Example.com:443/Club/",
            "pages at example.com/Club",
        ),
        ("example.com/소식", "pages at example.com/소식"),
        ("Example News", "\"Example News\""),
    ] {
        let out = say(&s, Signal::Exclude, Target::Source, given).await;
        wrong.names(given, &out.explanation(), &[understood]);
        let back = take_back(&s, out.feedback.id).await;
        wrong.names(given, &back.explanation(), &[understood]);
    }
    wrong.none();
}

#[tokio::test]
async fn an_invisible_character_around_a_name_does_not_change_it() {
    let (db, o) = open_owner("feed_invisible").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let mut wrong = Wrong::default();
    for given in [
        "example.com/club\u{200b}",
        "\u{200b}https://example.com/club",
        "\u{feff}https://example.com/club",
        "\u{200e} https://example.com/club \u{2060}\u{200b}",
    ] {
        let out = say(&s, Signal::Exclude, Target::Source, given).await;
        if !excluded(&s, "alpha", &[], &["https://example.com/club/42"]).await {
            wrong.0.push(format!("{given:?} does not cover the club"));
        }
        take_back(&s, out.feedback.id).await;
    }
    say(&s, Signal::Exclude, Target::Topic, "\u{feff}Chess\u{200b}").await;
    if !excluded(&s, "alpha", &["chess"], &[]).await {
        wrong.0.push("the topic".to_owned());
    }
    wrong.none();
    assert!(!excluded(&s, "alpha", &["che\u{200b}ss"], &[]).await);
    let refused = as_person(&s, "owner", async |tx| {
        feed::signal(
            tx,
            Uuid::new_v4(),
            Signal::Exclude,
            Target::Topic,
            "\u{200b}\u{feff}",
        )
        .await
    })
    .await;
    assert_eq!(refused, Err(Refused::Name));
}

#[tokio::test]
async fn every_invisible_character_is_left_out_at_the_ends_of_a_name() {
    let (db, o) = open_owner("feed_every_invisible").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let mut wrong = Wrong::default();
    let chess = follow(&s, Subject::Topic, "Chess", &["alpha"]).await;
    let alpha = ["alpha".to_owned()];
    let ranges = [
        '\u{ad}'..='\u{ad}',
        '\u{34f}'..='\u{34f}',
        '\u{115f}'..='\u{1160}',
        '\u{180e}'..='\u{180e}',
        '\u{200b}'..='\u{200f}',
        '\u{202a}'..='\u{202e}',
        '\u{2060}'..='\u{206f}',
        '\u{2800}'..='\u{2800}',
        '\u{3164}'..='\u{3164}',
        '\u{fe00}'..='\u{fe0f}',
        '\u{feff}'..='\u{feff}',
        '\u{ffa0}'..='\u{ffa0}',
    ];
    for c in ranges.into_iter().flatten() {
        let club = "https://example.com/club/42".to_owned();
        // At the end of an address a variation selector can belong to an emoji, so it names another page.
        let ended = match c {
            '\u{fe00}'..='\u{fe0f}' => format!("https://example.com/club{c}/42"),
            _ => club.clone(),
        };
        for (given, page) in [
            (format!("example.com/club{c}"), &ended),
            (format!("{c}example.com/club"), &club),
            (format!("{c}https://example.com/club"), &club),
        ] {
            let out = say(&s, Signal::Exclude, Target::Source, &given).await;
            if !excluded(&s, "alpha", &[], &[page]).await {
                wrong.0.push(format!("{given:?} does not cover {page:?}"));
            }
            take_back(&s, out.feedback.id).await;
        }
        for given in [format!("Chess{c}"), format!("{c}Chess")] {
            let again = as_person(&s, "owner", async |tx| {
                let request = Uuid::new_v4();
                let every = Interval::Default;
                feed::follow(tx, request, Subject::Topic, &given, &alpha, every, &names()).await
            })
            .await;
            if !matches!(&again, Err(Refused::AlreadyFollowed(held)) if held.id == chess.id) {
                wrong.0.push(format!("{given:?} is a second follow"));
            }
        }
        let alone = format!("{c}{c}");
        let refused = as_person(&s, "owner", async |tx| {
            feed::signal(tx, Uuid::new_v4(), Signal::Exclude, Target::Topic, &alone).await
        })
        .await;
        if refused != Err(Refused::Name) {
            wrong.0.push(format!("{alone:?} is a topic"));
        }
    }
    wrong.none();
}

#[tokio::test]
async fn a_topic_may_be_a_symbol_but_not_punctuation_alone() {
    let (db, o) = open_owner("feed_symbol").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    for name in ["?!", "- -"] {
        let refused = as_person(&s, "owner", async |tx| {
            feed::signal(tx, Uuid::new_v4(), Signal::Exclude, Target::Topic, name).await
        })
        .await;
        assert_eq!(refused, Err(Refused::Name), "{name}");
    }
    follow(&s, Subject::Topic, "\u{26bd}", &["alpha"]).await;
    assert_eq!(due(&s, "alpha").await, ["\u{26bd}"]);
}

#[tokio::test]
async fn a_second_persons_settings_and_feedback_never_mix_with_the_owners() {
    let (db, o) = open_owner("feed_people").await;
    exec(&o, AGENTS).await;
    let pid: i64 = one(
        &o,
        "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
        &[],
    )
    .await;
    let other = format!("roster:{pid}");
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let mine = follow(&s, Subject::Topic, "Chess", &["alpha"]).await;
    let hidden = say(&s, Signal::Hide, Target::Item, "sample-1").await;
    say(&s, Signal::Exclude, Target::Source, "news.example").await;

    let (settings, state, out, undo, pause) = as_person(&s, &other, async |tx| {
        Ok((
            feed::settings(tx).await?,
            feed::item_states(tx, &["sample-1".to_owned()]).await?,
            feed::excluded(tx, &[], &["news.example".to_owned()]).await?,
            feed::undo(tx, Uuid::new_v4(), hidden.feedback.id).await?,
            feed::change(tx, Uuid::new_v4(), mine.id, 1, Action::Pause, &names()).await?,
        ))
    })
    .await;
    assert_eq!((settings.revision, settings.follows.len()), (0, 0));
    assert_eq!((settings.feedback.len(), out), (0, false));
    assert_eq!(state[0].1, TargetState::default());
    assert_eq!(undo, Err(Refused::UnknownFeedback));
    assert_eq!(pause, Err(Refused::UnknownFollow));

    // The tables themselves, for the person and for an agent that acts for them.
    let app = connect(&db.app_dsn()).await;
    run(
        &app,
        "SELECT set_config('lina.holder', $1, false)",
        &[&other],
    )
    .await;
    let rows = "SELECT (SELECT count(*) FROM memory.feed_follows) + (SELECT count(*) FROM memory.feed_feedback)";
    assert_eq!(count_of(&app, rows, &[]).await, 0);
    act_as(&app, "alpha").await;
    assert_eq!(count_of(&app, rows, &[]).await, 0);
    assert_eq!(
        count_of(&app, "SELECT count(*) FROM memory.feed_checks()", &[]).await,
        0
    );

    as_person(&s, &other, async |tx| {
        feed::signal(tx, Uuid::new_v4(), Signal::Exclude, Target::Topic, "Chess").await
    })
    .await
    .unwrap();
    assert_eq!(due(&s, "alpha").await, ["Chess"]);
    assert!(item(&s, "sample-1").await.hidden);
}

/// Returns once the server reports that the session `pid` waits for another session's lock.
async fn until_blocked(o: &Client, pid: i32) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !one::<bool>(o, "SELECT cardinality(pg_blocking_pids($1)) > 0", &[&pid]).await {}
    })
    .await
    .expect("the second session waits for the first");
}

#[tokio::test]
async fn a_change_made_while_a_check_is_in_flight_stops_its_publication() {
    let (db, o) = open_owner("feed_race").await;
    exec(&o, AGENTS).await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let person = connect(&db.app_dsn()).await;
    let checker = agent(&db, "alpha").await;
    let (person_pid, checker_pid): (i32, i32) = (
        one(&person, "SELECT pg_backend_pid()", &[]).await,
        one(&checker, "SELECT pg_backend_pid()", &[]).await,
    );
    const PUBLISH: &str = "SELECT verdict, settings_revision
        FROM memory.feed_publish_check($1, ARRAY['running'], ARRAY[$2::text])";

    for (n, (verdict, change)) in [
        (
            "paused",
            "memory.feed_follow_change(gen_random_uuid(), $1, 1, 'pause', NULL, false, NULL, NULL)",
        ),
        (
            "removed",
            "memory.feed_follow_change(gen_random_uuid(), $1, 1, 'remove', NULL, false, NULL, NULL)",
        ),
        (
            "unassigned",
            "memory.feed_follow_change(gen_random_uuid(), $1, 1, 'edit', ARRAY['beta'], false, NULL, ARRAY['beta'])",
        ),
        (
            "excluded",
            "memory.feed_feedback_add(gen_random_uuid(), 'exclude', 'source', $2, $2)",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        // Both parameters are used, so every change takes the same two.
        let change = format!("SELECT ({change})->>'outcome' WHERE $1::uuid IS NOT NULL AND $2::text IS NOT NULL");
        for person_first in [true, false] {
            let id = follow(&s, Subject::Topic, &format!("race {n} {person_first}"), &["alpha"])
                .await
                .id;
            // As the core hands addresses to the store.
            let site = format!("//{person_first}-{n}.example");
            let page = format!("{site}/story");
            let started: i64 = one(
                &checker,
                "SELECT settings_revision FROM memory.feed_checks() WHERE follow_id = $1",
                &[&id],
            )
            .await;

            if person_first {
                // The change is made but not committed as the check publishes: the check waits, then sees it.
                exec(&person, "BEGIN").await;
                assert_eq!(one::<String>(&person, &change, &[&id, &site]).await, "done");
                let asked: [&(dyn ToSql + Sync); 2] = [&id, &page];
 let (told, ()) = tokio::join!(r2::<String, i64>(&checker, PUBLISH, &asked), async {
                    until_blocked(&o, checker_pid).await;
                    exec(&person, "COMMIT").await;
                });
                assert_eq!(told, (verdict.to_owned(), started + 1));
            } else {
                // The check publishes first: the change waits for it and stops the next publication.
                exec(&checker, "BEGIN").await;
                assert_eq!(
                    r2::<String, i64>(&checker, PUBLISH, &[&id, &page]).await,
                    ("allowed".to_owned(), started)
                );
                let asked: [&(dyn ToSql + Sync); 2] = [&id, &site];
 let (done, ()) = tokio::join!(one::<String>(&person, &change, &asked), async {
                    until_blocked(&o, person_pid).await;
                    exec(&checker, "COMMIT").await;
                });
                assert_eq!(done, "done");
                assert_eq!(
                    r2::<String, i64>(&checker, PUBLISH, &[&id, &page]).await,
                    (verdict.to_owned(), started + 1)
                );
            }
        }
    }
}

#[tokio::test]
async fn a_name_that_states_an_excluded_detail_is_not_stored_and_is_told_how_to_be_used() {
    let (db, o) = open_owner("feed_excluded_detail").await;
    exec(&o, AGENTS).await;
    exec(
        &o,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')",
    )
    .await;
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let name = "my studio room number is QZ4471";
    let agents = ["alpha".to_owned()];
    let followed = as_person(&s, "owner", async |tx| {
        let (topic, each) = (Subject::Topic, Interval::Default);
        feed::follow(tx, Uuid::new_v4(), topic, name, &agents, each, &names()).await
    })
    .await;
    assert_eq!(followed, Err(Refused::Excluded));
    for signal in [Signal::Fewer, Signal::Exclude] {
        let said = as_person(&s, "owner", async |tx| {
            feed::signal(tx, Uuid::new_v4(), signal, Target::Topic, name).await
        })
        .await;
        assert_eq!(said, Err(Refused::Excluded), "{signal:?}");
    }
    let told = Refused::Excluded.to_string();
    assert!(
        !told.contains("QZ4471") && !told.contains("studio"),
        "{told}"
    );
    let stored: i64 = o
        .query_one(
            "SELECT (SELECT count(*) FROM memory.feed_follows) + (SELECT count(*) FROM memory.feed_feedback)
                + (SELECT count(*) FROM memory.feed_requests)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 0);

    // A name that gives no value of the detail, and the same one once the person lets LINA keep the detail again.
    follow(&s, Subject::Topic, "Studio lighting", &["alpha"]).await;
    follow(&s, Subject::Topic, "Studio room number signs", &["alpha"]).await;
    exec(&o, "UPDATE memory.exclusions SET released_at = now()").await;
    follow(&s, Subject::Topic, name, &["alpha"]).await;
}
