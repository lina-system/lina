//! Entries of a feed as contributions (migration 0404, lina#816), what the person excluded, and how a turn's reading ended.

use lina_core::memory::feed::cards;
use lina_core::memory::feed::preferences::{Signal, Target, signal, undo};
use lina_core::memory::feed::{Coverage, Outcome};

use super::*;

const FEED: &str = "https://example.com/feed.xml";
const WORDS: &str = "Harbor Festival opens on 5 March 2027 at 19:00.";

#[derive(Clone, Copy)]
struct Entry<'a> {
    key: &'a str,
    /// Empty: the feed gives none, and the reader writes "Untitled".
    title: &'a str,
    words: &'a str,
    link: Option<&'a str>,
    /// Days before today. None: undated.
    age: Option<i32>,
}

enum Answer<'a> {
    Page(i64),
    /// The kept source, if the feed gave one, and how many entries the feed holds.
    Feed(Option<i64>, i32),
    Failed(&'a str),
}

const FESTIVAL: Entry<'_> = Entry {
    key: "urn:festival",
    title: "Harbor Festival",
    words: WORDS,
    link: Some("https://example.com/harbor"),
    age: Some(1),
};

const EXCLUDE_CONCERTS: &str = "SELECT memory.feed_feedback_add(gen_random_uuid(), 'exclude', 'topic', 'Concerts', 'Concerts')->>'outcome'";

fn digest(text: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text.as_bytes()))
}

fn opening() -> Proposal<'static> {
    Proposal {
        link: None,
        passage: WORDS,
        summary: "It opens on March 5.",
        title: "Harbor Festival opens",
        ..festival()
    }
}

impl World {
    /// `read` answers for *address* in *turn*, as the core keeps it (core/src/memory/sources.rs).
    async fn answered(
        &self,
        agent: &str,
        turn: Uuid,
        address: &str,
        landed: Option<&str>,
        answer: Answer<'_>,
    ) {
        let (outcome, source, total, code) = match answer {
            Answer::Page(source) => ("read", Some(source), None, None),
            Answer::Feed(source, 0) => ("empty", source, Some(0), None),
            Answer::Feed(source, total) => ("read", source, Some(total), None),
            Answer::Failed(code) => ("failed", None, None, Some(code)),
        };
        run(&self.o, "INSERT INTO memory.source_reads (agent_id, holder, turn_id, message_id, call_id, address, final_url, outcome, code, source_id, entries_total)
            SELECT $1, 'owner', $2, m.message_id, 'c', $3, $4, $5, $6, $7, $8 FROM talk.messages AS m WHERE m.turn_id = $2 AND m.role = 'tool'
            ORDER BY m.message_id DESC LIMIT 1",
            &[&agent, &turn, &address, &landed, &outcome, &code, &source, &total]).await;
    }

    /// The agent reads a feed with *entries* at *address*, in the reader's rendering.
    async fn feed(
        &self,
        agent: &str,
        turn: Uuid,
        address: &str,
        landed: Option<&str>,
        entries: &[Entry<'_>],
    ) -> i64 {
        let mut text = format!(
            "# 항구 소식 🎪\n\nShowing {0} of {0} entries.",
            entries.len()
        );
        let mut ranges = Vec::new();
        for e in entries {
            let date =
                match e.age {
                    Some(age) => one::<String>(
                        &self.o,
                        "SELECT 'Published: ' || ((now() AT TIME ZONE 'UTC')::date - $1::integer)",
                        &[&age],
                    )
                    .await,
                    None => "Undated: the feed gives no publication date".to_owned(),
                };
            let link = e
                .link
                .map_or(String::new(), |link| format!("\n\n[Read more]({link})"));
            text.push_str("\n\n");
            let start = text.chars().count() as i32;
            let heading = if e.title.is_empty() {
                "Untitled"
            } else {
                e.title
            };
            text.push_str(&format!("## {heading}\n{date}\n\n> {}{link}", e.words));
            ranges.push((start, text.chars().count() as i32));
            text.push_str("\n\n---");
        }
        let source = self
            .keep(Read {
                agent,
                holder: "owner",
                turn,
                tool: "read",
                kind: "web_page",
                origin: address,
                body: Some(&text),
                published: None,
            })
            .await;
        for (n, (e, (start, end))) in entries.iter().zip(ranges).enumerate() {
            let revision = digest(&format!("{}{:?}{}", e.title, e.age, e.words));
            run(&self.o, "INSERT INTO memory.source_entries (source_id, n, agent_id, holder, entry_key, revision, title, link, published_on, start_char, end_char)
                VALUES ($1, $2, $3, 'owner', $4, $5, $6, $7, (now() AT TIME ZONE 'UTC')::date - $8::integer, $9, $10)",
                &[&source, &(n as i32), &agent, &e.key, &revision, &e.title, &e.link, &e.age, &start, &end]).await;
        }
        self.answered(
            agent,
            turn,
            address,
            landed,
            Answer::Feed(Some(source), entries.len() as i32),
        )
        .await;
        source
    }

    async fn new_feed(&self, agent: &str, entries: &[Entry<'_>]) -> (Uuid, i64) {
        let turn = self.turn(agent, "owner").await;
        (turn, self.feed(agent, turn, FEED, None, entries).await)
    }

    async fn exclude(&self, kind: Target, name: &str) -> i64 {
        self.store
            .shared(async |tx| signal(tx, Uuid::new_v4(), Signal::Exclude, kind, name).await)
            .await
            .unwrap()
            .unwrap()
            .feedback
            .id
    }

    async fn include(&self, id: i64) {
        self.store
            .shared(async |tx| undo(tx, Uuid::new_v4(), id).await)
            .await
            .unwrap()
            .unwrap();
    }

    async fn coverage(&self, agent: Option<&str>, turn: Uuid) -> Coverage {
        match agent {
            Some(agent) => {
                self.store
                    .scoped(&AgentId::new(agent), async |tx| {
                        feed::coverage(tx, turn).await
                    })
                    .await
            }
            None => {
                self.store
                    .shared(async |tx| feed::coverage(tx, turn).await)
                    .await
            }
        }
        .unwrap()
    }
}

#[tokio::test]
async fn a_repeated_entry_is_one_item_and_a_changed_entry_is_another() {
    let w = World::new("feed_entry_once").await;
    let (turn, source) = w.new_feed("alpha", &[FESTIVAL]).await;
    let first = w.added("alpha", turn, source, &opening()).await;
    // Another passage, another name for the event, and another turn at another address of the feed.
    let by_title = Proposal {
        passage: "Harbor Festival",
        summary: "It opens soon.",
        event_on: None,
        ..opening()
    };
    let renamed = Proposal {
        event: "Festival",
        ..opening()
    };
    for p in [by_title, renamed] {
        assert_eq!(
            w.propose("alpha", turn, source, &p).await.unwrap(),
            Contributed::Repeated(first)
        );
    }
    let later = w.turn("alpha", "owner").await;
    let moved = w
        .feed(
            "alpha",
            later,
            "http://www.example.com/old-feed",
            Some(FEED),
            &[FESTIVAL],
        )
        .await;
    assert_eq!(
        w.propose("alpha", later, moved, &opening()).await.unwrap(),
        Contributed::Repeated(first)
    );

    let changed = Entry {
        words: "Harbor Festival opens on 6 March 2027 at 19:00.",
        ..FESTIVAL
    };
    let turn = w.turn("alpha", "owner").await;
    let source = w.feed("alpha", turn, FEED, None, &[changed]).await;
    let postponed = Proposal {
        passage: changed.words,
        change: Change::Postponed,
        event_on: day(2027, 3, 6),
        summary: "It opens on March 6.",
        ..opening()
    };
    let second = w.added("alpha", turn, source, &postponed).await;
    let named =
        "SELECT entry_key FROM memory.feed_contributions AS f JOIN memory.source_entries AS e
        ON e.source_id = f.source_id AND e.n = f.entry ORDER BY contribution_id";
    assert_eq!(
        q1::<String>(&w.o, named, &[]).await,
        ["urn:festival", "urn:festival"]
    );

    // Another site with the same identifier and words is another source.
    let elsewhere = w
        .feed("alpha", turn, "https://example.org/feed", None, &[FESTIVAL])
        .await;
    let third = w.added("alpha", turn, elsewhere, &opening()).await;
    let (turn, source) = w.new_feed("beta", &[FESTIVAL]).await;
    let fourth = w.added("beta", turn, source, &opening()).await;
    assert_eq!(w.ids("owner").await, [fourth, third, second, first]);

    assert!(w.withdraw(None, first).await);
    assert!(matches!(
        w.propose("alpha", later, moved, &opening()).await,
        Err(Error::Withdrawn)
    ));
}

#[tokio::test]
async fn an_entry_supports_only_itself_and_gives_its_own_date_and_link() {
    let w = World::new("feed_entry_alone").await;
    let shared = "Doors open one hour before the start.";
    let festival = Entry {
        words: "Harbor Festival opens on 5 March. Doors open one hour before the start.",
        ..FESTIVAL
    };
    let gala = Entry {
        key: "urn:gala",
        title: "Winter Gala",
        words: "Doors open one hour before the start. The gala of 2027 costs 55,000 won.",
        link: None,
        age: Some(3),
    };
    let (turn, source) = w.new_feed("alpha", &[festival, gala]).await;
    let doors = Proposal {
        entry: None,
        title: "Doors",
        event_on: None,
        summary: "Doors open early.",
        ..plain(shared, "Winter Gala", "Doors open early.")
    };
    assert!(matches!(
        w.propose("alpha", turn, source, &doors).await,
        Err(Error::EntryUnclear)
    ));
    // The heading above the words is the entry's title, so the first entry does not name the gala.
    let first = w
        .propose(
            "alpha",
            turn,
            source,
            &Proposal {
                entry: Some(0),
                ..doors
            },
        )
        .await;
    assert!(matches!(first, Err(Error::UnsupportedEvent)), "{first:?}");
    // Only the other entry names the year.
    let year = Proposal {
        passage: "Harbor Festival opens on 5 March.",
        ..opening()
    };
    let year = w.propose("alpha", turn, source, &year).await;
    assert!(matches!(year, Err(Error::UnsupportedEventDate)), "{year:?}");
    for (entry, passage) in [
        (Some(0), "The gala of 2027 costs 55,000 won."),
        (Some(2), shared),
        (None, "Showing 2 of 2 entries."),
        (None, "Undated: the feed gives no publication date"),
        (None, "[Read more](https://example.com/harbor)"),
        (None, "## Harbor Festival"),
        (None, "Published: 20"),
    ] {
        let refused = w
            .propose(
                "alpha",
                turn,
                source,
                &Proposal {
                    entry,
                    ..plain(passage, "Harbor", "It opens.")
                },
            )
            .await;
        assert!(
            matches!(refused, Err(Error::NotInEntry)),
            "{passage}: {refused:?}"
        );
    }
    assert_eq!(w.rows().await, 0);

    let gala = w
        .added(
            "alpha",
            turn,
            source,
            &Proposal {
                entry: Some(1),
                ..doors
            },
        )
        .await;
    let festival = Proposal {
        event_on: None,
        passage: "Harbor Festival opens on 5 March.",
        ..opening()
    };
    let festival = w.added("alpha", turn, source, &festival).await;
    let listed = w.listed("owner", None, 9).await.contributions;
    let ago = async |days: i32| {
        one::<String>(
            &w.o,
            "SELECT ((now() AT TIME ZONE 'UTC')::date - $1::integer)::text",
            &[&days],
        )
        .await
    };
    check! {
        [listed[0].id, listed[1].id] => [festival, gala];
        [&listed[0].link, &listed[1].link] => ["https://example.com/harbor", FEED];
        [&listed[0].passage, &listed[1].passage] => ["Harbor Festival opens on 5 March.", shared];
        listed[0].published_on => Some(ago(1).await);
        listed[1].published_on => Some(ago(3).await);
    }
    // The span is the second entry's sentence, not the same one in the first.
    let place = "SELECT s.start_char >= e.start_char AND s.end_char <= e.end_char FROM memory.feed_contributions AS f
        JOIN memory.spans AS s USING (span_id) JOIN memory.source_entries AS e ON e.source_id = f.source_id AND e.n = f.entry";
    assert_eq!(q1::<bool>(&w.o, place, &[]).await, [true, true]);
}

#[tokio::test]
async fn a_feed_whose_entries_were_not_kept_a_page_and_a_hidden_link_lend_no_entry() {
    let w = World::new("feed_entry_none").await;
    let (turn, page) = w.news("alpha").await;
    let numbered = Proposal {
        entry: Some(0),
        ..festival()
    };
    assert!(matches!(
        w.propose("alpha", turn, page, &numbered).await,
        Err(Error::NoEntries)
    ));
    // Masking reached across the entries, so the core kept the text without them.
    let source = w.page(turn, FEED, PAGE).await;
    w.answered("alpha", turn, FEED, None, Answer::Feed(Some(source), 2))
        .await;
    assert!(matches!(
        w.propose("alpha", turn, source, &festival()).await,
        Err(Error::NotInEntry)
    ));
    // A link that the text does not show, and one into the private network, give way to the feed's address.
    for (address, link) in [
        ("https://example.com/a.xml", "https://example.com/hidden"),
        ("https://example.com/b.xml", "http://127.0.0.1/harbor"),
    ] {
        let entry = Entry {
            key: address,
            link: Some(link),
            ..FESTIVAL
        };
        let source = w.feed("alpha", turn, address, None, &[entry]).await;
        if link.ends_with("hidden") {
            run(&w.o, "UPDATE memory.source_entries SET link = 'https://example.com/other' WHERE source_id = $1", &[&source]).await;
        }
        w.added("alpha", turn, source, &opening()).await;
        assert_eq!(
            w.listed("owner", None, 1).await.contributions[0].link,
            address
        );
    }
}

#[tokio::test]
async fn a_new_feed_brings_a_week_of_dated_entries_and_later_what_it_added_or_changed() {
    let w = World::new("feed_entry_new").await;
    let entry = |key: &'static str, age| Entry {
        key,
        title: key,
        link: None,
        age,
        words: WORDS,
    };
    let about = |event: &'static str| Proposal {
        passage: event,
        ..plain(event, event, "It opens.")
    };
    let week = entry("Week-old item", Some(7));
    let old = entry("Eight-day item", Some(8));
    let undated = entry("Undated item", None);
    let (turn, source) = w.new_feed("alpha", &[week, old, undated]).await;
    let first = w.added("alpha", turn, source, &about(week.key)).await;
    assert!(matches!(
        w.propose("alpha", turn, source, &about(old.key)).await,
        Err(Error::OldEntry)
    ));
    assert!(matches!(
        w.propose("alpha", turn, source, &about(undated.key)).await,
        Err(Error::UndatedEntry)
    ));

    // Nine days later: the first read stays the measure, so the first item is still a repeat and not too old.
    run(
        &w.o,
        "UPDATE memory.source_reads SET read_at = read_at - interval '9 days'",
        &[],
    )
    .await;
    run(
        &w.o,
        "UPDATE memory.source_entries SET published_on = published_on - 9",
        &[],
    )
    .await;
    let aged = |e: Entry<'static>| Entry {
        age: e.age.map(|age| age + 9),
        ..e
    };
    let since = entry("Five-day item", Some(5));
    let late = entry("Late undated item", None);
    let repost = entry("Reposted old item", Some(40));
    let edited = Entry {
        words: "Harbor Festival is cancelled.",
        ..aged(old)
    };
    let corrected = Entry {
        words: "Harbor Festival is cancelled.",
        ..undated
    };
    let turn = w.turn("alpha", "owner").await;
    // The feed's identifier and words are as before; the test's digest holds the age, so it is set to what it was.
    let source = w
        .feed(
            "alpha",
            turn,
            "https://example.com/feed.xml#latest",
            None,
            &[aged(week), since, late, repost, edited, corrected],
        )
        .await;
    run(&w.o, "UPDATE memory.source_entries AS e SET revision = f.revision FROM memory.source_entries AS f
        WHERE e.source_id = $1 AND e.n = 0 AND f.source_id <> e.source_id AND f.entry_key = e.entry_key", &[&source]).await;
    assert_eq!(
        w.propose("alpha", turn, source, &about(week.key))
            .await
            .unwrap(),
        Contributed::Repeated(first)
    );
    for e in [since, late, edited, corrected] {
        w.added("alpha", turn, source, &about(e.key)).await;
    }
    assert!(matches!(
        w.propose("alpha", turn, source, &about(repost.key)).await,
        Err(Error::OldEntry)
    ));

    // The same undated entry, unchanged, stays unknown however often the feed is read; and the feed is new to beta.
    let turn = w.turn("alpha", "owner").await;
    let source = w.feed("alpha", turn, FEED, None, &[undated]).await;
    assert!(matches!(
        w.propose("alpha", turn, source, &about(undated.key)).await,
        Err(Error::UndatedEntry)
    ));
    let (turn, source) = w.new_feed("beta", &[late]).await;
    assert!(matches!(
        w.propose("beta", turn, source, &about(late.key)).await,
        Err(Error::UndatedEntry)
    ));
}

#[tokio::test]
async fn an_excluded_topic_or_source_is_refused_until_the_exclusion_is_undone() {
    let w = World::new("feed_entry_excluded").await;
    let (turn, source) = w
        .new_feed(
            "alpha",
            &[Entry {
                link: Some("https://tickets.example.net/harbor"),
                ..FESTIVAL
            }],
        )
        .await;
    let topics = ["Concerts".to_owned(), "Harbor  life".to_owned()];
    let p = Proposal {
        topics: &topics,
        publisher: "Example  News",
        ..opening()
    };
    for (kind, name) in [
        (Target::Topic, "harbor life"),
        (Target::Topic, "Harbor Festival"),
        (Target::Source, "example news"),
        (Target::Source, "www.example.com"),
        (Target::Source, "https://tickets.example.net"),
    ] {
        let id = w.exclude(kind, name).await;
        let refused = w.propose("alpha", turn, source, &p).await;
        assert!(
            matches!(refused, Err(Error::Excluded)),
            "{name}: {refused:?}"
        );
        w.include(id).await;
    }
    w.exclude(Target::Topic, "Life").await;
    assert_eq!(w.rows().await, 0);
    w.added("alpha", turn, source, &p).await;
}

#[tokio::test]
async fn an_exclusion_made_while_an_item_is_proposed_refuses_it() {
    for (name, chose_before) in [("feed_entry_race", true), ("feed_entry_race_new", false)] {
        let w = World::new(name).await;
        let (turn, source) = w.new_feed("alpha", &[FESTIVAL]).await;
        if chose_before {
            let id = w.exclude(Target::Topic, "Concerts").await;
            w.include(id).await;
        }
        let person = connect(&w.db.app_dsn()).await;
        exec(&person, "BEGIN").await;
        let said: String = one(&person, EXCLUDE_CONCERTS, &[]).await;
        assert_eq!(said, "done");
        let topics = ["concerts".to_owned()];
        let p = Proposal {
            topics: &topics,
            ..opening()
        };
        let (refused, ()) = tokio::join!(w.propose("alpha", turn, source, &p), async {
            w.waiting(1).await;
            exec(&person, "COMMIT").await;
        });
        assert!(
            matches!(refused, Err(Error::Excluded)),
            "{name}: {refused:?}"
        );
    }
}

#[tokio::test]
async fn a_first_exclusion_is_confirmed_only_after_the_proposal_it_came_too_late_for() {
    let w = World::new("feed_entry_first_exclusion").await;
    let (turn, source) = w.new_feed("alpha", &[FESTIVAL]).await;
    let person = connect(&w.db.app_dsn()).await;
    let exclusion = one::<String>(&person, EXCLUDE_CONCERTS, &[]);
    tokio::pin!(exclusion);
    let topics = ["concerts".to_owned()];
    let p = Proposal {
        topics: &topics,
        ..opening()
    };
    let early = w
        .store
        .scoped(&AgentId::new("alpha"), async |tx| {
            tx.execute("SELECT set_config('lina.holder', 'owner', true)", &[])
                .await?;
            let added = feed::contribute(tx, turn, source, &p).await;
            assert!(matches!(added, Ok(Contributed::Added(_))), "{added:?}");
            Ok(tokio::select! {
                said = &mut exclusion => Some(said),
                () = w.waiting(1) => None,
            })
        })
        .await
        .unwrap();
    assert_eq!(early, None, "the exclusion was confirmed first");
    assert_eq!(exclusion.await, "done");
}

#[tokio::test]
async fn a_passage_cut_short_in_an_entry_supports_no_more_than_the_entry() {
    let w = World::new("feed_entry_cut").await;
    let entry = |key: &'static str, words: &'static str| Entry {
        key,
        title: "Harbor Festival",
        words,
        ..FESTIVAL
    };
    let (turn, source) = w
        .new_feed(
            "alpha",
            &[
                entry("urn:price", "Harbor Festival seats cost 55,000 won."),
                entry(
                    "urn:word",
                    "Harbor critics dismay 5 singers on opening day.",
                ),
                entry(
                    "urn:range",
                    "In 2027 the hall opens March 5 - 20% off all seats.",
                ),
                entry(
                    "urn:year",
                    "On 5 March 2026 tickets went on sale. The show of 2027 is new.",
                ),
                entry(
                    "urn:whole",
                    "Harbor guests may 5 singers on opening day greet.",
                ),
            ],
        )
        .await;
    let about = |passage: &'static str, event_on| Proposal {
        event_on,
        ..plain(passage, "Harbor Festival", "It is news.")
    };
    let until = Proposal {
        summary: "It is open until March 20.",
        ..about("the hall opens March 5 - 20", None)
    };
    let sold = "On 5 March 2026 tickets went on sale.";
    let word = "may 5 singers on opening day";
    let mut answers = Vec::new();
    for (case, p) in [
        (
            "inside a number",
            about("Harbor Festival seats cost 55", None),
        ),
        (
            "inside a word",
            Proposal {
                entry: Some(1),
                ..about(word, None)
            },
        ),
        (
            "a percentage as a day",
            about(until.passage, day(2027, 3, 20)),
        ),
        ("a percentage in the summary", until),
        ("another year of the entry", about(sold, day(2027, 3, 5))),
        (
            "whole in another entry",
            Proposal {
                entry: Some(4),
                ..about(word, None)
            },
        ),
        (
            "the day before the percentage",
            about(until.passage, day(2027, 3, 5)),
        ),
        ("the passage's own year", about(sold, day(2026, 3, 5))),
    ] {
        let answer = match w.propose("alpha", turn, source, &p).await {
            Ok(Contributed::Added(_)) => "added".to_owned(),
            other => format!("{other:?}"),
        };
        answers.push((case, answer));
    }
    let expected = [
        ("inside a number", "Err(PassageCut)"),
        ("inside a word", "Err(PassageCut)"),
        ("a percentage as a day", "Err(UnsupportedEventDate)"),
        (
            "a percentage in the summary",
            "Err(UnsupportedText(\"3-20\"))",
        ),
        ("another year of the entry", "Err(UnsupportedEventDate)"),
        ("whole in another entry", "added"),
        ("the day before the percentage", "added"),
        ("the passage's own year", "added"),
    ];
    assert_eq!(
        answers,
        expected.map(|(case, answer)| (case, answer.to_owned()))
    );
}

#[tokio::test]
async fn the_source_of_a_feed_is_no_page() {
    let w = World::new("feed_entry_raw").await;
    let turn = w.turn("alpha", "owner").await;
    let raw = |before: &str, root: &str| {
        format!("{before}<{root}><title>Harbor Festival</title><description>{WORDS}</description>")
    };
    let declared = "\u{feff}<?xml version=\"1.0\"?>\n<?xml-stylesheet href=\"a.xsl\"?>\n<!-- made - by > hand -->\n<!DOCTYPE rss>\n";
    let entities = "<?xml version=\"1.0\"?>\n<!DOCTYPE rdf:RDF PUBLIC \"-//DUBLIN CORE//EN\" 'http://example.org/dc.dtd' [\n<!-- it's ]> -->\n<?a ]> ?>\n<!ENTITY dc \"http://purl.org/dc/]>\">\n<!ENTITY % more '\">'>\n%more;\n] >\n";
    for (n, (before, root)) in [
        ("", "rss version=\"2.0\""),
        ("\u{feff}", "rss"),
        (" \r\n\t", "feed xmlns=\"http://www.w3.org/2005/Atom\""),
        (declared, "rdf:RDF"),
        ("<!---->", "atom:feed"),
        ("<!DOCTYPE rss [<!ENTITY nbsp \"&#160;\">]>\n", "rss"),
        (entities, "rdf:RDF"),
        ("<!DOCTYPE rss SYSTEM \"a>b\">\n", "rss"),
        ("<!DOCTYPE rss SYSTEM 'a[>b' [<!ENTITY a \"]>\">]>\n", "rss"),
    ]
    .into_iter()
    .enumerate()
    {
        let address = format!("https://example.com/raw/{n}");
        let source = w.page(turn, &address, &raw(before, root)).await;
        let refused = w.propose("alpha", turn, source, &opening()).await;
        assert!(
            matches!(refused, Err(Error::FeedSource)),
            "{before:?} {root}: {refused:?}"
        );
    }
    assert_eq!(w.rows().await, 0);
    // A page about feeds, and a page in another markup, are pages.
    for (address, root) in [
        ("https://example.com/about", "p>We have an <rss"),
        ("https://example.com/other", "feedback"),
        (
            "https://example.com/entities",
            "!DOCTYPE html [<!ENTITY a \"<rss>\">]><html",
        ),
    ] {
        let source = w
            .page(turn, address, &raw("<?xml version=\"1.0\"?>", root))
            .await;
        w.added("alpha", turn, source, &opening()).await;
    }

    // Read both ways in one turn, the feed's entries are found, not its source.
    let turn = w.turn("alpha", "owner").await;
    let feed = w.feed("alpha", turn, FEED, None, &[FESTIVAL]).await;
    let source = w.page(turn, FEED, &raw("", "rss")).await;
    w.answered("alpha", turn, FEED, None, Answer::Page(source))
        .await;
    let found = w
        .store
        .scoped(&AgentId::new("alpha"), async |tx| {
            Ok(feed::page_read(tx, turn, FEED, WORDS).await.ok())
        })
        .await
        .unwrap();
    assert_eq!(found, Some(feed));
}

#[tokio::test]
async fn an_entrys_own_link_is_compared_when_the_agent_names_another() {
    let w = World::new("feed_entry_own_link").await;
    let tickets = Entry {
        link: Some("https://tickets.example.net/harbor"),
        ..FESTIVAL
    };
    let (turn, source) = w.new_feed("alpha", &[tickets]).await;
    let p = Proposal {
        link: Some(FEED),
        ..opening()
    };
    let id = w.exclude(Target::Source, "tickets.example.net").await;
    let refused = w.propose("alpha", turn, source, &p).await;
    assert!(matches!(refused, Err(Error::Excluded)), "{refused:?}");
    w.include(id).await;
}

#[tokio::test]
async fn an_item_is_left_out_when_its_entrys_own_link_is_excluded_later() {
    let w = World::new("feed_entry_own_link_later").await;
    let tickets = Entry {
        link: Some("https://tickets.example.net/harbor"),
        ..FESTIVAL
    };
    let (turn, source) = w.new_feed("alpha", &[tickets]).await;
    let p = Proposal {
        link: Some(FEED),
        ..opening()
    };
    let item = w.added("alpha", turn, source, &p).await;
    assert_eq!(w.ids("owner").await, [item]);
    w.exclude(Target::Source, "tickets.example.net").await;
    assert_eq!(w.ids("owner").await, Vec::<i64>::new());
}

#[tokio::test]
async fn the_readers_word_for_a_missing_title_supports_nothing_and_a_title_of_that_word_does() {
    let w = World::new("feed_entry_untitled").await;
    let nameless = Entry {
        key: "urn:nameless",
        title: "",
        words: "Doors open one hour before the start.",
        ..FESTIVAL
    };
    let named = Entry {
        key: "urn:named",
        title: "Untitled",
        words: "The show of that name opens at the pier.",
        ..FESTIVAL
    };
    let (turn, source) = w.new_feed("alpha", &[nameless, named]).await;
    let about = |e: Entry<'static>, event| Proposal {
        title: event,
        ..plain(e.words, event, "It opens.")
    };
    let refused = w
        .propose("alpha", turn, source, &about(nameless, "Untitled"))
        .await;
    assert!(
        matches!(refused, Err(Error::UnsupportedEvent)),
        "{refused:?}"
    );
    w.added("alpha", turn, source, &about(nameless, "Doors"))
        .await;
    w.added("alpha", turn, source, &about(named, "Untitled"))
        .await;
    let listed = w.listed("owner", None, 9).await.contributions;
    assert_eq!(
        [&listed[0].passage, &listed[1].passage],
        [named.words, nameless.words]
    );
}

#[tokio::test]
async fn a_menu_or_an_address_with_a_sign_in_brings_no_item() {
    let w = World::new("feed_entry_refused").await;
    let turn = w.turn("alpha", "owner").await;
    let headline = "[Harbor Festival opens](https://example.com/harbor)";
    let menu = "- [Harbor Festival](https://example.com/harbor)\n- [Winter Gala](https://example.com/gala)";
    let source = w.page(turn, NEWS, &format!("{menu}\n\n{headline}\n")).await;
    let refused = w
        .propose(
            "alpha",
            turn,
            source,
            &plain(menu, "Harbor Festival", "It opens."),
        )
        .await;
    assert!(matches!(refused, Err(Error::Navigation)), "{refused:?}");
    w.added(
        "alpha",
        turn,
        source,
        &plain(headline, "Harbor Festival", "It opens."),
    )
    .await;
    // As the core keeps an address that held a token.
    let source = w
        .page(turn, "https://example.com/news?token=***", PAGE)
        .await;
    assert!(matches!(
        w.propose("alpha", turn, source, &festival()).await,
        Err(Error::NotOutside)
    ));
}

#[tokio::test]
async fn each_page_of_a_call_with_several_addresses_keeps_where_it_landed() {
    let w = World::new("feed_landed").await;
    let turn = w.turn("alpha", "owner").await;
    let unlinked = Proposal {
        link: None,
        ..festival()
    };
    let mut kept = Vec::new();
    for (asked, landed) in [
        ("https://example.com/one", "https://example.org/one"),
        ("https://example.com/two", "http://127.0.0.1/two"),
        ("https://example.com/three", "https://example.net/three"),
    ] {
        let source = w.page(turn, asked, PAGE).await;
        w.answered("alpha", turn, asked, Some(landed), Answer::Page(source))
            .await;
        kept.push(source);
    }
    let found = w
        .store
        .scoped(&AgentId::new("alpha"), async |tx| {
            Ok(
                feed::page_read(tx, turn, "https://example.org/one", OPENING)
                    .await
                    .ok(),
            )
        })
        .await
        .unwrap();
    assert_eq!(found, Some(kept[0]));
    w.exclude(Target::Source, "example.net").await;
    w.added("alpha", turn, kept[0], &unlinked).await;
    assert!(matches!(
        w.propose("alpha", turn, kept[1], &unlinked).await,
        Err(Error::NotOutside)
    ));
    assert!(matches!(
        w.propose("alpha", turn, kept[2], &unlinked).await,
        Err(Error::Excluded)
    ));
}

#[tokio::test]
async fn partial_coverage_is_told_apart_from_no_changes() {
    let w = World::new("feed_coverage").await;
    let (turn, source) = w.new_feed("alpha", &[FESTIVAL]).await;
    let outcome = async |turn| w.coverage(None, turn).await.outcome;
    assert_eq!(outcome(turn).await, Outcome::NoChanges);
    w.answered(
        "alpha",
        turn,
        "https://example.org/feed",
        None,
        Answer::Failed("server_error"),
    )
    .await;
    let partial = w.coverage(Some("alpha"), turn).await;
    check! {
        (partial.outcome, partial.added) => (Outcome::Partial, 0);
        partial.addresses.iter().map(|a| (a.address.as_str(), a.outcome.as_str(), a.code.as_deref(), a.entries_shown, a.entries_total)).collect::<Vec<_>>()
            => [(FEED, "read", None, Some(1), Some(1)), ("https://example.org/feed", "failed", Some("server_error"), None, None)];
    }
    w.added("alpha", turn, source, &opening()).await;
    let partial = w.coverage(None, turn).await;
    assert_eq!((partial.outcome, partial.added), (Outcome::Partial, 1));
    // The address answers on a second try, with an empty feed; a third try fails, and what it said stays known.
    w.answered(
        "alpha",
        turn,
        "https://EXAMPLE.org/feed/",
        None,
        Answer::Feed(None, 0),
    )
    .await;
    w.answered(
        "alpha",
        turn,
        "https://example.org/feed",
        None,
        Answer::Failed("timeout"),
    )
    .await;
    let whole = w.coverage(None, turn).await;
    check! { (whole.outcome, whole.addresses.len(), whole.addresses[1].outcome.as_str()) => (Outcome::Updated, 2, "empty"); }

    let (failed, _) = w.news("alpha").await;
    w.answered("alpha", failed, NEWS, None, Answer::Failed("not_found"))
        .await;
    assert_eq!(outcome(failed).await, Outcome::Failed);
    assert_eq!(
        w.coverage(Some("beta"), turn).await.outcome,
        Outcome::NothingRead
    );
    let theirs = w
        .store
        .shared(async |tx| {
            tx.execute("SELECT set_config('lina.holder', 'roster:7', true)", &[])
                .await?;
            feed::coverage(tx, turn).await
        })
        .await
        .unwrap();
    assert_eq!((theirs.outcome, theirs.added), (Outcome::NothingRead, 0));
}

#[tokio::test]
async fn a_page_reached_by_two_redirects_comes_from_both() {
    let w = World::new("feed_two_landings").await;
    let turn = w.turn("alpha", "owner").await;
    let unlinked = Proposal {
        link: None,
        ..festival()
    };
    let source = w.page(turn, "https://example.com/moved", PAGE).await;
    let landed = ["https://example.org/a", "https://example.net/a"];
    for landed in landed {
        w.answered(
            "alpha",
            turn,
            "https://example.com/moved",
            Some(landed),
            Answer::Page(source),
        )
        .await;
    }
    for page in landed {
        let found = w
            .store
            .scoped(&AgentId::new("alpha"), async |tx| {
                Ok(feed::page_read(tx, turn, page, OPENING).await.ok())
            })
            .await
            .unwrap();
        assert_eq!(found, Some(source), "{page}");
    }
    for site in ["example.org", "example.net"] {
        let id = w.exclude(Target::Source, site).await;
        assert!(
            matches!(
                w.propose("alpha", turn, source, &unlinked).await,
                Err(Error::Excluded)
            ),
            "{site}"
        );
        w.include(id).await;
    }
    let item = w.added("alpha", turn, source, &unlinked).await;
    for site in ["example.org", "example.net"] {
        assert_eq!(w.ids("owner").await, [item]);
        let id = w.exclude(Target::Source, site).await;
        assert_eq!(w.ids("owner").await, Vec::<i64>::new(), "{site}");
        w.include(id).await;
    }
}

/// The reports on each of the owner's cards that are not hidden, the latest card first.
async fn shown(w: &World) -> Vec<Vec<i64>> {
    let read = w
        .store
        .shared(async |tx| cards::cards(tx, None, 200, false).await)
        .await
        .unwrap();
    let ids = |c: &cards::Card| c.reports.iter().map(|r| r.id).collect();
    read.cards.iter().map(ids).collect()
}

async fn hide_all(w: &World) {
    w.store
        .shared(async |tx| {
            for card in cards::cards(tx, None, 200, false).await?.cards {
                let done = signal(tx, Uuid::new_v4(), Signal::Hide, Target::Item, &card.id).await?;
                assert!(done.unwrap().state.hidden);
            }
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(shown(w).await, Vec::<Vec<i64>>::new());
}

#[tokio::test]
async fn an_entry_and_a_page_share_a_card_and_a_changed_entry_is_shown_again() {
    let w = World::new("feed_entry_cards").await;
    let (turn, source) = w.new_feed("alpha", &[FESTIVAL]).await;
    let entry = w.added("alpha", turn, source, &opening()).await;
    hide_all(&w).await;
    let words = "On March 5, 2027 at 7 pm the Harbor Festival begins; tickets are 55,000 won.";
    let turn = w.turn("beta", "owner").await;
    let page = w
        .keep(Read {
            agent: "beta",
            holder: "owner",
            turn,
            tool: "read",
            kind: "web_page",
            origin: "https://news.example.org/harbor",
            body: Some(words),
            published: None,
        })
        .await;
    let quoted = Proposal {
        passage: words,
        ..opening()
    };
    let page = w.added("beta", turn, page, &quoted).await;
    assert_eq!(shown(&w).await, Vec::<Vec<i64>>::new());

    // The feed has other words for the entry now, and is read at another of its addresses.
    let moved = Entry {
        words: "Harbor Festival opens on 5 March 2027 at 19:00 in the east hall.",
        ..FESTIVAL
    };
    let turn = w.turn("beta", "owner").await;
    let source = w
        .feed("beta", turn, "https://example.com/news.xml", None, &[moved])
        .await;
    let quoted = Proposal {
        passage: moved.words,
        ..opening()
    };
    let changed = w.added("beta", turn, source, &quoted).await;
    assert_eq!(shown(&w).await, [[changed, page, entry]]);
}

#[tokio::test]
async fn another_entry_of_the_feed_does_not_say_what_this_one_does_not() {
    let w = World::new("feed_entry_neighbours").await;
    let more = "Harbor Festival opens on 5 March 2027 at 19:00. An extra show starts at 21:00.";
    let extra = Entry {
        key: "urn:extra",
        words: more,
        ..FESTIVAL
    };
    let (turn, source) = w.new_feed("alpha", &[FESTIVAL, extra]).await;
    let first = Proposal {
        entry: Some(0),
        ..opening()
    };
    w.added("alpha", turn, source, &first).await;
    hide_all(&w).await;
    let second = Proposal {
        passage: more,
        ..opening()
    };
    let second = w.added("alpha", turn, source, &second).await;
    assert_eq!(shown(&w).await, [[second]]);
}
