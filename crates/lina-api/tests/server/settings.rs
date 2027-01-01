// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The settings document: versions, refusals, history and rollback. All of it outlives a restart.

use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::*;

const SETTINGS: &str = "/api/lina/settings";
const HISTORY: &str = "/api/lina/settings/history";
const ROLLBACK: &str = "/api/lina/settings/rollback";

pub struct Answer {
    pub status: u16,
    pub etag: String,
    pub body: Json,
}

impl Answer {
    fn code(&self) -> &str {
        self.body.text_at(&["error", "code"]).unwrap_or("")
    }

    fn message(&self) -> &str {
        self.body.text_at(&["error", "message"]).unwrap_or("")
    }

    /// The JSON of the field at a path.
    fn at(&self, path: &[&str]) -> String {
        let found = path
            .iter()
            .try_fold(&self.body, |value, name| value.get(name));
        found.map_or("nothing".into(), Json::to_string)
    }
}

pub fn call(host: &Host, method: &str, path: &str, headers: &str, body: &str) -> Answer {
    let text = host.raw(&format!(
        "{method} {path} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let etag = head.split("ETag: ").nth(1);
    Answer {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        etag: etag.map_or("", |rest| rest.lines().next().unwrap()).into(),
        body: Json::parse(body).unwrap_or(Json::Null),
    }
}

pub fn settings(host: &Host) -> Answer {
    let answer = call(host, "GET", SETTINGS, "", "");
    assert_eq!(answer.status, 200, "{}", answer.body);
    answer
}

fn held(etag: &str) -> String {
    format!("If-Match: {etag}\r\n")
}

/// Changes the version that stands now.
pub fn patch(host: &Host, body: &str) -> Answer {
    call(host, "PATCH", SETTINGS, &held(&settings(host).etag), body)
}

pub fn roll_back(host: &Host) -> Answer {
    call(host, "POST", ROLLBACK, &held(&settings(host).etag), "")
}

/// Everything there is to read, without the time of the answer.
pub fn everything(host: &Host) -> Vec<String> {
    let now = settings(host);
    let mut all = vec![now.etag.clone()];
    all.extend(["revision", "settings", "spending", "warnings"].map(|name| now.at(&[name])));
    let history = call(host, "GET", HISTORY, "", "");
    all.push(history.at(&["revisions"]));
    for rev in 0..=history.body.get("revisions").unwrap().list().len() {
        let one = call(host, "GET", &format!("{HISTORY}/r{rev}"), "", "");
        assert_eq!(one.status, 200);
        all.extend(["revision", "settings"].map(|name| one.at(&[name])));
    }
    all
}

#[test]
fn a_new_core_has_empty_settings_that_the_owner_can_change() {
    let host = Host::start(&MemoryStore::default(), &Script::default());
    let first = settings(&host);
    assert_eq!(first.at(&["settings"]), "{}");
    assert_eq!(
        first.at(&["revision"]),
        r#"{"id":"r0","at":null,"by":null,"base":null}"#
    );
    assert_eq!(first.at(&["writable"]), "true");
    assert_eq!(first.at(&["lina_agent"]), r#""lina""#);
    assert_eq!(first.at(&["warnings"]), "[]");
    // The limits in force are always there.
    let limits = r#"{"day":120000000,"month":600000000,"margin_percent":50}"#;
    assert_eq!(first.at(&["spending"]), limits);
    // The web app reads the revision from the start of the tag.
    assert!(first.etag.starts_with("\"r0-"), "{}", first.etag);
    let same = format!("If-None-Match: {}\r\n", first.etag);
    let same = call(&host, "GET", SETTINGS, &same, "");
    assert_eq!((same.status, same.etag), (304, first.etag));
    let nothing = call(&host, "GET", HISTORY, "", "");
    assert_eq!(nothing.at(&["revisions"]), "[]");
    let refused = roll_back(&host);
    assert_eq!((refused.status, refused.code()), (422, "invalid_settings"));
}

#[test]
fn a_change_merges_and_its_history_outlives_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let mut live = host.client.events(None).unwrap();
    live.next().unwrap().unwrap();

    let body = r#"{"todos":{"times":["09:00","18:30"],"ceiling":3},"day_start_hour":6}"#;
    let first = patch(&host, body);
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.etag, settings(&host).etag);
    assert_eq!(first.at(&["ok"]), "true");
    let event = loop {
        let change = live.next().unwrap().unwrap();
        if let Some(event) = change.get("events").unwrap().list().first() {
            break event.clone();
        }
    };
    let named = ["source", "kind", "id"].map(|name| event.text_at(&[name]).unwrap().to_owned());
    assert_eq!(named, ["settings", "revised", "r1"]);

    // `null` takes an entry out, and what the change does not name stays.
    let second = patch(&host, r#"{"todos":{"ceiling":null},"day_start_hour":7}"#);
    assert_eq!(
        second.at(&["changes"]),
        r#"[{"path":"day_start_hour","from":6,"to":7},{"path":"todos.ceiling","from":3,"to":null}]"#
    );
    assert_eq!(
        second.at(&["revision", "by"]),
        r#"{"kind":"app","principal":"owner","device":"local"}"#
    );
    assert_eq!(second.at(&["revision", "base"]), r#""r1""#);
    let now = settings(&host).at(&["settings"]);
    assert_eq!(
        now,
        r#"{"day_start_hour":7,"todos":{"times":["09:00","18:30"]}}"#
    );

    // The same values again, in another order, are no change.
    let same = patch(
        &host,
        r#"{"todos":{"times":["09:00","18:30"]},"day_start_hour":7.0}"#,
    );
    assert_eq!(same.status, 200, "{}", same.body);
    assert_eq!(
        (same.at(&["changes"]), same.etag),
        ("[]".into(), second.etag)
    );

    // Back to the version before, and from there back again.
    let back = roll_back(&host);
    assert_eq!(back.status, 200, "{}", back.body);
    assert_eq!(back.at(&["revision", "by", "kind"]), r#""rollback""#);
    let now = settings(&host).at(&["settings"]);
    assert!(now.contains(r#""day_start_hour":6"#), "{now}");
    let all = everything(&host);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(everything(&host), all);

    let history = call(&host, "GET", &format!("{HISTORY}?limit=1"), "", "");
    let lines = history.body.get("revisions").unwrap().list();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text_at(&["rev"]), Some("r3"));
    assert_eq!(lines[0].text_at(&["rollback_of"]), Some("r2"));
    for limit in ["0", "501", "x"] {
        let bad = call(&host, "GET", &format!("{HISTORY}?limit={limit}"), "", "");
        assert_eq!((bad.status, bad.code()), (400, "invalid_limit"));
    }
    for rev in ["r4", "4", "r", "-1", "r99999999999999999999", "x"] {
        let none = call(&host, "GET", &format!("{HISTORY}/{rev}"), "", "");
        assert_eq!(
            (none.status, none.code()),
            (404, "unknown_revision"),
            "{rev}"
        );
    }
    let again = roll_back(&host);
    assert!(again.status == 200 && settings(&host).at(&["settings"]).contains("7"));
}

#[test]
fn only_a_change_of_the_newest_version_is_taken() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let old = settings(&host).etag;
    for (method, path) in [("PATCH", SETTINGS), ("POST", ROLLBACK)] {
        let blind = call(&host, method, path, "", "{}");
        assert_eq!((blind.status, blind.code()), (428, "precondition_required"));
    }
    assert_eq!(patch(&host, r#"{"day_start_hour":5}"#).status, 200);
    let now = settings(&host);
    for (method, path) in [("PATCH", SETTINGS), ("POST", ROLLBACK)] {
        let late = call(&host, method, path, &held(&old), r#"{"day_start_hour":9}"#);
        assert_eq!((late.status, late.code()), (412, "stale"));
        assert_eq!(late.etag, now.etag, "the version to read again");
    }
    assert_eq!(settings(&host).etag, now.etag);
    let weak = held(&format!("W/{}", now.etag));
    let taken = call(&host, "PATCH", SETTINGS, &weak, r#"{"day_start_hour":9}"#);
    assert_eq!(taken.status, 200);
}

#[test]
fn settings_outside_the_contract_change_nothing_and_everyday_ones_are_kept() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    for (body, at) in [
        (r#"{"colour":"red"}"#, "colour: unknown key"),
        // LINA 0008: there is no model to choose.
        (r#"{"model_uses":{"goal":null}}"#, "model_uses: "),
        (r#"{"approvals":{"passkey":true}}"#, "approvals: "),
        (r#"{"day_start_hour":24}"#, "day_start_hour: "),
        (r#"{"day_start_hours":{" ":3}}"#, "day_start_hours. : "),
        (r#"{"todos":{"times":["9:00"]}}"#, "todos.times[0]: "),
        (r#"{"todos":{"times":[]}}"#, "todos.times: "),
        (r#"{"spending":{"day":1}}"#, "spending.month: required"),
        (r#"{"backup":{"target":"here"}}"#, "backup.target: "),
        (
            r#"{"worker":{"default_runner":"nobody"}}"#,
            "worker.default_runner: ",
        ),
        (
            r#"{"worker":{"runners":{"a":{"api_token":"x"}}}}"#,
            "worker.runners.a.api_token: ",
        ),
        (
            r#"{"channel_readers":{"calendar":{"item":"a","account":"primary"}}}"#,
            "channel_readers.calendar.account: ",
        ),
    ] {
        let refused = patch(&host, body);
        assert_eq!((refused.status, refused.code()), (422, "invalid_settings"));
        assert!(refused.message().starts_with(at), "{}", refused.message());
    }
    for body in ["[]", "null", "3"] {
        let refused = patch(&host, body);
        assert_eq!((refused.status, refused.code()), (400, "invalid_patch"));
    }
    assert_eq!(settings(&host).at(&["revision", "id"]), r#""r0""#);

    let kept = r#"{"channels":{"카카오톡":true},"day_start_hours":{"준":4},"devices":{"nodes":{"monkey":{"host":"거실 맥","load":1.5}}},"notifications":{"enabled":false},"spending":{"day":0,"margin_percent":10,"month":5},"worker":{"default_runner":"codex","routing":[{"name":"글","runner":"codex","when":{"size":["S"]}}],"runners":{"codex":{"on":true}}}}"#;
    let taken = patch(&host, kept);
    assert_eq!(taken.status, 200, "{}", taken.body);
    let now = settings(&host);
    assert_eq!(now.at(&["settings"]), kept);
    assert_eq!(now.at(&["spending", "month"]), "5");
    // Nothing in this core follows these settings yet, and the owner is told so.
    let warned = now.body.get("warnings").unwrap().list().iter();
    let warned: Vec<_> = warned.map(|w| w.text_at(&["path"]).unwrap()).collect();
    assert_eq!(
        warned,
        [
            "channels",
            "day_start_hours",
            "devices",
            "notifications",
            "spending",
            "worker"
        ]
    );
    let none = patch(&host, r#"{"spending":null}"#);
    assert_eq!(none.status, 200);
    assert_eq!(settings(&host).at(&["spending", "month"]), "600000000");
}
