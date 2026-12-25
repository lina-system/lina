//! A failure that a check of the core confirmed is one incident: a notice that stays in the list and at most one alert,
//! until the source works again (lina#1589).

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use lina_core::channels::passes;
use lina_core::nodes::{self, Os};
use lina_core::outgoing::{now_utc, write_notifications_enabled};
use lina_core::storage_results::{self, Operation, Outcome};
use lina_core::store::{AgentId, Store};
use lina_core::talk::{self, NoticeId};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use super::outgoing::{dispatch, icon, last_seq, outgoing_events, pushed, subscribe};
use crate::support::Database;
use crate::{db_init, facts, owner, revise_settings, store};

const SILENCE: Duration = Duration::from_secs(1890);

struct World {
    db: Database,
    s: Store,
    owner: Client,
}

/// An alert as the store holds it, oldest first.
struct Alert {
    key: String,
    notice: Uuid,
    title: String,
    open: bool,
    read: bool,
}

impl World {
    async fn new(name: &str) -> Self {
        let db = db_init(name, &["alpha"]);
        let (s, owner) = (store(&db, 2).await, owner(&db).await);
        revise_settings(&s, &json!({"channels": {"mail": true, "slack": true}})).await;
        db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
        subscribe(&s).await;
        Self { db, s, owner }
    }

    /// New connections stand for a restart: what the core knows then is what it stored.
    async fn restarted(self) -> Self {
        let (s, owner) = (store(&self.db, 2).await, owner(&self.db).await);
        Self {
            db: self.db,
            s,
            owner,
        }
    }

    async fn switch(&self, on: bool) {
        let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
        ok!(sh!(&self.s, |tx| {
            Ok(write_notifications_enabled(tx, on, &by, now_utc())
                .await
                .unwrap())
        }));
    }

    async fn alerts(&self) -> Vec<Alert> {
        let sql = "SELECT o.once_key, n.notice_id, o.title, o.resolved_at IS NULL, n.read_at IS NOT NULL
            FROM public.outgoing o JOIN talk.notices n ON o.item_kind = 'notice' AND o.item_id = n.notice_id::text
            WHERE o.kind = 'risk' ORDER BY o.created_at, o.once_key";
        let alerts: Vec<Alert> = sh!(&self.s, |tx| {
            Ok(tx
                .query(sql, &[])
                .await?
                .iter()
                .map(|r| Alert {
                    key: r.get(0),
                    notice: r.get(1),
                    title: r.get(2),
                    open: r.get(3),
                    read: r.get(4),
                })
                .collect())
        });
        let notices: HashSet<Uuid> = alerts.iter().map(|a| a.notice).collect();
        eq!(notices.len(), alerts.len(), "two alerts about one notice");
        alerts
    }

    /// The titles sent now, by the dispatcher and to the device alike.
    async fn sent(&self) -> usize {
        let released = dispatch(&self.s, now_utc()).await.released.len();
        eq!(pushed(&self.s).await.len(), released);
        released
    }
}

fn close(alert: &Alert) -> Value {
    json!({"v": 1, "type": "close", "tag": format!("notice:{}", alert.notice)})
}

/// Each source has two subjects, 0 and 1, that work after [`Source::set_up`].
#[derive(Clone, Copy, Debug)]
enum Source {
    Node,
    Account,
    Backup,
    Check,
}

const SOURCES: [Source; 4] = [Source::Node, Source::Account, Source::Backup, Source::Check];

impl Source {
    fn name(self, n: usize) -> &'static str {
        match self {
            Self::Node => ["box-0", "box-1"][n],
            Self::Account => ["mail", "slack"][n],
            Self::Backup | Self::Check => ["main", "offsite"][n],
        }
    }

    async fn set_up(self, w: &World) {
        for n in [0, 1] {
            if let Self::Node = self {
                let (name, life) = (self.name(n), Duration::from_secs(60));
                sh!(&w.s, |tx| {
                    nodes::machine_invite(tx, name, &AgentId::new("alpha"), name, life).await?;
                    nodes::machine_join(tx, name, name).await
                })
                .unwrap();
            }
            self.works(w, n).await;
        }
    }

    async fn works(self, w: &World, n: usize) {
        match self {
            Self::Node => {
                let facts = facts(Os::Linux, vec![], 1, 1, 1);
                sh!(&w.s, |tx| {
                    let id = nodes::joined(tx, self.name(n)).await?.unwrap();
                    nodes::machine_seen(tx, id, &[], &facts).await
                });
            }
            Self::Account => {
                let at = now_utc().to_rfc3339();
                passes::record_good(&w.owner, self.name(n), "core", &at, 0)
                    .await
                    .unwrap();
            }
            Self::Backup => self.result(w, n, Outcome::Good).await,
            Self::Check => self.result(w, n, Outcome::Good).await,
        }
        self.look(w).await;
    }

    async fn result(self, w: &World, n: usize, outcome: Outcome) {
        let operation = match self {
            Self::Backup => Operation::Backup,
            _ => Operation::Check,
        };
        sh!(&w.s, |tx| {
            storage_results::record(tx, operation, self.name(n), outcome, SystemTime::now()).await
        });
    }

    async fn fails(self, w: &World, n: usize) {
        match self {
            Self::Node => {
                ex!(
                    &w.s,
                    "UPDATE public.nodes SET seen_at = now() - interval '2 hours' WHERE name = $1",
                    self.name(n)
                );
            }
            Self::Account => {
                let at = now_utc().to_rfc3339();
                passes::record_failed(&w.owner, self.name(n), "core", &at, "sign_in_refused")
                    .await
                    .unwrap();
            }
            Self::Backup => self.result(w, n, Outcome::DumpFailed).await,
            Self::Check => self.result(w, n, Outcome::Lost).await,
        }
        self.look(w).await;
    }

    /// The same failure is found again: the node stays silent, the next backup fails too, and the account refuses once
    /// more after the person lifted the hold.
    async fn still_fails(self, w: &World, n: usize) {
        match self {
            Self::Node => self.look(w).await,
            Self::Account => {
                self.lift(w, n).await;
                self.look(w).await;
                self.fails(w, n).await;
            }
            Self::Backup | Self::Check => self.fails(w, n).await,
        }
    }

    async fn recovers(self, w: &World, n: usize) {
        if let Self::Account = self {
            self.lift(w, n).await;
        }
        self.works(w, n).await;
    }

    async fn lift(self, w: &World, n: usize) {
        passes::lift(&w.owner, self.name(n), "core").await.unwrap();
    }

    /// The core's own look at the source, for those it looks at itself.
    async fn look(self, w: &World) {
        match self {
            Self::Node => sh!(&w.s, |tx| {
                nodes::nodes_record_quiet(tx, SystemTime::now(), SILENCE).await
            }),
            Self::Account => {
                lina_core::upkeep::channel_notices(&w.s, now_utc()).await;
                sh!(&w.s, |tx| talk::refusals_over(tx).await);
            }
            Self::Backup | Self::Check => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_failure_stays_listed_and_alerts_once_across_a_restart_or_never_with_alerts_off()
 {
    for source in SOURCES {
        for on in [true, false] {
            let w = World::new(&format!("incident_once_{source:?}_{on}").to_lowercase()).await;
            source.set_up(&w).await;
            if !on {
                w.switch(false).await;
            }
            eq!(w.alerts().await.len(), 0, "{source:?}");

            source.fails(&w, 0).await;
            eq!(
                w.sent().await,
                usize::from(on),
                "{source:?}, alerts on: {on}"
            );

            let w = w.restarted().await;
            source.still_fails(&w, 0).await;
            eq!(w.sent().await, 0, "{source:?}, alerts on: {on}");
            if !on {
                w.switch(true).await;
                eq!(
                    w.sent().await,
                    0,
                    "{source:?}: turning alerts on replays nothing"
                );
            }

            let alerts = w.alerts().await;
            let [alert] = alerts.as_slice() else {
                panic!("{source:?}: {} alerts for one failure", alerts.len());
            };
            ok!(alert.title.contains(source.name(0)), "{}", alert.title);
            ok!(alert.open && !alert.read, "{source:?}");
            eq!(icon(&w.s).await, 1, "{source:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recovery_closes_its_own_incident_alone_and_the_next_failure_is_a_new_one() {
    for source in SOURCES {
        let w = World::new(&format!("incident_recovery_{source:?}").to_lowercase()).await;
        source.set_up(&w).await;
        source.fails(&w, 0).await;
        source.fails(&w, 1).await;
        eq!(w.sent().await, 2, "{source:?}");

        source.recovers(&w, 0).await;
        let alerts = w.alerts().await;
        let open: Vec<bool> = alerts.iter().map(|a| a.open).collect();
        eq!(open, [false, true], "{source:?}");
        ok!(alerts[0].read && !alerts[1].read, "{source:?}");
        eq!(pushed(&w.s).await, [close(&alerts[0])], "{source:?}");
        eq!(icon(&w.s).await, 1, "{source:?}");

        let w = w.restarted().await;
        source.still_fails(&w, 1).await;
        source.fails(&w, 0).await;
        eq!(w.sent().await, 1, "{source:?}: one new failure");
        let alerts = w.alerts().await;
        let open: Vec<bool> = alerts.iter().map(|a| a.open).collect();
        eq!(open, [false, true, true], "{source:?}");
        ne!(alerts[0].key, alerts[2].key);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_alert_the_person_has_seen_ends_and_is_not_repeated_while_the_failure_lasts() {
    for source in SOURCES {
        let w = World::new(&format!("incident_seen_{source:?}").to_lowercase()).await;
        source.set_up(&w).await;
        source.fails(&w, 0).await;
        eq!(w.sent().await, 1, "{source:?}");

        let seen = w.alerts().await.remove(0);
        sh!(&w.s, |tx| {
            talk::notices_read_through(tx, NoticeId(seen.notice)).await
        });
        eq!(pushed(&w.s).await, [close(&seen)], "{source:?}");
        eq!(icon(&w.s).await, 0, "{source:?}");

        let w = w.restarted().await;
        source.still_fails(&w, 0).await;
        eq!(w.sent().await, 0, "{source:?}: seen is not recovered");
        eq!(w.alerts().await.len(), 1, "{source:?}");

        // It is closed already, so its recovery tells the clients nothing.
        let seq = last_seq(&w.s).await;
        source.recovers(&w, 0).await;
        ok!(outgoing_events(&w.s, seq).await.is_empty(), "{source:?}");
        eq!(w.sent().await, 0, "{source:?}");

        source.fails(&w, 0).await;
        eq!(w.sent().await, 1, "{source:?}: it failed again");
        eq!(w.alerts().await.len(), 2, "{source:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_or_renewing_a_silent_node_closes_its_incident_and_a_new_token_starts_afresh() {
    let source = Source::Node;
    let w = World::new("incident_node_removed").await;
    source.set_up(&w).await;
    source.fails(&w, 0).await;
    source.fails(&w, 1).await;
    eq!(w.sent().await, 2);

    let code = sh!(&w.s, |tx| {
        nodes::machine_remove(tx, "box-0", false).await?;
        let renewed = nodes::machine_remove(tx, "box-1", true).await?.unwrap();
        Ok(serde_json::to_value(renewed).unwrap()["invite"]["code"].clone())
    });
    ok!(w.alerts().await.iter().all(|a| !a.open && a.read));
    eq!(icon(&w.s).await, 0);

    // The renewed node keeps its old contact. Under the new token it has none until it reports.
    source.look(&w).await;
    sh!(&w.s, |tx| {
        nodes::machine_join(tx, code.as_str().unwrap(), "new token").await
    })
    .unwrap();
    source.look(&w).await;
    eq!(w.alerts().await.len(), 2);

    source.works(&w, 1).await;
    source.fails(&w, 1).await;
    eq!(w.alerts().await.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_good_pass_reported_late_neither_ends_a_refusal_nor_makes_the_next_one_new() {
    let (source, w) = (Source::Account, World::new("incident_late_pass").await);
    source.set_up(&w).await;
    let before = now_utc().to_rfc3339();
    source.fails(&w, 0).await;
    eq!(w.sent().await, 1);

    source.lift(&w, 0).await;
    passes::record_good(&w.owner, source.name(0), "core", &before, 0)
        .await
        .unwrap();
    source.look(&w).await;
    source.fails(&w, 0).await;
    eq!(w.sent().await, 0);
    let open: Vec<bool> = w.alerts().await.iter().map(|a| a.open).collect();
    eq!(open, [true]);

    // A good pass from after the refusal does end it.
    source.recovers(&w, 0).await;
    eq!(pushed(&w.s).await, [close(&w.alerts().await[0])]);
    eq!(icon(&w.s).await, 0);
    source.fails(&w, 0).await;
    eq!(w.sent().await, 1);
    let open: Vec<bool> = w.alerts().await.iter().map(|a| a.open).collect();
    eq!(open, [false, true]);
}

#[tokio::test]
async fn a_check_that_did_not_finish_neither_opens_nor_closes_an_incident() {
    let (source, w) = (Source::Check, World::new("incident_check_unfinished").await);
    source.set_up(&w).await;
    source.result(&w, 0, Outcome::Unfinished).await;
    eq!(w.alerts().await.len(), 0);
    source.fails(&w, 0).await;
    source.result(&w, 0, Outcome::Unfinished).await;
    let open: Vec<bool> = w.alerts().await.iter().map(|a| a.open).collect();
    eq!(open, [true]);
    source.fails(&w, 0).await;
    eq!(w.alerts().await.len(), 1);
}
