use std::fs;
use std::process::Output;
use std::sync::OnceLock;

use lina_core::settings;
use lina_core::store::Store;
use reqwest::{Method, RequestBuilder};
use serde_json::{Map, Value, json};

use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN};
use crate::support::{self, Database};
use crate::{api_req, events_after, owner_cli, revise_settings, set_agents, start_gated, store};

fn schema(node: &Value) -> Value {
    match node {
        Value::Array(ns) => ns.iter().map(schema).collect(),
        Value::Object(n) => {
            let mut out: Map<String, Value> = n
                .iter()
                .filter(|(k, _)| *k != "nullable")
                .map(|(k, v)| (k.clone(), schema(v)))
                .collect();
            if n.get("nullable") == Some(&json!(true))
                && let Some(kind) = out.get_mut("type")
            {
                *kind = json!([kind.clone(), "null"]);
            }
            Value::Object(out)
        }
        _ => node.clone(),
    }
}

fn conforms(op: &str, status: u16, body: &Value) {
    static C: OnceLock<Value> = OnceLock::new();
    let c = C.get_or_init(|| {
        contract(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../contracts/openapi/platform.yaml"
        )))
    });
    conforms_to(c, op, status, body);
}

pub(crate) fn contract(yaml: &str) -> Value {
    schema(&serde_norway::from_str(yaml).unwrap())
}

pub(crate) fn conforms_to(c: &Value, op: &str, status: u16, body: &Value) {
    let (m, p) = op.split_once(' ').unwrap();
    let mut r = &c["paths"][p][m.to_lowercase()]["responses"][status.to_string()];
    if let Some(name) = r["$ref"].as_str() {
        r = &c["components"]["responses"][name.strip_prefix("#/components/responses/").unwrap()];
    }
    let mut s = r["content"]["application/json"]["schema"]
        .as_object()
        .unwrap_or_else(|| panic!("{op} no JSON {status}: {body}"))
        .clone();
    s.insert("components".into(), c["components"].clone());
    if let Err(err) = jsonschema::draft7::new(&Value::Object(s))
        .unwrap()
        .validate(body)
    {
        panic!("{op} {status}: {body} invalid: {err}");
    }
}

struct Ans {
    status: u16,
    etag: Option<String>,
    body: Value,
}
struct App {
    db: Database,
    s: Store,
    gateway: Magpie,
    core: Core,
    from: Option<&'static str>,
}
impl App {
    async fn new(name: &str) -> Self {
        let db = support::database(name);
        let (s, gateway) = (store(&db, 1).await, Magpie::start(Vec::new()));
        let (core, _) = start_gated(&db, &gateway, name);
        Self {
            db,
            s,
            gateway,
            core,
            from: Some(OWNER_ADDRESS),
        }
    }
    async fn send(&self, op: &str, req: RequestBuilder) -> Ans {
        let r = req.send().await.unwrap();
        let (status, etag) = (
            r.status().as_u16(),
            r.headers()
                .get("etag")
                .map(|e| e.to_str().unwrap().to_owned()),
        );
        let body: Value = r.json().await.unwrap();
        conforms(op, status, &body);
        Ans { status, etag, body }
    }
    fn req(&self, m: Method, p: &str, etag: Option<&str>, from: Option<&str>) -> RequestBuilder {
        let mut r = api_req(m, &self.core, p, Some(TOKEN), from);
        if let Some(e) = etag {
            r = r.header("if-match", e);
        }
        r
    }
    async fn read_as(&self, from: Option<&str>) -> Ans {
        let a = self
            .send(
                "GET /settings",
                self.req(Method::GET, "/settings", None, from),
            )
            .await;
        eq! { a.status, 200, "{}", a.body };
        a
    }
    async fn read(&self) -> Ans {
        self.read_as(self.from).await
    }
    async fn patch_as(&self, etag: Option<&str>, patch: &Value, from: Option<&str>) -> Ans {
        self.send(
            "PATCH /settings",
            self.req(Method::PATCH, "/settings", etag, from).json(patch),
        )
        .await
    }
    async fn patch(&self, e: Option<&str>, p: &Value) -> Ans {
        self.patch_as(e, p, self.from).await
    }
    async fn rb_as(&self, etag: Option<&str>, from: Option<&str>) -> Ans {
        self.send(
            "POST /settings/rollback",
            self.req(Method::POST, "/settings/rollback", etag, from),
        )
        .await
    }
    async fn rb(&self, e: Option<&str>) -> Ans {
        self.rb_as(e, self.from).await
    }
    async fn rev(&self, patch: &Value) -> String {
        revise_settings(&self.s, patch).await
    }
    async fn state(
        &self,
        revs: usize,
        before: &[(String, String, String)],
        added: &[(&str, &str)],
    ) {
        let got = sh! { &self.s, |tx| settings::settings_history(tx, 500).await }.len();
        let after = events_after(&self.s, 0).await;
        let want: Vec<_> = added
            .iter()
            .map(|(k, id)| ("settings".into(), (*k).into(), (*id).into()))
            .collect();
        eq! { (got, &after[..before.len()], &after[before.len()..]), (revs, before, want.as_slice()) };
    }
    async fn check_etag(
        &self,
        revs: usize,
        old: &str,
        newest: &str,
        rb: bool,
        patch: &Value,
    ) -> Ans {
        let before = events_after(&self.s, 0).await;
        let call = async |e: Option<&str>| {
            if rb {
                self.rb(e).await
            } else {
                self.patch(e, patch).await
            }
        };
        refused(&call(None).await, 428, "precondition_required");
        let stale = call(Some(old)).await;
        refused(&stale, 412, "stale");
        eq! { stale.etag.as_deref(), Some(newest) };
        self.state(revs, &before, &[]).await;
        let ok = call(Some(newest)).await;
        eq! { ok.status, 200, "{}", ok.body };
        ok
    }
}

fn refused(a: &Ans, st: u16, code: &str) {
    eq! { (a.status, &a.body["error"]["code"]), (st, &json!(code)), "{}", a.body };
}

#[tokio::test]
async fn thinking_levels_match_the_store_frames_and_settings_contracts() {
    use lina_core::wire::frame::{EFFORTS, Effort};

    let app = App::new("thinking_levels").await;
    let stored: Vec<String> = q1! {
        &app.s,
        "SELECT ARRAY(SELECT m[1] FROM regexp_matches(pg_get_expr(conbin, conrelid), '''([^'']+)''', 'g') m)
         FROM pg_constraint WHERE conrelid = 'world.agents'::regclass AND conname = 'agents_reasoning_effort_check'"
    };
    assert_eq!(stored, EFFORTS);
    for word in EFFORTS {
        assert_eq!(json!(word.parse::<Effort>().unwrap()), *word);
    }
    let platform: Value =
        serde_norway::from_str(include_str!("../../../contracts/openapi/platform.yaml")).unwrap();
    for name in ["ModelChoice", "IntakeSettings"] {
        let field = &platform["components"]["schemas"][name]["properties"]["reasoning_effort"];
        assert_eq!(field["enum"], json!(EFFORTS), "{name}");
    }
}

#[tokio::test]
async fn model_uses_share_the_settings_revision_and_reject_the_whole_invalid_edit() {
    let app = App::new("settings_model_uses").await;
    app.gateway
        .models_with_levels(&[("model-b", &["high"]), ("model-a", &[])]);
    let other = json!({"todos": {"ceiling": 3}});
    app.rev(&other).await;
    let path = "/settings/models/uses";
    let read = async || {
        app.send(
            "GET /settings/models/uses",
            app.req(Method::GET, path, None, app.from),
        )
        .await
    };
    let patch = async |tag: Option<&str>, from: Option<&str>, body: Value| {
        app.send(
            "PATCH /settings/models/uses",
            app.req(Method::PATCH, path, tag, from).json(&body),
        )
        .await
    };
    let first = read().await;
    eq! { first.status, 200 };
    eq! { first.body["writable"], true };
    eq! { first.body["uses"]["goal"], Value::Null };
    eq! { first.body["uses"]["judge"], Value::Null };
    eq! { first.body["uses"]["subagent"], json!({}) };
    ok! { first.body["uses"]["embedding"]["model"].is_string() };
    let choice = json!({"goal": {"model": "model-b", "reasoning_effort": "high"}});
    let old = first.etag.as_deref();
    refused(
        &patch(None, app.from, choice.clone()).await,
        428,
        "precondition_required",
    );
    refused(
        &patch(old, Some(OTHER_ADDRESS), choice.clone()).await,
        403,
        "not_owner_device",
    );
    let written = patch(old, app.from, choice.clone()).await;
    eq! { written.status, 200, "{}", written.body };
    let tag = written.etag.as_deref();
    let saved = read().await;
    eq! { saved.etag.as_deref(), tag };
    eq! { saved.body["uses"]["goal"], choice["goal"] };
    eq! { saved.body["uses"]["embedding"], first.body["uses"]["embedding"] };
    let before = events_after(&app.s, 0).await;
    refused(
        &patch(old, app.from, json!({"goal": null})).await,
        412,
        "stale",
    );
    for bad in [
        json!({
            "goal": {"model": "model-a", "reasoning_effort": "low"},
            "embedding": {"model": "model-b"}
        }),
        json!({"goal": null, "embedding": null}),
        json!({"goal": null, "unknown": {}}),
        json!({}),
        json!({"subagent": {}}),
        json!({"subagent": {"s": null}}),
        json!({"subagent": {"XL": null}, "goal": null}),
        json!({"subagent": {"M": {"model": "model-b"}}}),
        json!({"subagent": {"L": ["model-b", "high"]}}),
        json!({"goal": {"model": "model-a"}}),
        json!({"goal": ["model-a", "low"]}),
        json!({"goal": {"model": "model-a", "reasoning_effort": "low", "extra": true}}),
    ] {
        refused(&patch(tag, app.from, bad).await, 400, "invalid_model_uses");
    }
    for (model, effort) in [
        ("unlisted", "high"),
        ("model-b", "low"),
        ("model-a", "unknown"),
    ] {
        let bad = json!({"goal": {"model": model, "reasoning_effort": effort}});
        refused(
            &patch(tag, app.from, bad.clone()).await,
            422,
            "invalid_settings",
        );
        let mixed = json!({"goal": null, "subagent": {"S": choice["goal"], "M": bad["goal"]}});
        refused(&patch(tag, app.from, mixed).await, 422, "invalid_settings");
    }
    let bypass = json!({"model_uses": null, "todos": {"ceiling": 9}});
    refused(&app.patch(tag, &bypass).await, 422, "invalid_settings");
    let unchanged = patch(tag, app.from, choice.clone()).await;
    eq! { unchanged.status, 200 };
    eq! { unchanged.etag.as_deref(), tag };
    app.state(2, &before, &[]).await;
    eq! { read().await.body["uses"], saved.body["uses"] };
    let settings = app.read().await;
    eq! { settings.body["settings"]["todos"], other["todos"] };
    eq! { settings.body["settings"]["model_uses"], choice };
    eq! { patch(tag, app.from, json!({"goal": null})).await.status, 200 };
    eq! { app.read().await.body["settings"], other };
    let newest = app.read().await;
    eq! { app.rb(newest.etag.as_deref()).await.status, 200 };
    eq! { read().await.body["uses"], saved.body["uses"] };
    let restored = read().await;
    let sizes = json!({"S": choice["goal"], "L": {"model": "model-a", "reasoning_effort": "low"}});
    let both = json!({"subagent": sizes});
    let added = patch(restored.etag.as_deref(), app.from, both).await;
    eq! { added.status, 200 };
    eq! { read().await.body["uses"]["subagent"], sizes };
    let remove = json!({"subagent": {"S": null}});
    let removed = patch(added.etag.as_deref(), app.from, remove).await;
    eq! { removed.status, 200 };
    eq! { read().await.body["uses"]["subagent"], json!({"L": sizes["L"]}) };
    let clear = json!({"subagent": {"L": null}});
    let cleared = patch(removed.etag.as_deref(), app.from, clear).await;
    eq! { cleared.status, 200 };
    let judge = json!({"judge": choice["goal"]});
    let judged = patch(cleared.etag.as_deref(), app.from, judge.clone()).await;
    eq! { judged.status, 200 };
    eq! { read().await.body["uses"]["judge"], judge["judge"] };
    eq! { read().await.body["uses"]["goal"], choice["goal"] };
    let off = patch(judged.etag.as_deref(), app.from, json!({"judge": null})).await;
    eq! { off.status, 200 };
    eq! { read().await.body["uses"], saved.body["uses"] };
    eq! { app.read().await.body["settings"]["model_uses"], choice };
}

#[tokio::test]
async fn patch_and_rollback_require_newest_etag_and_reject_invalid_patches() {
    let app = App::new("settings_patch").await;
    let kept = app.read().await.etag.unwrap();
    let newest = app
        .rev(&json!({"worker": {"models": {"fallback": "codex/small"}}}))
        .await;
    let change = json!({"worker": {"models": {"fallback": "codex/large"}}});
    let before = events_after(&app.s, 0).await;
    let written = app.check_etag(1, &kept, &newest, false, &change).await;
    eq! { (&written.body["revision"]["id"], &written.body["revision"]["base"]), (&json!("r2"), &json!("r1")) };
    eq! { written.body["revision"]["by"], json!({"kind": "app", "principal": "owner@example.com", "device": "phone"}) };
    eq! { written.body["changes"], json!([{"path": "worker.models.fallback", "from": "codex/small", "to": "codex/large"}]) };
    app.state(2, &before, &[("revised", "r2")]).await;
    let read = app.read().await;
    eq! { (&read.body["revision"]["id"], &read.body["settings"], &read.body["writable"], &read.etag), (&json!("r2"), &change, &json!(true), &written.etag) };

    let app = App::new("settings_rollback").await;
    let prev = json!({"worker": {"models": {"fallback": "codex/small"}}});
    let first = app.rev(&prev).await;
    let newest = app
        .rev(&json!({"worker": {"models": {"fallback": "codex/large"}}}))
        .await;
    let before = events_after(&app.s, 0).await;
    let restored = app.check_etag(2, &first, &newest, true, &Value::Null).await;
    eq! { (&restored.body["revision"]["id"], &restored.body["revision"]["base"], &restored.body["revision"]["by"]["kind"]), (&json!("r3"), &json!("r2"), &json!("rollback")) };
    eq! { restored.body["changes"], json!([{"path": "worker.models.fallback", "from": "codex/large", "to": "codex/small"}]) };
    app.state(3, &before, &[("rolled_back", "r3")]).await;
    let read = app.read().await;
    eq! { (&read.body["revision"]["id"], &read.body["settings"], &read.etag), (&json!("r3"), &prev, &restored.etag) };
    let before = events_after(&app.s, 0).await;
    let invalid = json!({"worker": {"default_runner": "nobody", "runners": {"codex": {"type": "command", "env": {"A": "b"}}}}});
    let bad = app.patch(read.etag.as_deref(), &invalid).await;
    refused(&bad, 422, "invalid_settings");
    let msg = bad.body["error"]["message"].as_str().unwrap();
    ok! { msg.starts_with("worker.runners.codex.env: ") && msg.ends_with(" (+1 more)"), "{msg}" };
    app.state(3, &before, &[]).await;
    // lina#1826: an external agent is never the default; only a goal names it, on a task.
    let as_default = json!({"worker": {"default_runner": "omo"}});
    let bad = app.patch(read.etag.as_deref(), &as_default).await;
    refused(&bad, 422, "invalid_settings");
    let msg = bad.body["error"]["message"].as_str().unwrap();
    ok! { msg.starts_with("worker.default_runner: omo is an external agent"), "{msg}" };
}

#[tokio::test]
async fn the_ceiling_and_the_set_times_are_stored_and_a_bad_time_or_no_time_is_refused() {
    let app = App::new("settings_todos").await;
    let etag = app
        .rev(&json!({"worker": {"default_runner": "claude"}}))
        .await;
    let todos = json!({"ceiling": 2, "times": ["00:00", "19:30", "23:59"]});
    let written = app.patch(Some(&etag), &json!({"todos": todos})).await;
    eq! { written.status, 200, "{}", written.body };
    let read = app.read().await;
    eq! { read.body["settings"]["todos"], todos };
    #[rustfmt::skip]
    let bads = [(json!({"times": ["09:00", "24:00"]}), "todos.times[1]: must be a time HH:MM"), (json!({"times": ["9:00"]}), "todos.times[0]: must be a time HH:MM"), (json!({"times": []}), "todos.times: at least one time"), (json!({"ceiling": 0}), "todos.ceiling: must be a whole number of at least 1")];
    for (patch, fault) in bads {
        let bad = app
            .patch(read.etag.as_deref(), &json!({"todos": patch}))
            .await;
        refused(&bad, 422, "invalid_settings");
        eq! { bad.body["error"]["message"], fault };
    }
    eq! { sh! { &app.s, |tx| settings::settings_history(tx, 500).await }.len(), 2 };
}

#[tokio::test]
async fn spending_limits_outlive_a_restart_and_a_refused_change_leaves_them_in_force() {
    let app = App::new("settings_spending").await;
    let unset = app.read().await;
    let defaults = json!({"day": 120_000_000, "month": 600_000_000, "margin_percent": 50});
    eq! { (&unset.body["spending"], unset.body["settings"].get("spending")), (&defaults, None) };
    let unset_etag = unset.etag.as_deref();
    let partial = app
        .patch(unset_etag, &json!({"spending": {"day": 1}}))
        .await;
    refused(&partial, 422, "invalid_settings");
    let limits = json!({"day": 5_000_000, "month": 40_000_000, "margin_percent": 0});
    let written = app.patch(unset_etag, &json!({"spending": limits})).await;
    eq! { written.status, 200, "{}", written.body };

    let App {
        db,
        s,
        gateway,
        core,
        from,
    } = app;
    drop(core);
    let (core, _) = start_gated(&db, &gateway, "settings_spending_restart");
    let app = App {
        db,
        s,
        gateway,
        core,
        from,
    };
    let saved = app.read().await;
    eq! { (&saved.body["spending"], &saved.body["settings"]["spending"]), (&limits, &limits) };

    let before = events_after(&app.s, 0).await;
    let etag = saved.etag.as_deref();
    for (bad, fault) in [
        (
            json!({"day": -1}),
            "spending.day: must be a whole number from 0 to 9007199254740991",
        ),
        (
            json!({"day": 1.5}),
            "spending.day: must be a whole number from 0 to 9007199254740991",
        ),
        (
            json!({"month": 9_007_199_254_740_992_i64}),
            "spending.month: must be a whole number from 0 to 9007199254740991",
        ),
        (
            json!({"margin_percent": 2_147_483_648_i64}),
            "spending.margin_percent: must be a whole number from 0 to 2147483647",
        ),
        (json!({"month": null}), "spending.month: required"),
    ] {
        let bad = app.patch(etag, &json!({"spending": bad})).await;
        refused(&bad, 422, "invalid_settings");
        eq! { bad.body["error"]["message"], fault };
    }
    let raised = json!({"spending": {"day": 90_000_000}});
    refused(&app.patch(unset_etag, &raised).await, 412, "stale");
    for from in [Some(OTHER_ADDRESS), None] {
        refused(
            &app.patch_as(etag, &raised, from).await,
            403,
            "not_owner_device",
        );
    }
    app.state(1, &before, &[]).await;
    eq! { app.read().await.body["spending"], limits };

    let cleared = app.patch(etag, &json!({"spending": null})).await;
    eq! { cleared.status, 200, "{}", cleared.body };
    eq! { app.read().await.body["spending"], defaults };
}

#[tokio::test]
async fn a_change_from_a_device_that_is_not_the_owner_s_is_refused_and_writes_nothing() {
    let app = App::new("settings_gate").await;
    let newest = app
        .rev(&json!({"worker": {"models": {"fallback": "codex/small"}}}))
        .await;
    let (before, change) = (
        events_after(&app.s, 0).await,
        json!({"worker": {"models": {"fallback": "codex/large"}}}),
    );
    for from in [Some(OTHER_ADDRESS), None] {
        eq! { app.read_as(from).await.body["writable"], false, "{from:?}" };
        refused(
            &app.patch_as(Some(&newest), &change, from).await,
            403,
            "not_owner_device",
        );
        refused(
            &app.rb_as(Some(&newest), from).await,
            403,
            "not_owner_device",
        );
    }
    app.state(1, &before, &[]).await;
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n a picture of the person";
fn person_set(db: &Database, args: &[&str]) -> Output {
    owner_cli(db, &[&["person", "set"], args].concat())
}
fn person_ok(db: &Database, args: &[&str]) {
    let out = person_set(db, args);
    ok! { out.status.success(), "{}", String::from_utf8_lossy(&out.stderr) };
}

fn person_shown(db: &Database) -> String {
    let out = owner_cli(db, &["person", "show"]);
    ok! { out.status.success(), "{}", String::from_utf8_lossy(&out.stderr) };
    String::from_utf8(out.stdout).unwrap()
}

/// What an installer reads to tell a person who is set up from one who is not.
#[tokio::test]
async fn person_show_prints_nothing_before_the_person_is_set_and_one_line_after() {
    let app = App::new("settings_person_show").await;
    set_agents(&app.db, &["alpha", "beta"]);

    eq! { person_shown(&app.db), "" };
    person_ok(
        &app.db,
        &["--lina-agent", "alpha", "--name", "Ada Lovelace"],
    );
    eq! { person_shown(&app.db), "alpha\t\tAda Lovelace\n" };
    person_ok(&app.db, &["--watch-agent", "beta"]);
    eq! { person_shown(&app.db), "alpha\tbeta\tAda Lovelace\n" };
}

#[tokio::test]
async fn the_settings_read_names_the_lina_agent_and_the_person() {
    let app = App::new("settings_person").await;
    set_agents(&app.db, &["alpha", "beta"]);
    app.db.lina_core(&["agent", "set", "ghost"]);

    let unset = app.read().await;
    for k in ["lina_agent", "person_name", "person_picture"] {
        ok! { unset.body.get(k).is_none(), "{}", unset.body };
    }
    person_ok(&app.db, &["--lina-agent", "alpha", "--name", "Ada"]);
    let named = app.read().await;
    eq! { (&named.body["lina_agent"], named.body.get("front_agent"), &named.body["person_name"], named.body.get("person_picture")), (&json!("alpha"), None, &json!("Ada"), None) };
    person_ok(&app.db, &["--name", "Ada Lovelace"]);
    let before_move = app.read().await;
    eq! { before_move.body["lina_agent"], "alpha" };
    person_ok(&app.db, &["--lina-agent", "beta"]);
    let kept = app.read().await;
    eq! { (&kept.body["lina_agent"], &kept.body["person_name"], kept.body.get("watch_agent")), (&json!("beta"), &json!("Ada Lovelace"), None) };
    ne! { before_move.etag, kept.etag };
    person_ok(&app.db, &["--watch-agent", "alpha"]);
    let watching = app.read().await;
    eq! { (&watching.body["watch_agent"], &watching.body["lina_agent"]), (&json!("alpha"), &json!("beta")) };
    ne! { kept.etag, watching.etag };

    for (flag, id) in [
        ("--lina-agent", "ghost"),
        ("--lina-agent", "nobody"),
        ("--watch-agent", "ghost"),
        ("--watch-agent", "nobody"),
    ] {
        let out = person_set(&app.db, &[flag, id, "--name", "Other"]);
        ok! { !out.status.success() && String::from_utf8_lossy(&out.stderr).contains(&format!("no agent has the id {id}")), "{id}" };
        let still = app.read().await;
        eq! { (&still.body["lina_agent"], &still.body["watch_agent"], &still.body["person_name"]), (&json!("beta"), &json!("alpha"), &json!("Ada Lovelace")), "{id}" };
    }

    let folder = app.core.home.join("person");
    fs::create_dir_all(&folder).unwrap();
    fs::write(app.core.home.join("elsewhere.png"), PNG).unwrap();
    std::os::unix::fs::symlink(
        app.core.home.join("elsewhere.png"),
        folder.join("avatar.png"),
    )
    .unwrap();
    ok! { app.read().await.body.get("person_picture").is_none() };
    let av = async |etag: Option<&str>| {
        let mut r = api_req(Method::GET, &app.core, "/person/avatar", Some(TOKEN), None);
        if let Some(e) = etag {
            r = r.header("if-none-match", e);
        }
        r.send().await.unwrap()
    };
    let linked = av(None).await;
    eq! { (linked.status().as_u16(), linked.json::<Value>().await.unwrap()["error"]["code"].clone()), (404, json!("unknown_avatar")) };
    fs::remove_file(folder.join("avatar.png")).unwrap();

    fs::write(folder.join("avatar.png"), PNG).unwrap();
    let shown = app.read().await;
    eq! { shown.body["person_picture"], true };
    let pic = av(None).await;
    eq! { (pic.status().as_u16(), pic.headers()["content-type"].to_str().unwrap(), pic.headers()["cache-control"].to_str().unwrap()), (200, "image/png", "private, max-age=3600") };
    let etag = pic.headers()["etag"].to_str().unwrap().to_owned();
    eq! { pic.bytes().await.unwrap(), PNG };
    eq! { av(Some(&etag)).await.status(), 304 };

    eq! { app.patch(shown.etag.as_deref(), &json!({"worker": {"default_runner": "claude"}})).await.status, 200 };
    let after = app.read().await;
    eq! { (&after.body["lina_agent"], &after.body["person_name"], &after.body["person_picture"]), (&json!("beta"), &json!("Ada Lovelace"), &json!(true)) };
    refused(
        &app.patch(after.etag.as_deref(), &json!({"lina_agent": "alpha"}))
            .await,
        422,
        "invalid_settings",
    );
    let still = app.read().await;
    eq! { (&still.body["lina_agent"], still.body.get("front_agent")), (&json!("beta"), None) };
}

pub(crate) fn conforms_world(op: &str, status: u16, body: &Value) {
    static C: OnceLock<Value> = OnceLock::new();
    let c = C.get_or_init(|| {
        schema(
            &serde_norway::from_str(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../contracts/openapi/world.yaml"
            )))
            .unwrap(),
        )
    });
    let (m, p) = op.split_once(' ').unwrap();
    let mut r = &c["paths"][p][m.to_lowercase()]["responses"][status.to_string()];
    if let Some(name) = r["$ref"].as_str() {
        r = &c["components"]["responses"][name.strip_prefix("#/components/responses/").unwrap()];
    }
    let mut s = r["content"]["application/json"]["schema"]
        .as_object()
        .unwrap_or_else(|| panic!("{op} no JSON {status}: {body}"))
        .clone();
    s.insert("components".into(), c["components"].clone());
    if let Err(err) = jsonschema::draft7::new(&Value::Object(s))
        .unwrap()
        .validate(body)
    {
        panic!("{op} {status}: {body} invalid: {err}");
    }
}

pub(super) fn conforms_goals(op: &str, status: u16, body: &Value) {
    static C: OnceLock<Value> = OnceLock::new();
    let c = C.get_or_init(|| {
        schema(
            &serde_norway::from_str(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../contracts/openapi/goals.yaml"
            )))
            .unwrap(),
        )
    });
    let (m, p) = op.split_once(' ').unwrap();
    let mut r = &c["paths"][p][m.to_lowercase()]["responses"][status.to_string()];
    if let Some(name) = r["$ref"].as_str() {
        r = &c["components"]["responses"][name.strip_prefix("#/components/responses/").unwrap()];
    }
    let mut s = r["content"]["application/json"]["schema"]
        .as_object()
        .unwrap_or_else(|| panic!("{op} no JSON {status}: {body}"))
        .clone();
    s.insert("components".into(), c["components"].clone());
    if let Err(err) = jsonschema::draft7::new(&Value::Object(s))
        .unwrap()
        .validate(body)
    {
        panic!("{op} {status}: {body} invalid: {err}");
    }
}

#[tokio::test]
async fn skill_transfer_route_requires_owner_fresh_grants_and_explicit_selection() {
    use lina_core::goals::agent_skills::{self, RevisionDraft};
    use lina_core::goals::run_skills::SkillFile;
    use lina_core::store::AgentId;

    let app = App::new("settings_skill_transfer").await;
    set_agents(&app.db, &["muse", "beta"]);
    let muse = AgentId::new("muse");
    let beta = AgentId::new("beta");
    let skill_md = |name: &str, body: &str| {
        vec![SkillFile {
            path: "SKILL.md".into(),
            content: format!("---\nname: {name}\ndescription: Method.\n---\n{body}\n").into_bytes(),
            executable: false,
        }]
    };
    let (selected, _unselected) = app
        .s
        .scoped(&muse, async |tx| {
            let a = agent_skills::create_skill(
                tx,
                "close-books",
                &skill_md("close-books", "Muse v1."),
                None,
                "seed",
            )
            .await
            .unwrap();
            let b = agent_skills::create_skill(
                tx,
                "private-notes",
                &skill_md("private-notes", "Do not copy."),
                None,
                "seed",
            )
            .await
            .unwrap();
            Ok((a, b))
        })
        .await
        .unwrap();

    // Ordinary reassignment copies no skills automatically.
    let assign = api_req(
        Method::PUT,
        &app.core,
        "/responsibilities",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"area": "accounts", "agent": "beta", "default": true}))
    .send()
    .await
    .unwrap();
    eq! { assign.status(), 200 };
    let after_assign = app
        .s
        .scoped(&beta, async |tx| {
            Ok(agent_skills::list_active_skills(tx).await.unwrap())
        })
        .await
        .unwrap();
    eq! { after_assign.len(), 0 };

    // Non-owner device is refused.
    let denied = api_req(
        Method::POST,
        &app.core,
        "/goals/skills/transfer",
        Some(TOKEN),
        Some(OTHER_ADDRESS),
    )
    .json(&json!({"from_agent": "muse", "to_agent": "beta", "area": "accounts", "skill_ids": [selected.skill_id]}))
    .send()
    .await
    .unwrap();
    eq! { denied.status(), 403 };

    // Missing fresh Desk grant for receiving agent is refused.
    let ungranted = api_req(
        Method::POST,
        &app.core,
        "/goals/skills/transfer",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({
        "from_agent": "muse",
        "to_agent": "beta",
        "area": "accounts",
        "skill_ids": [selected.skill_id],
        "required_source_grants": [{"file": {"repo": "docs", "path": "ledger.md"}, "born": "b1"}],
    }))
    .send()
    .await
    .unwrap();
    eq! { ungranted.status(), 403 };

    // Explicit owner selection copies only the chosen skill with provenance.
    let ok = api_req(
        Method::POST,
        &app.core,
        "/goals/skills/transfer",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"from_agent": "muse", "to_agent": "beta", "area": "accounts", "skill_ids": [selected.skill_id]}))
    .send()
    .await
    .unwrap();
    eq! { ok.status(), 200 };
    let body: Value = ok.json().await.unwrap();
    conforms_goals("POST /goals/skills/transfer", 200, &body);
    eq! { body["transferred"].as_array().unwrap().len(), 1 };
    eq! { body["transferred"][0]["name"], "close-books" };

    let beta_skills = app
        .s
        .scoped(&beta, async |tx| {
            Ok(agent_skills::list_active_skills(tx).await.unwrap())
        })
        .await
        .unwrap();
    eq! { beta_skills.len(), 1 };
    eq! { beta_skills[0].name, "close-books" };
    eq! { beta_skills[0].origin, "transferred_copy" };
    let prov = beta_skills[0].provenance.as_ref().unwrap();
    eq! { prov.source_agent_id, "muse" };
    eq! { prov.source_skill_id, selected.skill_id };
    eq! { prov.source_version, 1 };

    // Receiving agent can edit its copied skill independently without mutating the sender's copy.
    let beta_files = skill_md("close-books", "Beta v2.");
    let beta_ev = agent_skills::check_revision(
        "close-books",
        &beta_files,
        &Default::default(),
        None,
        agent_skills::DEFAULT_CHECK_LIMIT,
    )
    .await;
    ok! { beta_ev.passed };
    app.s
        .scoped(&beta, async |tx| {
            let rev = agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id: beta_skills[0].skill_id,
                    base_version: 1,
                    files: &beta_files,
                    summary: "Beta update",
                    source_run_id: None,
                },
            )
            .await
            .unwrap();
            ok! { agent_skills::record_check(tx, rev.revision_id, &beta_ev).await.unwrap() };
            let v2 = agent_skills::promote_revision(tx, rev.revision_id)
                .await
                .unwrap();
            eq! { v2.version, 2 };
            Ok(())
        })
        .await
        .unwrap();
    let muse_still_v1 = app
        .s
        .scoped(&muse, async |tx| {
            Ok(agent_skills::get_active(tx, selected.skill_id)
                .await
                .unwrap()
                .unwrap())
        })
        .await
        .unwrap();
    eq! { muse_still_v1.version, 1 };
}

#[tokio::test]
async fn responsibilities_routes_gate_writes_update_settings_etag_and_route_unaddressed_intake() {
    let app = App::new("settings_responsibilities").await;
    set_agents(&app.db, &["muse", "beta"]);

    let initial = app.read().await;
    ok! { initial.body.get("responsibilities").is_none(), "{}", initial.body };

    let list0 = api_req(
        Method::GET,
        &app.core,
        "/responsibilities",
        Some(TOKEN),
        None,
    )
    .send()
    .await
    .unwrap();
    eq! { list0.status(), 200 };
    let list0_body: Value = list0.json().await.unwrap();
    conforms_world("GET /responsibilities", 200, &list0_body);
    eq! { list0_body, json!({"areas": []}) };

    // Non-owner device cannot mutate responsibilities.
    let denied = api_req(
        Method::PUT,
        &app.core,
        "/responsibilities",
        Some(TOKEN),
        Some(OTHER_ADDRESS),
    )
    .json(&json!({"area": "Accounts", "keywords": ["statement"], "agent": "muse"}))
    .send()
    .await
    .unwrap();
    eq! { denied.status(), 403 };

    // Unaddressed intake without a matching default or lead refuses clearly.
    let missing = api_req(Method::POST, &app.core, "/intake", Some(TOKEN), Some(OWNER_ADDRESS))
        .json(&json!({"request_key": "unaddr-none", "agent": "", "source": "owner", "text": "Check October statement"}))
        .send()
        .await
        .unwrap();
    eq! { missing.status(), 400 };

    // Owner assigns Accounts to muse (first assignment becomes default).
    let before_put1 = events_after(&app.s, 0).await;
    let put1 = api_req(
        Method::PUT,
        &app.core,
        "/responsibilities",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"area": "Accounts", "label": "Accounts", "keywords": ["statement"], "agent": "muse"}))
    .send()
    .await
    .unwrap();
    eq! { put1.status(), 200 };
    let put1_body: Value = put1.json().await.unwrap();
    conforms_world("PUT /responsibilities", 200, &put1_body);
    eq! { put1_body["default_agent"], "muse" };
    eq! {
        events_after(&app.s, 0).await[before_put1.len()..],
        [("agents".into(), "responsibilities".into(), "muse".into())]
    };

    // Adding beta with default omitted leaves muse as default.
    let put2 = api_req(
        Method::PUT,
        &app.core,
        "/responsibilities",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"area": "accounts", "agent": "beta"}))
    .send()
    .await
    .unwrap();
    eq! { put2.status(), 200 };
    let put2_body: Value = put2.json().await.unwrap();
    conforms_world("PUT /responsibilities", 200, &put2_body);
    eq! { put2_body["default_agent"], "muse" };
    eq! { put2_body["agents"], json!(["muse", "beta"]) };

    // GET /settings includes responsibilities and rotates ETag (so PATCH /settings still accepts the fresh ETag).
    let with_resp = app.read().await;
    ne! { initial.etag, with_resp.etag };
    eq! { with_resp.body["responsibilities"][0]["default_agent"], "muse" };
    eq! { app.patch(with_resp.etag.as_deref(), &json!({"worker": {"default_runner": "claude"}})).await.status, 200 };

    // Unaddressed intake routes to muse.
    let routed = api_req(Method::POST, &app.core, "/intake", Some(TOKEN), Some(OWNER_ADDRESS))
        .json(&json!({"request_key": "unaddr-muse", "agent": "", "source": "owner", "text": "Check October statement"}))
        .send()
        .await
        .unwrap();
    eq! { routed.status(), 200 };
    let routed_body: Value = routed.json().await.unwrap();
    eq! { routed_body["agent"], "muse" };

    // Direct one-off, unclear, and non-owner chat messages to beta never change the standing default.
    let talk_send = async |from: &str, text: &str| {
        let r = api_req(
            Method::POST,
            &app.core,
            "/agents/beta/talk",
            Some(TOKEN),
            Some(from),
        )
        .json(&json!({"parts": [{"type": "text", "text": text}]}))
        .send()
        .await
        .unwrap();
        eq! { r.status(), 200 };
        let _ = r.bytes().await.unwrap();
    };
    talk_send(OWNER_ADDRESS, "Check just this one statement for October.").await;
    eq! { app.read().await.body["responsibilities"][0]["default_agent"], "muse" };
    talk_send(OWNER_ADDRESS, "Maybe handle future statements?").await;
    eq! { app.read().await.body["responsibilities"][0]["default_agent"], "muse" };
    talk_send(OWNER_ADDRESS, "From now on, muse handles accounts.").await;
    eq! { app.read().await.body["responsibilities"][0]["default_agent"], "muse" };
    talk_send(OWNER_ADDRESS, "Use larger text for future statements.").await;
    eq! { app.read().await.body["responsibilities"][0]["default_agent"], "muse" };
    talk_send(OTHER_ADDRESS, "Handle future statements from now on.").await;
    eq! { app.read().await.body["responsibilities"][0]["default_agent"], "muse" };

    // Explicit owner-device standing reassignment in beta's chat updates settings, leaves original words intact,
    // and routes the next unaddressed statement to beta.
    let before_chat = events_after(&app.s, 0).await;
    let reassign = "Handle future statements from now on.";
    talk_send(OWNER_ADDRESS, reassign).await;
    let after_chat_reassign = app.read().await;
    ne! { with_resp.etag, after_chat_reassign.etag };
    eq! { after_chat_reassign.body["responsibilities"][0]["default_agent"], "beta" };
    ok! {
        events_after(&app.s, 0).await[before_chat.len()..]
            .contains(&("agents".into(), "responsibilities".into(), "beta".into()))
    };
    let beta_saved = app
        .s
        .scoped(&lina_core::store::AgentId::new("beta"), async |tx| {
            Ok(tx
                .query_one(
                    "SELECT content FROM talk.messages WHERE agent_id = 'beta' AND role = 'user' AND content LIKE '%future statements from now on%' ORDER BY message_id DESC LIMIT 1",
                    &[],
                )
                .await?
                .get::<_, String>(0))
        })
        .await
        .unwrap();
    ok! { beta_saved.ends_with(reassign), "{beta_saved}" };

    // Reset default back to muse via PUT, then promote beta via PUT to verify both paths agree.
    let reset = api_req(
        Method::PUT,
        &app.core,
        "/responsibilities",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"area": "accounts", "agent": "muse", "default": true}))
    .send()
    .await
    .unwrap();
    eq! { reset.status(), 200 };
    eq! { app.read().await.body["responsibilities"][0]["default_agent"], "muse" };

    // Overlapping retry whose preparation finished before the winner committed must not
    // overwrite a newer default once commit_prepared acquires lock_request_key and sees it.
    let dup_id = uuid::Uuid::new_v4();
    let dup_key = format!("talk:beta:{dup_id}");
    let (mut blocker, blocker_conn) =
        tokio_postgres::connect(&app.db.owner_dsn(), tokio_postgres::NoTls)
            .await
            .unwrap();
    tokio::spawn(async move {
        let _ = blocker_conn.await;
    });
    let (probe, probe_conn) = tokio_postgres::connect(&app.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = probe_conn.await;
    });
    let blocker_tx = blocker.transaction().await.unwrap();
    blocker_tx
        .execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&dup_key],
        )
        .await
        .unwrap();
    let dup_req = api_req(
        Method::POST,
        &app.core,
        "/agents/beta/talk",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"id": dup_id, "parts": [{"type": "text", "text": reassign}]}));
    let dup_task = tokio::spawn(async move {
        let r = dup_req.send().await.unwrap();
        eq! { r.status(), 200 };
        let _ = r.bytes().await.unwrap();
    });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: bool = probe
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted)",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if waiting {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "overlapping retry never reached lock_request_key"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    blocker_tx
        .execute(
            "INSERT INTO public.intake_decisions (request_key, agent, source, speaker_kind, route, decided_by, timeline_line)
             VALUES ($1, 'beta', 'owner', 'owner', 'pass', 'rule:pass', 'winner')",
            &[&dup_key],
        )
        .await
        .unwrap();
    blocker_tx.commit().await.unwrap();
    dup_task.await.unwrap();
    eq! { app.read().await.body["responsibilities"][0]["default_agent"], "muse" };

    // Promoting beta makes beta default and updates GET /settings.
    let put3 = api_req(
        Method::PUT,
        &app.core,
        "/responsibilities",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"area": "accounts", "agent": "beta", "default": true}))
    .send()
    .await
    .unwrap();
    eq! { put3.status(), 200 };
    let put3_body: Value = put3.json().await.unwrap();
    eq! { put3_body["default_agent"], "beta" };
    let after_promote = app.read().await;
    ne! { with_resp.etag, after_promote.etag };
    eq! { after_promote.body["responsibilities"][0]["default_agent"], "beta" };

    let routed2 = api_req(Method::POST, &app.core, "/intake", Some(TOKEN), Some(OWNER_ADDRESS))
        .json(&json!({"request_key": "unaddr-beta", "agent": "", "source": "owner", "text": "Check November statement"}))
        .send()
        .await
        .unwrap();
    eq! { routed2.status(), 200 };
    let routed2_body: Value = routed2.json().await.unwrap();
    eq! { routed2_body["agent"], "beta" };

    // Non-owner cannot delete; owner deletes and GET /settings updates.
    let del_denied = api_req(
        Method::DELETE,
        &app.core,
        "/responsibilities?area=accounts&agent=beta",
        Some(TOKEN),
        Some(OTHER_ADDRESS),
    )
    .send()
    .await
    .unwrap();
    eq! { del_denied.status(), 403 };
    let before_del = events_after(&app.s, 0).await;
    let del_ok = api_req(
        Method::DELETE,
        &app.core,
        "/responsibilities?area=accounts&agent=beta",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .send()
    .await
    .unwrap();
    eq! { del_ok.status(), 200 };
    let del_body: Value = del_ok.json().await.unwrap();
    conforms_world("DELETE /responsibilities", 200, &del_body);
    eq! { del_body, json!({"ok": true, "removed": true}) };
    ok! {
        events_after(&app.s, 0).await[before_del.len()..]
            .contains(&("agents".into(), "responsibilities".into(), "beta".into()))
    };
}

#[tokio::test]
async fn kit_settings_save_reset_rollback_and_reject_capabilities_or_non_owner() {
    let app = App::new("settings_kits").await;
    let initial = app.read().await;
    eq! { initial.body["revision"]["id"], "r0" };
    ok! { initial.body["settings"].get("kits").is_none() };

    let research = json!({
        "sources": {
            "preferred": [
                "Harbor Town Hydrological Digest",
                "https://records.example/water"
            ]
        }
    });
    let operations = json!({
        "machines": ["harbor-ops"],
        "services": [{"name": "harbor-web", "machine": "harbor-ops", "check": "http"}],
        "thresholds": {"recover_within_seconds": 90}
    });
    let first_patch = json!({"kits": {"research": research, "operations": operations}});

    // Non-owner / unauthenticated device (including any model/worker attempt) cannot edit kit settings.
    for from in [Some(OTHER_ADDRESS), None] {
        refused(
            &app.patch_as(initial.etag.as_deref(), &first_patch, from)
                .await,
            403,
            "not_owner_device",
        );
    }

    let before = events_after(&app.s, 0).await;
    let saved = app.patch(initial.etag.as_deref(), &first_patch).await;
    eq! { saved.status, 200, "{}", saved.body };
    eq! { saved.body["revision"]["id"], "r1" };
    app.state(1, &before, &[("revised", "r1")]).await;
    let read = app.read().await;
    eq! { read.body["settings"]["kits"]["research"], research };
    eq! { read.body["settings"]["kits"]["operations"], operations };

    // Reject settings that add capabilities beyond the manifest or violate kit validation.
    let bad_patches = [
        json!({"kits": {"code": {}}}),
        json!({"kits": {"image": {}}}),
        json!({"kits": {"research": {"outbound": ["stats.example"]}}}),
        json!({"kits": {"research": {"secrets": ["STATS_KEY"]}}}),
        json!({"kits": {"research": {"paid_tools": [{"tool": "stats.query"}]}}}),
        json!({"kits": {"research": {"permissions": ["sign_in"]}}}),
        json!({"kits": {"research": {"ask_first": []}}}),
        json!({"kits": {"research": {"writes": ["upload"]}}}),
        json!({"kits": {"research": {"tools": ["bash"]}}}),
        json!({"kits": {"research": {"machine": {"gpu_memory": 8000}}}}),
        json!({"kits": {"research": {"sources": {"preferred": ["https://owner:secret@records.example/water"]}}}}),
        json!({"kits": {"research": {"sources": {"preferred": ["ftp://records.example/water"]}}}}),
        json!({"kits": {"research": {"sources": {"preferred": ["line1\nline2"]}}}}),
        json!({"kits": {"research": {"sources": {"preferred": ["   "]}}}}),
        json!({"kits": {"operations": {"outbound": ["status.example"]}}}),
        json!({"kits": {"operations": {"secrets": ["OPS_KEY"]}}}),
        json!({"kits": {"operations": {"paid_tools": [{"tool": "gpu.rent"}]}}}),
        json!({"kits": {"operations": {"permissions": ["reboot"]}}}),
        json!({"kits": {"operations": {"ask_first": []}}}),
        json!({"kits": {"operations": {"machines": ["harbor-ops"], "services": [{"name": "web", "machine": "missing", "check": "http"}], "thresholds": {"recover_within_seconds": 60}}}}),
        json!({"kits": {"operations": {"machines": ["harbor-ops"], "services": [{"name": "web", "machine": "harbor-ops", "check": "http"}, {"name": "web", "machine": "harbor-ops", "check": "tcp"}], "thresholds": {"recover_within_seconds": 60}}}}),
        json!({"kits": {"operations": {"machines": ["https://harbor.example"], "services": [], "thresholds": {"recover_within_seconds": 60}}}}),
        json!({"kits": {"operations": {"machines": ["harbor-ops"], "services": [], "thresholds": {"recover_within_seconds": 0}}}}),
        json!({"kits": {"operations": {"machines": ["harbor-ops"], "services": [], "thresholds": {"recover_within_seconds": 4_294_967_296i64}}}}),
    ];
    for bad in bad_patches {
        let resp = app.patch(read.etag.as_deref(), &bad).await;
        refused(&resp, 422, "invalid_settings");
    }
    eq! { sh! { &app.s, |tx| settings::settings_history(tx, 500).await }.len(), 1 };

    // Reset research back to sample while keeping operations, then roll back to restore research.
    let reset = app
        .patch(read.etag.as_deref(), &json!({"kits": {"research": null}}))
        .await;
    eq! { reset.status, 200, "{}", reset.body };
    eq! { reset.body["revision"]["id"], "r2" };
    let after_reset = app.read().await;
    ok! { after_reset.body["settings"]["kits"].get("research").is_none() };
    eq! { after_reset.body["settings"]["kits"]["operations"], operations };

    let rolled = app.rb(after_reset.etag.as_deref()).await;
    eq! { rolled.status, 200, "{}", rolled.body };
    eq! { rolled.body["revision"]["id"], "r3" };
    let after_rb = app.read().await;
    eq! { after_rb.body["settings"]["kits"]["research"], research };
    eq! { after_rb.body["settings"]["kits"]["operations"], operations };
}
