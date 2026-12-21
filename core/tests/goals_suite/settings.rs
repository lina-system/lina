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
        schema(
            &serde_norway::from_str(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../contracts/openapi/platform.yaml"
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
    eq! { patch(removed.etag.as_deref(), app.from, clear).await.status, 200 };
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
