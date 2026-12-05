//! The settings writes of `lina-core serve` (lina#1107): a merge patch and a rollback, each made on the newest ETag,
//! stored as one new revision with one `settings` event, and taken only from one of the owner's devices. The real
//! binary against a test store, behind the gate of a fake tailscale; every answer is checked against
//! docs/api/settings-client.yaml.

use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "these tests start the core only behind the gate")]
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::process;
use std::sync::OnceLock;

use lina_core::store::Store;
use lina_core::work::{self, SettingsEdit, SettingsWrite};
use magpie::Magpie;
use reqwest::{Method, RequestBuilder};
use serde_json::{Map, Value, json};
use server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;

/// OpenAPI 3.0 `nullable: true` beside a `type`, as JSON Schema's `type: [t, "null"]`.
fn json_schema(node: &Value) -> Value {
    match node {
        Value::Array(nodes) => nodes.iter().map(json_schema).collect(),
        Value::Object(node) => {
            let mut out: Map<String, Value> = node
                .iter()
                .filter(|(key, _)| *key != "nullable")
                .map(|(key, value)| (key.clone(), json_schema(value)))
                .collect();
            if node.get("nullable") == Some(&json!(true))
                && let Some(kind) = out.get_mut("type")
            {
                *kind = json!([kind.clone(), "null"]);
            }
            Value::Object(out)
        }
        _ => node.clone(),
    }
}

fn contract() -> &'static Value {
    static CONTRACT: OnceLock<Value> = OnceLock::new();
    CONTRACT.get_or_init(|| {
        let text = include_str!("../../../docs/api/settings-client.yaml");
        json_schema(&serde_norway::from_str(text).unwrap())
    })
}

/// The contract declares this status for the operation, with a JSON body this one is valid against.
fn conforms(operation: &str, status: u16, body: &Value) {
    let contract = contract();
    let (method, path) = operation.split_once(' ').unwrap();
    let mut response =
        &contract["paths"][path][method.to_lowercase()]["responses"][status.to_string()];
    if let Some(name) = response["$ref"].as_str() {
        let name = name.strip_prefix("#/components/responses/").unwrap();
        response = &contract["components"]["responses"][name];
    }
    let mut schema = response["content"]["application/json"]["schema"]
        .as_object()
        .unwrap_or_else(|| panic!("{operation} declares no JSON {status}: {body}"))
        .clone();
    schema.insert("components".into(), contract["components"].clone());
    let validator = jsonschema::draft7::new(&Value::Object(schema)).unwrap();
    if let Err(error) = validator.validate(body) {
        panic!("{operation} {status}: {body} is not valid: {error}");
    }
}

/// One answer of the core, already checked against the contract.
struct Answer {
    status: u16,
    etag: Option<String>,
    body: Value,
}

/// The app on one device: requests with the token, from this tailnet address when there is one.
struct App<'a> {
    core: &'a Core,
    from: Option<&'a str>,
}

impl App<'_> {
    fn request(&self, method: Method, path: &str, if_match: Option<&str>) -> RequestBuilder {
        let base = self.core.agents.strip_suffix("/agents").unwrap();
        let mut request = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .request(method, format!("{base}{path}"))
            .header("x-hermes-session-token", TOKEN);
        if let Some(address) = self.from {
            request = request.header("x-forwarded-for", address);
        }
        if let Some(etag) = if_match {
            request = request.header("if-match", etag);
        }
        request
    }

    async fn send(&self, operation: &str, request: RequestBuilder) -> Answer {
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get("etag")
            .map(|etag| etag.to_str().unwrap().to_owned());
        let body: Value = response.json().await.unwrap();
        conforms(operation, status, &body);
        Answer { status, etag, body }
    }

    async fn read(&self) -> Answer {
        let request = self.request(Method::GET, "/work/settings", None);
        let answer = self.send("GET /work/settings", request).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer
    }

    async fn patch(&self, if_match: Option<&str>, patch: &Value) -> Answer {
        let request = self.request(Method::PATCH, "/work/settings", if_match);
        self.send("PATCH /work/settings", request.json(patch)).await
    }

    async fn rollback(&self, if_match: Option<&str>) -> Answer {
        let request = self.request(Method::POST, "/work/settings/rollback", if_match);
        self.send("POST /work/settings/rollback", request).await
    }
}

fn assert_refused(answer: &Answer, status: u16, code: &str) {
    assert_eq!(answer.status, status, "{}", answer.body);
    assert_eq!(answer.body["error"]["code"], code, "{}", answer.body);
}

/// The core behind the gate, its fake tailscale in a folder of this test.
fn start(database: &Database, magpie: &Magpie, name: &str) -> Core {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    let args = owner_args(&folder);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Core::start_with_args(database, magpie, &args)
}

async fn store(database: &Database) -> Store {
    Store::connect(&database.app_dsn(), 1).await.unwrap()
}

/// A revision written through the record as the CLI would, on the newest; its ETag.
async fn revise(store: &Store, patch: &Value) -> String {
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    let written = store
        .shared(async |transaction| {
            let newest = work::settings_revision(transaction, None).await?.unwrap();
            work::settings_write(
                transaction,
                &newest.etag(),
                SettingsEdit::Patch(patch),
                &by,
                false,
            )
            .await
        })
        .await
        .unwrap();
    let SettingsWrite::Written {
        revision, changes, ..
    } = written
    else {
        panic!("the record refused {patch}");
    };
    assert_ne!(changes, Vec::<Value>::new());
    revision.etag()
}

async fn revisions(store: &Store) -> usize {
    store
        .shared(async |transaction| work::settings_history(transaction, 500).await)
        .await
        .unwrap()
        .len()
}

/// Every row of `memory.events` as (source, kind, id), in `seq` order.
async fn events(store: &Store) -> Vec<(String, String, String)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT source, kind, id FROM memory.events ORDER BY seq",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap()
}

/// The events appended since `before` was read.
async fn appended(
    store: &Store,
    before: &[(String, String, String)],
) -> Vec<(String, String, String)> {
    let after = events(store).await;
    assert_eq!(after[..before.len()], *before);
    after[before.len()..].to_vec()
}

fn event(kind: &str, id: &str) -> (String, String, String) {
    ("settings".to_owned(), kind.to_owned(), id.to_owned())
}

#[tokio::test]
async fn a_change_needs_the_newest_etag_and_is_stored_as_one_new_revision_with_one_event() {
    let database = support::database("settings_patch");
    let store = store(&database).await;
    let magpie = Magpie::start(Vec::new());
    let core = start(&database, &magpie, "settings_patch");
    let owner = App {
        core: &core,
        from: Some(OWNER_ADDRESS),
    };

    let kept = owner.read().await.etag.unwrap();
    // Another writer revises the settings after the app read them, so the app's ETag is no longer the newest.
    let newest = revise(
        &store,
        &json!({"worker": {"models": {"fallback": "codex/small"}}}),
    )
    .await;
    let before = events(&store).await;
    let change = json!({"worker": {"models": {"fallback": "codex/large"}}});

    assert_refused(
        &owner.patch(None, &change).await,
        428,
        "precondition_required",
    );
    let stale = owner.patch(Some(&kept), &change).await;
    assert_refused(&stale, 412, "stale");
    assert_eq!(stale.etag.as_deref(), Some(newest.as_str()));
    assert_eq!(revisions(&store).await, 1);
    assert_eq!(appended(&store, &before).await, []);

    let written = owner.patch(Some(&newest), &change).await;
    assert_eq!(written.status, 200, "{}", written.body);
    assert_eq!(written.body["revision"]["id"], "r2");
    assert_eq!(written.body["revision"]["base"], "r1");
    assert_eq!(
        written.body["revision"]["by"],
        json!({"kind": "app", "principal": "owner@example.com", "device": "phone"})
    );
    assert_eq!(
        written.body["changes"],
        json!([{"path": "worker.models.fallback", "from": "codex/small", "to": "codex/large"}])
    );
    assert_eq!(revisions(&store).await, 2);
    assert_eq!(appended(&store, &before).await, [event("revised", "r2")]);

    let read = owner.read().await;
    assert_eq!(read.body["revision"]["id"], "r2");
    assert_eq!(read.body["settings"], change);
    assert_eq!(read.body["writable"], true);
    assert_eq!(read.etag, written.etag);
}

#[tokio::test]
async fn a_rollback_restores_the_previous_revision_as_a_new_one_and_an_invalid_patch_writes_nothing()
 {
    let database = support::database("settings_rollback");
    let store = store(&database).await;
    let magpie = Magpie::start(Vec::new());
    let core = start(&database, &magpie, "settings_rollback");
    let owner = App {
        core: &core,
        from: Some(OWNER_ADDRESS),
    };
    let previous = json!({"worker": {"models": {"fallback": "codex/small"}}});
    let first = revise(&store, &previous).await;
    let newest = revise(
        &store,
        &json!({"worker": {"models": {"fallback": "codex/large"}}}),
    )
    .await;
    let before = events(&store).await;

    assert_refused(&owner.rollback(None).await, 428, "precondition_required");
    let stale = owner.rollback(Some(&first)).await;
    assert_refused(&stale, 412, "stale");
    assert_eq!(stale.etag.as_deref(), Some(newest.as_str()));
    assert_eq!(revisions(&store).await, 2);
    assert_eq!(appended(&store, &before).await, []);

    let restored = owner.rollback(Some(&newest)).await;
    assert_eq!(restored.status, 200, "{}", restored.body);
    assert_eq!(restored.body["revision"]["id"], "r3");
    assert_eq!(restored.body["revision"]["base"], "r2");
    assert_eq!(restored.body["revision"]["by"]["kind"], "rollback");
    assert_eq!(
        restored.body["changes"],
        json!([{"path": "worker.models.fallback", "from": "codex/large", "to": "codex/small"}])
    );
    assert_eq!(revisions(&store).await, 3);
    assert_eq!(
        appended(&store, &before).await,
        [event("rolled_back", "r3")]
    );

    let read = owner.read().await;
    assert_eq!(read.body["revision"]["id"], "r3");
    assert_eq!(read.body["settings"], previous);
    assert_eq!(read.etag, restored.etag);

    let before = events(&store).await;
    let invalid = json!({"worker": {
        "default_runner": "nobody",
        "runners": {"codex": {"type": "command", "env": {"A": "b"}}},
    }});
    let refused = owner.patch(read.etag.as_deref(), &invalid).await;
    assert_refused(&refused, 422, "invalid_settings");
    let message = refused.body["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("worker.runners.codex.env: ") && message.ends_with(" (+1 more)"),
        "{message}"
    );
    assert_eq!(revisions(&store).await, 3);
    assert_eq!(appended(&store, &before).await, []);
}

#[tokio::test]
async fn the_ceiling_and_the_set_times_are_stored_and_a_bad_time_or_no_time_is_refused() {
    let database = support::database("settings_todos");
    let store = store(&database).await;
    let magpie = Magpie::start(Vec::new());
    let core = start(&database, &magpie, "settings_todos");
    let owner = App {
        core: &core,
        from: Some(OWNER_ADDRESS),
    };
    let etag = revise(&store, &json!({"worker": {"default_runner": "claude"}})).await;

    let todos = json!({"ceiling": 2, "times": ["00:00", "19:30", "23:59"]});
    let written = owner.patch(Some(&etag), &json!({"todos": todos})).await;
    assert_eq!(written.status, 200, "{}", written.body);
    let read = owner.read().await;
    assert_eq!(read.body["settings"]["todos"], todos);

    for (patch, fault) in [
        (
            json!({"times": ["09:00", "24:00"]}),
            "todos.times[1]: must be a time HH:MM",
        ),
        (
            json!({"times": ["9:00"]}),
            "todos.times[0]: must be a time HH:MM",
        ),
        (json!({"times": []}), "todos.times: at least one time"),
        (
            json!({"ceiling": 0}),
            "todos.ceiling: must be a whole number of at least 1",
        ),
    ] {
        let refused = owner
            .patch(read.etag.as_deref(), &json!({"todos": patch}))
            .await;
        assert_refused(&refused, 422, "invalid_settings");
        assert_eq!(refused.body["error"]["message"], fault);
    }
    assert_eq!(revisions(&store).await, 2);
}

#[tokio::test]
async fn a_change_from_a_device_that_is_not_the_owner_s_is_refused_and_writes_nothing() {
    let database = support::database("settings_gate");
    let store = store(&database).await;
    let magpie = Magpie::start(Vec::new());
    let core = start(&database, &magpie, "settings_gate");
    let newest = revise(
        &store,
        &json!({"worker": {"models": {"fallback": "codex/small"}}}),
    )
    .await;
    let before = events(&store).await;
    let change = json!({"worker": {"models": {"fallback": "codex/large"}}});

    // Another device of the owner's login, and the hub itself with no forwarded address.
    for from in [Some(OTHER_ADDRESS), None] {
        let app = App { core: &core, from };
        assert_eq!(app.read().await.body["writable"], false, "{from:?}");
        assert_refused(
            &app.patch(Some(&newest), &change).await,
            403,
            "not_owner_device",
        );
        assert_refused(&app.rollback(Some(&newest)).await, 403, "not_owner_device");
    }
    assert_eq!(revisions(&store).await, 1);
    assert_eq!(appended(&store, &before).await, []);
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n a picture of the person";

fn person_set(database: &Database, args: &[&str]) -> process::Output {
    process::Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .arg("person")
        .arg("set")
        .args(args)
        .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
        .output()
        .unwrap()
}

#[tokio::test]
async fn the_settings_read_names_the_lina_agent_and_the_person() {
    let database = support::database("settings_person");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    database.lina_core(&["agent", "set", "ghost"]);
    let magpie = Magpie::start(Vec::new());
    let core = start(&database, &magpie, "settings_person");
    let owner = App {
        core: &core,
        from: Some(OWNER_ADDRESS),
    };

    let unset = owner.read().await;
    assert!(unset.body.get("lina_agent").is_none(), "{}", unset.body);
    assert!(unset.body.get("person_name").is_none(), "{}", unset.body);
    assert!(unset.body.get("person_picture").is_none(), "{}", unset.body);

    let set = person_set(&database, &["--lina-agent", "alpha", "--name", "Ada"]);
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    let named = owner.read().await;
    assert_eq!(named.body["lina_agent"], "alpha");
    assert!(named.body.get("front_agent").is_none(), "{}", named.body);
    assert_eq!(named.body["person_name"], "Ada");
    assert!(named.body.get("person_picture").is_none(), "{}", named.body);

    let renamed = person_set(&database, &["--name", "Ada Lovelace"]);
    assert!(
        renamed.status.success(),
        "{}",
        String::from_utf8_lossy(&renamed.stderr)
    );
    let before_move = owner.read().await;
    assert_eq!(before_move.body["lina_agent"], "alpha");
    let moved = person_set(&database, &["--lina-agent", "beta"]);
    assert!(
        moved.status.success(),
        "{}",
        String::from_utf8_lossy(&moved.stderr)
    );
    let kept = owner.read().await;
    assert_eq!(kept.body["lina_agent"], "beta");
    assert_ne!(before_move.etag, kept.etag);
    assert_eq!(kept.body["person_name"], "Ada Lovelace");

    assert!(kept.body.get("watch_agent").is_none(), "{}", kept.body);
    let watched = person_set(&database, &["--watch-agent", "alpha"]);
    assert!(
        watched.status.success(),
        "{}",
        String::from_utf8_lossy(&watched.stderr)
    );
    let watching = owner.read().await;
    assert_eq!(watching.body["watch_agent"], "alpha");
    assert_eq!(watching.body["lina_agent"], "beta");
    assert_ne!(kept.etag, watching.etag);

    for (flag, id) in [
        ("--lina-agent", "ghost"),
        ("--lina-agent", "nobody"),
        ("--watch-agent", "ghost"),
        ("--watch-agent", "nobody"),
    ] {
        let refused = person_set(&database, &[flag, id, "--name", "Other"]);
        assert!(!refused.status.success(), "{id}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains(&format!("no agent has the id {id}")),
            "{stderr}"
        );
        let still = owner.read().await;
        assert_eq!(still.body["lina_agent"], "beta", "{id}");
        assert_eq!(still.body["watch_agent"], "alpha", "{id}");
        assert_eq!(still.body["person_name"], "Ada Lovelace", "{id}");
    }

    let folder = core.home.join("person");
    fs::create_dir_all(&folder).unwrap();
    fs::write(core.home.join("elsewhere.png"), PNG).unwrap();
    std::os::unix::fs::symlink(core.home.join("elsewhere.png"), folder.join("avatar.png")).unwrap();
    assert!(owner.read().await.body.get("person_picture").is_none());
    let linked = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!(
            "{}/person/avatar",
            core.agents.strip_suffix("/agents").unwrap()
        ))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(linked.status(), 404);
    assert_eq!(
        linked.json::<Value>().await.unwrap()["error"]["code"],
        "unknown_avatar"
    );
    fs::remove_file(folder.join("avatar.png")).unwrap();

    fs::write(folder.join("avatar.png"), PNG).unwrap();
    let shown = owner.read().await;
    assert_eq!(shown.body["person_picture"], true);
    let base = core.agents.strip_suffix("/agents").unwrap();
    let picture = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/person/avatar"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(picture.status(), 200);
    assert_eq!(picture.headers()["content-type"], "image/png");
    assert_eq!(picture.headers()["cache-control"], "private, max-age=3600");
    let etag = picture.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(picture.bytes().await.unwrap(), PNG);
    let again = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/person/avatar"))
        .header("x-hermes-session-token", TOKEN)
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 304);

    let patched = owner
        .patch(
            shown.etag.as_deref(),
            &json!({"worker": {"default_runner": "claude"}}),
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    let after = owner.read().await;
    assert_eq!(after.body["lina_agent"], "beta");
    assert_eq!(after.body["person_name"], "Ada Lovelace");
    assert_eq!(after.body["person_picture"], true);
    let in_settings = owner
        .patch(after.etag.as_deref(), &json!({"lina_agent": "alpha"}))
        .await;
    assert_refused(&in_settings, 422, "invalid_settings");
    let still = owner.read().await;
    assert_eq!(still.body["lina_agent"], "beta");
    assert!(still.body.get("front_agent").is_none(), "{}", still.body);
}
