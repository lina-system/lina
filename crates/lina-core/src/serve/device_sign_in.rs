use super::{AppState, Refusal, Res, gate::Device};
use axum::{
    Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Prompts(Mutex<HashMap<Uuid, Request>>);
struct Request {
    name: String,
    owner: String,
    expires: Instant,
    phase: Phase,
}
enum Phase {
    Waiting,
    Selected,
    Dispatched,
    Ready(String),
}
pub(super) struct Selection<'a> {
    prompts: &'a Prompts,
    pub(super) id: Uuid,
}

impl Selection<'_> {
    pub(super) fn dispatch(self) -> Option<Uuid> {
        let mut map = self.prompts.0.lock().unwrap();
        let request = map.get_mut(&self.id)?;
        if request.expires <= Instant::now() {
            return None;
        }
        request.phase = Phase::Dispatched;
        Some(self.id)
    }
}

// Only an undelivered selection can be retried. Cancellation removes the entry.
impl Drop for Selection<'_> {
    fn drop(&mut self) {
        if let Some(request) = self.prompts.0.lock().unwrap().get_mut(&self.id)
            && matches!(request.phase, Phase::Selected)
        {
            request.phase = Phase::Waiting;
        }
    }
}

impl Prompts {
    pub(super) fn start(&self, id: Uuid, name: String, owner: String) {
        self.0.lock().unwrap().insert(
            id,
            Request {
                name,
                owner,
                expires: Instant::now() + Duration::from_secs(600),
                phase: Phase::Waiting,
            },
        );
    }
    pub(super) fn expire(&self) {
        self.0
            .lock()
            .unwrap()
            .retain(|_, r| r.expires > Instant::now());
    }
    pub(super) fn remove(&self, id: Uuid) {
        self.0.lock().unwrap().remove(&id);
    }
    pub(super) fn select(&self, active: &[Uuid]) -> Option<Selection<'_>> {
        let mut map = self.0.lock().unwrap();
        for id in active {
            if let Some(r) = map.get_mut(id)
                && matches!(r.phase, Phase::Waiting)
                && r.expires > Instant::now()
            {
                r.phase = Phase::Selected;
                return Some(Selection {
                    prompts: self,
                    id: *id,
                });
            }
        }
        None
    }
    pub(super) fn publish(&self, id: Uuid, code: String) -> bool {
        let mut map = self.0.lock().unwrap();
        if let Some(r) = map.get_mut(&id)
            && matches!(r.phase, Phase::Dispatched)
            && r.expires > Instant::now()
        {
            r.phase = Phase::Ready(code);
            return true;
        }
        false
    }
}

pub(super) async fn read(
    State(app): AppState,
    device: Device,
    Path((name, id)): Path<(String, Uuid)>,
) -> Res {
    let live = app
        .shared(async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT 1 FROM public.node_asks a JOIN public.nodes n USING(node_id)
             WHERE a.ask_id=$1 AND n.name=$2 AND n.removed_at IS NULL AND a.ended_at IS NULL
             AND a.dispatched_at > statement_timestamp() - interval '10 minutes'",
                    &[&id, &name],
                )
                .await?
                .is_some())
        })
        .await?;
    let map = app.prompts.0.lock().unwrap();
    let r = map
        .get(&id)
        .filter(|r| {
            live && r.expires > Instant::now()
                && r.name == name
                && r.owner == device.owner_identity()
        })
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::FORBIDDEN,
                "prompt_unavailable",
                "no active prompt for this device",
            )
        })?;
    let code = match &r.phase {
        Phase::Ready(code) => Some(code),
        _ => None,
    };
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"code":code})),
    )
        .into_response())
}
