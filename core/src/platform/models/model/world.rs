//! World model call entry point (lina#1951).
//!
//! Every World step resolves its model and reasoning effort from `crate::world::models::TABLE`
//! and records one physical row per request in `public.model_calls` with no pre-call allowance.

use std::sync::Arc;

use uuid::Uuid;

use super::{Completion, Magpie, ModelError, Purpose, Request};
use crate::store::AgentId;
use crate::world::models::{WorldModels, WorldStep};

/// One World call. Callers supply no model or effort; routing comes only from `world::models::TABLE`.
pub struct WorldRequest<'a> {
    pub agent: &'a AgentId,
    pub step: WorldStep,
    pub activity: Uuid,
    pub system: &'a str,
    pub input: &'a str,
}

pub struct WorldAnswer {
    pub request_id: Uuid,
    pub step: WorldStep,
    pub model: String,
    pub result: Result<Completion, ModelError>,
}

pub struct WorldClient {
    gateway: Arc<Magpie>,
    models: WorldModels,
}

impl WorldClient {
    pub fn new(gateway: Arc<Magpie>, models: WorldModels) -> Self {
        Self { gateway, models }
    }

    pub async fn send(&self, request: WorldRequest<'_>) -> WorldAnswer {
        let route = self.models.resolve(request.step);
        let request_id = Uuid::new_v4();
        let session = format!("world:{}:{}", request.step.name(), request.activity);
        let result = self
            .gateway
            .complete(Request {
                purpose: Purpose::World {
                    agent: request.agent,
                    step: request.step,
                    activity: request.activity,
                    request: request_id,
                },
                model: route.model,
                effort: route.effort,
                conversation: &session,
                system: request.system,
                input: request.input,
            })
            .await;
        WorldAnswer {
            request_id,
            step: request.step,
            model: route.model.to_owned(),
            result,
        }
    }
}
