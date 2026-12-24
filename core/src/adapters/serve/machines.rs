//! The machine roster: `/machines*`. An edit sends only what a person declares. What a machine reports is shown
//! beside its entry.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal, Res, json_body, now, query, stamped, tagged_stamped};
use crate::nodes::roster::{self, Edit, Entry, Fault, Lifecycle, Revision, Role, Written};
use crate::nodes::{self, MachineId};

const HISTORY: i64 = 20;
const MOST_HISTORY: i64 = 500;
const LINE_LENGTH: usize = 500;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/machines", get(current).put(replace))
        .route("/machines/history", get(history))
        .route("/machines/history/{rev}", get(one))
        .route("/machines/undo", post(undo))
        .route("/machines/reports/{name}", put(helper_report))
}

/// The last thing a machine without a node said about itself. It is kept in memory, as a node's live capacity is, and
/// no placement reads it.
#[derive(Clone, Serialize)]
pub(super) struct Report {
    #[serde(flatten)]
    said: Said,
    via: Via,
    /// The device or the node that sent it.
    from: String,
    at: f64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Said {
    ok: bool,
    line: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Via {
    Helper,
    Check,
}

impl Via {
    /// A daily device reports for itself through the helper. A read-only check reports from the node that the entry
    /// names.
    fn may_report(self, entry: &Entry, from: &str) -> bool {
        entry.lifecycle != Lifecycle::Retired
            && match self {
                Via::Helper => {
                    let names = [Some(&entry.name), entry.identity.network_name.as_ref()];
                    entry.has(Role::UserComputer)
                        && names
                            .into_iter()
                            .flatten()
                            .any(|name| name.eq_ignore_ascii_case(from))
                }
                Via::Check => entry.read_by.as_deref() == Some(from),
            }
    }
}

async fn current(State(app): AppState, headers: HeaderMap) -> Res {
    let (contacts, reports) = {
        let reports = app.reports.lock().await;
        (reports.timestamps(), reports.machines.clone())
    };
    let (revision, nodes) = app
        .shared(async |tx| {
            Ok((
                roster::current(tx).await?,
                nodes::machines_with_contacts(tx, Some(&contacts)).await?,
            ))
        })
        .await?;
    let mut machines = roster::view(&revision, &nodes);
    for (view, entry) in machines.iter_mut().zip(&revision.machines) {
        view["report"] = json!(
            reports
                .get(&entry.name)
                .filter(|report| report.via.may_report(entry, &report.from))
        );
    }
    Ok(tagged_stamped(
        &headers,
        json!({"revision": revision, "machines": machines}),
    ))
}

fn invalid_roster(faults: &[Fault]) -> Refusal {
    Refusal::unprocessable("invalid_roster", roster::faults_text(faults))
}

fn unknown_revision() -> Refusal {
    Refusal::not_found("unknown_revision", "no roster revision has this number")
}

fn rev(text: &str) -> Result<i32, Refusal> {
    roster::parse_rev(text).ok_or_else(unknown_revision)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    base: String,
    reason: String,
    machines: Value,
}

async fn replace(
    State(app): AppState,
    device: Device,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes {
    let sent: Replacement = json_body(body).ok_or_else(|| {
        Refusal::bad_request(
            "invalid_request",
            "send base, reason and the whole list of machines",
        )
    })?;
    write(
        &app,
        &device,
        &sent.base,
        Edit::Replace(&sent.machines),
        &sent.reason,
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Undo {
    base: String,
    reason: String,
    #[serde(default)]
    restore: Option<String>,
}

async fn undo(
    State(app): AppState,
    device: Device,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes {
    let sent: Undo = json_body(body).ok_or_else(|| {
        Refusal::bad_request(
            "invalid_request",
            "send base, reason and, to go further back, the revision to restore",
        )
    })?;
    let restore = sent.restore.as_deref().map(rev).transpose()?;
    write(&app, &device, &sent.base, Edit::Undo(restore), &sent.reason).await
}

async fn write(app: &App, device: &Device, base: &str, edit: Edit<'_>, reason: &str) -> JsonRes {
    let (base, by) = (rev(base)?, device.by());
    match app
        .shared(async |tx| roster::edit(tx, base, edit, &by, reason).await)
        .await?
    {
        Written::Written(revision) => Ok(Json(document(&revision))),
        Written::Stale(newest) => Err(Refusal::conflict(
            "stale",
            format!(
                "the roster is at r{} and this edit was made on r{base}; read it again",
                newest.rev
            ),
        )),
        Written::UnknownRevision => Err(unknown_revision()),
        Written::Invalid(faults) => Err(invalid_roster(&faults)),
    }
}

fn document(revision: &Revision) -> Value {
    stamped(json!({"revision": revision, "machines": revision.machines}))
}

async fn history(State(app): AppState, uri: Uri) -> JsonRes {
    let limit = match query(&uri, "limit") {
        None => HISTORY,
        Some(text) => text
            .parse()
            .ok()
            .filter(|limit| (1..=MOST_HISTORY).contains(limit))
            .ok_or_else(|| {
                Refusal::bad_request(
                    "invalid_limit",
                    "limit must be a whole number from 1 to 500",
                )
            })?,
    };
    let revisions = app
        .shared(async |tx| roster::history(tx, limit).await)
        .await?;
    Ok(Json(stamped(json!({"revisions": revisions}))))
}

async fn one(State(app): AppState, Path(text): Path<String>) -> JsonRes {
    let number = rev(&text)?;
    let found = app
        .shared(async |tx| roster::revision(tx, number).await)
        .await?
        .ok_or_else(unknown_revision)?;
    Ok(Json(document(&found)))
}

async fn helper_report(
    State(app): AppState,
    device: Device,
    Path(name): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Res<StatusCode> {
    record(&app, name, Via::Helper, device.name().to_owned(), body).await
}

async fn reader_name(app: &App, reader: MachineId) -> Res<String> {
    let mut names = app
        .shared(async |tx| nodes::names(tx, &[reader.0]).await)
        .await?;
    Ok(names.remove(&reader.0).unwrap_or_default())
}

/// The machines whose entries name this node in `read_by`, and where to reach each.
pub(super) async fn to_check(app: &App, reader: MachineId) -> JsonRes {
    let reader = reader_name(app, reader).await?;
    let roster = app.shared(async |tx| roster::current(tx).await).await?;
    let machines: Vec<Value> = roster
        .machines
        .iter()
        .filter(|entry| Via::Check.may_report(entry, &reader))
        .map(|entry| {
            let identity = &entry.identity;
            let host = identity.address.as_ref().or(identity.network_name.as_ref());
            json!({"name": entry.name, "host": host.unwrap_or(&entry.name)})
        })
        .collect();
    Ok(Json(json!(machines)))
}

/// A node hands in the read-only check it made of a machine that can run neither a node nor the helper.
pub(super) async fn check_report(
    app: &App,
    reader: MachineId,
    name: String,
    body: Result<Bytes, BytesRejection>,
) -> Res<StatusCode> {
    let from = reader_name(app, reader).await?;
    record(app, name, Via::Check, from, body).await
}

async fn record(
    app: &App,
    name: String,
    via: Via,
    from: String,
    body: Result<Bytes, BytesRejection>,
) -> Res<StatusCode> {
    let said = json_body::<Said>(body)
        .filter(|said| said.line.chars().count() <= LINE_LENGTH)
        .ok_or_else(|| {
            Refusal::bad_request(
                "invalid_report",
                "send ok as a boolean and line as text of at most 500 characters",
            )
        })?;
    let roster = app.shared(async |tx| roster::current(tx).await).await?;
    let entry = roster
        .entry(&name)
        .ok_or_else(|| Refusal::not_found("unknown_machine", "no machine has this name"))?;
    if !via.may_report(entry, &from) {
        return Err(Refusal::new(
            StatusCode::FORBIDDEN,
            "not_its_reporter",
            "a user computer reports for itself, and a check reports from the node its entry names",
        ));
    }
    let report = Report {
        said,
        via,
        from,
        at: now(),
    };
    app.reports.lock().await.machines.insert(name, report);
    Ok(StatusCode::NO_CONTENT)
}
