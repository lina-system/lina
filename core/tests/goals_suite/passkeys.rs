//! The optional passkey check on approvals (lina#84): off, the button approves; on, only a registered passkey that
//! signed what the card asks for now does.

use lina_core::goals::spend::{Caps, Proposal};
use lina_core::goals::{self, NewTodo, OpenedBy, TodoId};
use lina_core::permissions::floor::RUN_WRITE;
use lina_core::permissions::passkey::stand_in::StandIn;
use lina_core::store::Store;
use reqwest::Method;
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::helpers::{db_init, new_todo, open_goal, open_todo, scoped, shared, store, tmp_dir};
use crate::magpie::Magpie;
use crate::passkey::{
    FLAG, ORIGIN, approve, assert_refused, challenge, register, send, sign, switch, turned_on,
};
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, owner_args};
use crate::support::Database;

struct Owned {
    db: Database,
    _magpie: Magpie,
    core: Core,
    s: Store,
}

async fn owned(name: &str, flags: &[&str]) -> Owned {
    let db = db_init(name, &["alpha"]);
    let magpie = Magpie::start(vec![]);
    let owner = owner_args(&tmp_dir(name));
    let mut args: Vec<&str> = owner.iter().map(String::as_str).collect();
    args.extend(flags);
    let core = Core::start_with_args(&db, &magpie, &args);
    let s = store(&db, 2).await;
    Owned {
        db,
        _magpie: magpie,
        core,
        s,
    }
}

impl Owned {
    /// A budget card, which grants its amount to a goal of its own once approved.
    async fn budget(&self, title: &str) -> Uuid {
        let goal = open_goal(&self.s, "alpha", title, None).await;
        let proposal = Proposal::Goal {
            budget: 5_000_000,
            estimate: 1_000_000,
        };
        crate::spend::propose(&self.s, goal, proposal).await.0
    }

    /// An approval card outside spending, which may be reopened.
    async fn folder(&self) -> Uuid {
        let options = ["approve", "reject"].map(str::to_owned);
        let new = NewTodo {
            options: &options,
            opened_by: OpenedBy::Agent,
            ..new_todo(None, None, "Write in the shared folder?")
        };
        let card = open_todo(&self.s, "alpha", new).await.unwrap();
        self.asks_for(card.0, "the shared folder").await;
        card.0
    }

    async fn asks_for(&self, card: Uuid, target: &str) {
        let approval = json!({ "target": target });
        shared(&self.s, async |tx| {
            goals::todo_approval(tx, TodoId(card), RUN_WRITE, &approval).await
        })
        .await;
    }

    async fn state(&self, card: Uuid) -> String {
        let sql = "SELECT concat_ws('|', t.state, c.approved) FROM goals.todos t
            LEFT JOIN goals.spend_cards c USING (todo_id) WHERE t.todo_id = $1";
        shared(&self.s, async |tx| {
            Ok(tx.query_one(sql, &[&card]).await?.get(0))
        })
        .await
    }

    /// `choice|method|passkey` of each recorded answer to the card, oldest first.
    async fn recorded(&self, card: Uuid) -> Vec<String> {
        let sql = "SELECT concat_ws('|', choice, evidence->>'method', evidence->>'passkey') FROM permissions.decisions
            WHERE kind = 'approval_answer' AND evidence->>'card' = $1::uuid::text ORDER BY decision_id";
        scoped(&self.s, "alpha", async |tx| {
            let rows = tx.query(sql, &[&card]).await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
    }

    async fn is_on(&self) -> bool {
        let (status, seen) = send(&self.core, Method::GET, "/passkeys", OWNER_ADDRESS, None).await;
        assert_eq!(status, 200, "{seen}");
        seen["on"].as_bool().unwrap()
    }
}

#[tokio::test]
async fn an_approval_needs_a_signed_passkey_only_while_the_owner_turned_the_check_on() {
    let o = owned("passkey_approve", &FLAG).await;
    let plain = o.budget("Plain").await;
    assert!(!o.is_on().await, "the check is off until it is turned on");
    assert_eq!(approve(&o.core, plain, None).await.0, 200);
    assert_eq!(o.recorded(plain).await, ["approve|button"]);

    let passkey = turned_on(&o.core).await;
    let (card, other) = (o.budget("Album").await, o.budget("Other").await);
    assert_refused(&approve(&o.core, card, None).await, 403, "passkey_required");

    let stranger = StandIn::new(ORIGIN);
    let mut elsewhere = passkey.clone();
    elsewhere.origin = "https://other.example.com".into();
    let mut unseen = passkey.clone();
    unseen.flags = 0b001;
    // The core's own role changes neither a key nor what a challenge is bound to.
    for change in [
        "UPDATE permissions.passkeys SET public_key = public_key",
        "UPDATE permissions.passkey_challenges SET device = device",
        "UPDATE permissions.passkey_challenges SET expires_at = expires_at",
    ] {
        let refused = shared(&o.s, async |tx| Ok(tx.execute(change, &[]).await.err())).await;
        assert_eq!(
            refused.as_ref().and_then(|error| error.code()),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{change}"
        );
    }
    let own = crate::owner(&o.db).await;
    let late = sign(&o.core, &passkey, card).await;
    let past = "UPDATE permissions.passkey_challenges SET expires_at = now() - interval '1 second'";
    own.execute(past, &[]).await.unwrap();
    let expired = approve(&o.core, card, Some(&late)).await;
    assert_refused(&expired, 403, "passkey_invalid");
    let theirs = sign(&o.core, &passkey, card).await;
    let moved = "UPDATE permissions.passkey_challenges SET device = 'another device'";
    own.execute(moved, &[]).await.unwrap();
    let answer = approve(&o.core, card, Some(&theirs)).await;
    assert_refused(&answer, 403, "passkey_invalid");
    assert_eq!(o.state(card).await, "open", "issued to another device");
    let adding = challenge(&o.core, json!({"purpose": "register"})).await;
    for (case, signed) in [
        ("a challenge of no core", passkey.sign(&"A".repeat(43))),
        ("a challenge for another act", passkey.sign(&adding)),
        ("another card", sign(&o.core, &passkey, other).await),
        ("no registered key", sign(&o.core, &stranger, card).await),
        ("another site", sign(&o.core, &elsewhere, card).await),
        ("nobody verified", sign(&o.core, &unseen, card).await),
    ] {
        let (status, said) = approve(&o.core, card, Some(&signed)).await;
        let code = said["error"]["code"].as_str();
        assert_eq!((status, code), (403, Some("passkey_invalid")), "{case}");
        assert_eq!(o.state(card).await, "open", "{case}");
    }
    assert!(o.recorded(card).await.is_empty());

    let earlier = sign(&o.core, &passkey, card).await;
    o.asks_for(card, "Goal budget 50.").await;
    let changed = approve(&o.core, card, Some(&earlier)).await;
    assert_refused(&changed, 403, "passkey_invalid");
    assert_eq!(o.state(card).await, "open", "the card asks for more now");

    let signed = sign(&o.core, &passkey, card).await;
    let (status, said) = approve(&o.core, card, Some(&signed)).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(o.state(card).await, "done|t");
    let named = format!("approve|passkey|{}", passkey.credential());
    assert_eq!(o.recorded(card).await, std::slice::from_ref(&named));

    let path = format!("/goals/items/{other}/answer");
    let reject = json!({"option": "reject"});
    let (status, said) = send(&o.core, Method::POST, &path, OWNER_ADDRESS, Some(&reject)).await;
    assert_eq!(status, 200, "a reject needs no passkey: {said}");
    assert_eq!(o.recorded(other).await, ["reject|button"]);

    // The same card, asking for the same thing again: the challenge is spent.
    let folder = o.folder().await;
    assert_refused(
        &approve(&o.core, folder, None).await,
        403,
        "passkey_required",
    );
    let signed = sign(&o.core, &passkey, folder).await;
    let (status, said) = approve(&o.core, folder, Some(&signed)).await;
    assert_eq!(status, 200, "{said}");
    let path = format!("/goals/items/{folder}/reopen");
    let (status, said) = send(&o.core, Method::POST, &path, OWNER_ADDRESS, None).await;
    assert_eq!(status, 200, "{said}");
    let replayed = approve(&o.core, folder, Some(&signed)).await;
    assert_refused(&replayed, 403, "passkey_invalid");
    assert_eq!(o.state(folder).await, "open");
    assert_eq!(o.recorded(folder).await, [named]);
}

#[tokio::test]
async fn limits_the_settings_refuse_leave_the_card_open_and_the_signature_for_it_used() {
    let o = owned("passkey_limits", &FLAG).await;
    let passkey = turned_on(&o.core).await;
    let goal = open_goal(&o.s, "alpha", "Album", None).await;
    let card = crate::spend::propose(&o.s, goal, Proposal::Caps(Caps::default()))
        .await
        .0;
    let day_cap = async |day: i64| {
        let sql = "UPDATE goals.spend_cards SET day_cap = $2 WHERE todo_id = $1";
        shared(&o.s, async |tx| Ok(tx.execute(sql, &[&card, &day]).await?)).await;
    };
    day_cap(i64::MAX).await;
    let signed = sign(&o.core, &passkey, card).await;
    let refused = approve(&o.core, card, Some(&signed)).await;
    assert_refused(&refused, 422, "invalid_settings");
    assert_eq!(o.state(card).await, "open");
    assert!(o.recorded(card).await.is_empty());

    day_cap(1).await;
    let replayed = approve(&o.core, card, Some(&signed)).await;
    assert_refused(&replayed, 403, "passkey_invalid");
    let signed = sign(&o.core, &passkey, card).await;
    let (status, said) = approve(&o.core, card, Some(&signed)).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(o.state(card).await, "done|t");
}

#[tokio::test]
async fn a_stopped_goal_goes_on_only_with_a_signed_passkey_while_the_check_is_on() {
    let o = owned("passkey_resume", &FLAG).await;
    let passkey = turned_on(&o.core).await;
    let goal = open_goal(&o.s, "alpha", "Album", None).await;
    let card = shared(&o.s, async |tx| {
        assert!(goals::goal_stop(tx, goal, "pause").await?);
        goals::resume_ask(tx, goal).await
    })
    .await
    .unwrap()
    .0;
    let state = async || {
        shared(&o.s, async |tx| {
            let sql = "SELECT state FROM goals.goals WHERE goal_id = $1";
            Ok(tx.query_one(sql, &[&goal.0]).await?.get::<_, String>(0))
        })
        .await
    };

    let other = o.budget("Other").await;
    let elsewhere = sign(&o.core, &passkey, other).await;
    for (signed, code) in [
        (None, "passkey_required"),
        (Some(&elsewhere), "passkey_invalid"),
    ] {
        assert_refused(&approve(&o.core, card, signed).await, 403, code);
        assert_eq!(state().await, "stopped", "{code}");
    }
    assert!(o.recorded(card).await.is_empty());

    let signed = sign(&o.core, &passkey, card).await;
    let (status, said) = approve(&o.core, card, Some(&signed)).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(state().await, "open");
    let named = format!("approve|passkey|{}", passkey.credential());
    assert_eq!(o.recorded(card).await, [named]);
}

#[tokio::test]
async fn while_the_check_is_on_only_a_registered_passkey_adds_one_or_turns_it_off() {
    let o = owned("passkey_change", &FLAG).await;
    let first = StandIn::new(ORIGIN);
    let remove = |passkey: &StandIn| format!("/passkeys/{}/remove", passkey.credential());
    for (method, path, body) in [
        (Method::GET, "/passkeys".to_owned(), None),
        (
            Method::POST,
            "/passkeys/challenge".to_owned(),
            Some(json!({"purpose": "register"})),
        ),
        (
            Method::POST,
            "/passkeys".to_owned(),
            Some(json!({"name": "phone", "created": first.create("AAAA")})),
        ),
        (Method::POST, remove(&first), None),
        (
            Method::PUT,
            "/settings/approvals/passkey".to_owned(),
            Some(json!({"on": true})),
        ),
    ] {
        let answer = send(&o.core, method, &path, OTHER_ADDRESS, body.as_ref()).await;
        assert_refused(&answer, 403, "not_owner_device");
    }

    assert_refused(&switch(&o.core, true, None).await, 409, "no_passkey");
    let made = challenge(&o.core, json!({"purpose": "register"})).await;
    let body = json!({"name": "phone", "created": first.create(&made)});
    let add = async || {
        send(
            &o.core,
            Method::POST,
            "/passkeys",
            OWNER_ADDRESS,
            Some(&body),
        )
        .await
    };
    assert_eq!(add().await, (200, json!({"id": first.credential()})));
    assert_refused(&add().await, 403, "passkey_invalid");
    let again = register(&o.core, &first, None).await;
    assert_refused(&again, 409, "passkey_known");
    assert_refused(&switch(&o.core, true, None).await, 403, "passkey_required");
    let stranger = switch(&o.core, true, Some(&StandIn::new(ORIGIN))).await;
    assert_refused(&stranger, 403, "passkey_invalid");
    assert!(!o.is_on().await, "no registered passkey signed");
    let (status, said) = switch(&o.core, true, Some(&first)).await;
    assert_eq!(status, 200, "{said}");

    let second = StandIn::new(ORIGIN);
    let alone = register(&o.core, &second, None).await;
    assert_refused(&alone, 403, "passkey_required");
    let itself = register(&o.core, &second, Some(&second)).await;
    assert_refused(&itself, 403, "passkey_invalid");
    let made = challenge(&o.core, json!({"purpose": "register"})).await;
    let signed = challenge(&o.core, json!({"purpose": "register"})).await;
    let body =
        json!({"name": "tablet", "created": second.create(&made), "passkey": first.sign(&signed)});
    let apart = send(
        &o.core,
        Method::POST,
        "/passkeys",
        OWNER_ADDRESS,
        Some(&body),
    )
    .await;
    assert_refused(&apart, 403, "passkey_invalid");
    let (status, said) = register(&o.core, &second, Some(&first)).await;
    assert_eq!(status, 200, "{said}");

    let patch = json!({"approvals": null});
    let patched = send(
        &o.core,
        Method::PATCH,
        "/settings",
        OWNER_ADDRESS,
        Some(&patch),
    )
    .await;
    assert_refused(&patched, 422, "invalid_settings");
    let path = "/settings/rollback";
    let back = send(&o.core, Method::POST, path, OWNER_ADDRESS, None).await;
    assert_refused(&back, 422, "invalid_settings");
    assert_refused(&switch(&o.core, false, None).await, 403, "passkey_required");
    let stranger = switch(&o.core, false, Some(&StandIn::new(ORIGIN))).await;
    assert_refused(&stranger, 403, "passkey_invalid");
    let adding = challenge(&o.core, json!({"purpose": "register"})).await;
    let body = json!({"on": false, "passkey": first.sign(&adding)});
    let path = "/settings/approvals/passkey";
    let reused = send(&o.core, Method::PUT, path, OWNER_ADDRESS, Some(&body)).await;
    assert_refused(&reused, 403, "passkey_invalid");
    assert!(o.is_on().await, "it was signed to add a passkey");

    let gone = send(&o.core, Method::POST, &remove(&first), OWNER_ADDRESS, None).await;
    assert_eq!(gone, (200, json!({"removed": true})));
    let removed = switch(&o.core, false, Some(&first)).await;
    assert_refused(&removed, 403, "passkey_invalid");
    let last = send(&o.core, Method::POST, &remove(&second), OWNER_ADDRESS, None).await;
    assert_refused(&last, 409, "last_passkey");

    let (status, said) = switch(&o.core, false, Some(&second)).await;
    assert_eq!(status, 200, "{said}");
    assert!(!o.is_on().await);

    // With every passkey lost, the server itself is the way back.
    let (status, said) = switch(&o.core, true, Some(&second)).await;
    assert_eq!(status, 200, "{said}");
    assert!(o.is_on().await);
    o.db.lina_core(&["passkey", "off"]);
    assert!(!o.is_on().await);
    let card = o.budget("Album").await;
    assert_eq!(approve(&o.core, card, None).await.0, 200);
}

#[tokio::test]
async fn a_core_that_lost_its_passkey_origin_approves_nothing_while_the_check_is_on() {
    let o = owned("passkey_origin", &[]).await;
    assert_refused(&switch(&o.core, true, None).await, 409, "no_passkey_origin");
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    let on = json!({"approvals": {"passkey": true}});
    shared(&o.s, async |tx| {
        let sql = "INSERT INTO public.settings (rev, by, base, settings) VALUES (1, $1, 0, $2)";
        tx.execute(sql, &[&by, &on]).await?;
        Ok(())
    })
    .await;
    let card = o.budget("Album").await;
    let signed: Value = StandIn::new(ORIGIN).sign("AAAA");
    for signed in [None, Some(&signed)] {
        let answer = approve(&o.core, card, signed).await;
        assert_refused(&answer, 409, "no_passkey_origin");
        assert_eq!(o.state(card).await, "open");
    }
}
