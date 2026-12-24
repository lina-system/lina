use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::http::Uri;
use serde::Serialize;
use tokio_postgres::types::Json;

use super::{AppState, HeaderMap, Machine, Path, Refusal, Res, State, StatusCode, Uuid, artifacts};
use crate::permissions::{
    decision::NodeCopy,
    keep::{self, archive},
};

pub(super) fn routes() -> axum::Router<std::sync::Arc<super::App>> {
    axum::Router::new()
        .route("/kept", axum::routing::get(list))
        .route("/kept/{id}", axum::routing::put(upload).get(download))
        .layer(DefaultBodyLimit::max(archive::LIMIT))
}

#[derive(Serialize)]
struct Receipt {
    decision: i64,
    snapshot: Uuid,
    digest: String,
    bytes: u64,
}

const LIST: &str = "SELECT decision_id, undo FROM permissions.decisions
    WHERE kind = 'kept' AND spent_by IS NULL AND undo->>'node' = $1
    AND ($2::bigint IS NULL OR decision_id < $2) ORDER BY decision_id DESC LIMIT 100";

async fn list(
    State(app): AppState,
    Machine(machine): Machine,
    uri: Uri,
) -> super::JsonRes<Vec<Receipt>> {
    let before = super::super::query(&uri, "before")
        .map(|value| value.parse::<i64>())
        .transpose()
        .map_err(|_| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "invalid_decision",
                "expected a decision number",
            )
        })?;
    let rows = app
        .shared(async |tx| Ok(tx.query(LIST, &[&machine.0.to_string(), &before]).await?))
        .await?;
    Ok(axum::Json(
        rows.iter()
            .map(|row| {
                let Json(copy): Json<NodeCopy> = row.get(1);
                Receipt {
                    decision: row.get(0),
                    snapshot: copy.snapshot,
                    digest: copy.digest,
                    bytes: copy.bytes,
                }
            })
            .collect(),
    ))
}

const KEEPER: &str =
    "SELECT keeper FROM public.nodes WHERE node_id=$1 AND removed_at IS NULL FOR UPDATE";
const LOOKUP: &str = "SELECT undo, spent_by IS NOT NULL FROM permissions.decisions
 WHERE kind='kept' AND undo->>'node'=$1 AND undo->>'snapshot'=$2 FOR UPDATE";
const RECORD: &str = "INSERT INTO permissions.decisions(agent_id,kind,what,choice,undo)
 VALUES ($1,'kept','a work node kept a copy','saved the completed copy on the server',$2)";

async fn upload(
    State(app): AppState,
    Machine(machine): Machine,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Res<StatusCode> {
    let (body, digest, valid) = tokio::task::spawn_blocking(move || {
        let digest = base16ct::lower::encode_string(&artifacts::sha256(&body));
        let valid = headers.get("x-lina-sha256").and_then(|h| h.to_str().ok()) == Some(&digest)
            && archive::valid(id, &body);
        (body, digest, valid)
    })
    .await
    .map_err(|_| {
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "copy_check_failed",
            "could not check the copy",
        )
    })?;
    if !valid {
        return Ok(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let copy = NodeCopy {
        node: machine.0,
        snapshot: id,
        digest,
        bytes: body.len() as u64,
    };
    let kept = app.services.home.join(keep::FOLDER);
    let path = copy.path(&kept);
    app.shared(async |tx| {
        let Some(node) = tx.query_opt(KEEPER, &[&machine.0]).await? else {
            return Ok(StatusCode::UNAUTHORIZED);
        };
        let previous = tx
            .query_opt(LOOKUP, &[&machine.0.to_string(), &id.to_string()])
            .await?;
        if let Some(row) = &previous {
            let Json(saved): Json<NodeCopy> = row.get(0);
            if row.get::<_, bool>(1) || saved.digest != copy.digest {
                return Ok(StatusCode::CONFLICT);
            }
        }
        let written = tokio::task::spawn_blocking(move || {
            keep::private_dir(&kept)?;
            std::fs::create_dir_all(path.parent().unwrap())?;
            archive::save(&path, &body)
        })
        .await;
        if !matches!(written, Ok(Ok(()))) {
            return Ok(StatusCode::INSUFFICIENT_STORAGE);
        }
        if previous.is_none() {
            tx.execute(RECORD, &[&node.get::<_, String>(0), &Json(copy)])
                .await?;
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn download(
    State(app): AppState,
    Machine(machine): Machine,
    Path(id): Path<Uuid>,
) -> Res<Bytes> {
    let missing = || {
        Refusal::new(
            StatusCode::NOT_FOUND,
            "copy_missing",
            "no saved copy for this node",
        )
    };
    let row = app
        .shared(async |tx| {
            tx.query_opt(LOOKUP, &[&machine.0.to_string(), &id.to_string()])
                .await
                .map_err(Into::into)
        })
        .await?
        .filter(|r| !r.get::<_, bool>(1))
        .ok_or_else(missing)?;
    let Json(copy): Json<NodeCopy> = row.get(0);
    let bytes = tokio::fs::read(copy.path(&app.services.home.join(keep::FOLDER)))
        .await
        .map_err(|_| missing())?;
    if base16ct::lower::encode_string(&artifacts::sha256(&bytes)) != copy.digest {
        return Err(Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "copy_corrupt",
            "the saved copy failed verification",
        ));
    }
    Ok(bytes.into())
}
