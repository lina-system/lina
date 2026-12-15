//! One waiting receiver per joined node. Only snapshot operations travel here, never shell commands or file bytes.
use super::MachineId;
use crate::permissions::keep::remote::{Operation, Outcome};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Mutex, time::Duration};
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub ticket: Uuid,
    pub operation: Operation,
}
#[derive(Serialize, Deserialize)]
pub struct Reply {
    pub ticket: Uuid,
    pub outcome: Outcome,
}

enum Peer {
    Waiting(oneshot::Sender<Request>),
    Working(Uuid, oneshot::Sender<Outcome>),
}
#[derive(Default)]
pub(crate) struct Exchange(Mutex<HashMap<Uuid, Peer>>);

impl Exchange {
    pub(crate) async fn call(&self, node: MachineId, operation: Operation) -> Option<Outcome> {
        let (answer, receive) = oneshot::channel();
        let ticket = Uuid::new_v4();
        {
            let mut peers = self.0.lock().unwrap();
            let peer = peers.get_mut(&node.0)?;
            if !matches!(peer, Peer::Waiting(_)) {
                return None;
            }
            let Peer::Waiting(send) = std::mem::replace(peer, Peer::Working(ticket, answer)) else {
                unreachable!()
            };
            if send.send(Request { ticket, operation }).is_err() {
                peers.remove(&node.0);
                return None;
            }
        }
        tokio::time::timeout(Duration::from_secs(30), receive)
            .await
            .ok()?
            .ok()
    }

    pub(crate) async fn next(&self, node: MachineId, reply: Option<Reply>) -> Option<Request> {
        let (send, receive) = oneshot::channel();
        {
            let mut peers = self.0.lock().unwrap();
            if let Some(Peer::Working(id, answer)) = peers.get(&node.0)
                && !answer.is_closed()
                && reply.as_ref().is_none_or(|r| r.ticket != *id)
            {
                return None;
            }
            if let Some(Peer::Working(id, answer)) = peers.insert(node.0, Peer::Waiting(send))
                && let Some(r) = reply
                && r.ticket == id
            {
                let _ = answer.send(r.outcome);
            }
        }
        tokio::time::timeout(Duration::from_secs(20), receive)
            .await
            .ok()?
            .ok()
    }
}
