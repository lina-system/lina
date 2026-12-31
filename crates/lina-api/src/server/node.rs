// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The routes of a worker node. Psyche's workers replace them (decision 0038), so nothing
//! else in the server uses this file.

use std::io::BufReader;
use std::net::TcpStream;

use super::{Answer, not_found, same};
use crate::backend::{JobEnd, Uuid};
use crate::digest::{sha256, unhex};
use crate::engine::{Engine, Refusal};
use crate::http::{self, Request};
use crate::json::Json;
use crate::nodes::{Claim, Poll, stale};

/// A result has up to 128 KiB, and escaping can make each byte six.
const RESULT_BODY: usize = 1024 * 1024;

/// The routes of a joined node. Its token names it.
pub(super) fn route(
    engine: &Engine,
    request: &Request,
    path: &[&str],
    reader: &mut BufReader<TcpStream>,
) -> Result<Answer, Refusal> {
    let given = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    let node = {
        let core = engine.core();
        let mut nodes = core.config.nodes.iter();
        nodes
            .find(|node| same(given, &node.token))
            .map(|node| node.id.clone())
    }
    .ok_or_else(|| Refusal::new(401, "unauthorized", "a valid node token is required"))?;
    engine.core().ready()?;
    if !matches!(path, ["poll" | "wait" | "result"] | ["runs", _, "end"]) {
        return Err(not_found());
    }
    request.expect("POST")?;
    let text = request.text(reader, RESULT_BODY)?;
    let body = http::json(&text)?;
    let invalid = |message: &str| Refusal::new(422, "invalid_node_body", message);
    let uuid = |body: &Json, name: &str| {
        body.text_at(&[name])
            .and_then(Uuid::parse)
            .ok_or_else(|| invalid(&format!("{name} is not a UUID")))
    };
    let end = |finished| {
        let exit_code = match body.get("exit_code") {
            Some(Json::Int(code)) => Some(*code),
            Some(Json::Null) => None,
            _ => return Err(invalid("exit_code is a number or null")),
        };
        let result = match body.get("result") {
            Some(Json::Text(text)) => Some(text.clone()),
            Some(Json::Null) => None,
            _ => return Err(invalid("result is text or null")),
        };
        Ok(JobEnd {
            digest: sha256(text.as_bytes()),
            finished: finished && exit_code == Some(0) && result.is_some(),
            exit_code,
            result,
        })
    };
    match path {
        ["poll"] => {
            let Json::Object(fields) = &body else {
                return Err(invalid("an object is required"));
            };
            let answer = match &fields[..] {
                [(name, held)] if name == "start" => {
                    let setup = held.text_at(&["observed", "setup"]);
                    engine.node_start(&node, uuid(held, "run")?, uuid(held, "claim")?, setup)?
                }
                [(name, held), ..] if name == "release" || name == "disk_refused" => {
                    engine.node_release(&node, uuid(held, "run")?, uuid(held, "claim")?)?
                }
                _ => {
                    let (Some(Json::List(tools)), Some(Json::List(claims))) =
                        (body.get("tools"), body.get("claims"))
                    else {
                        return Err(invalid("a poll has tools and claims"));
                    };
                    let poll = Poll {
                        current: body.text_at(&["build"]) == Some(env!("CARGO_PKG_VERSION")),
                        room: matches!(body.get("room"), Some(Json::Int(1..))),
                        waits: body.get("accepts_wait") == Some(&Json::Bool(true)),
                        tools: tools
                            .iter()
                            .filter_map(Json::text)
                            .map(str::to_owned)
                            .collect(),
                        claims: claims
                            .iter()
                            .map(|held| Ok((uuid(held, "run")?, uuid(held, "claim")?)))
                            .collect::<Result<_, Refusal>>()?,
                    };
                    engine.node_poll(&node, poll)?
                }
            };
            Ok(Answer::Json(answer))
        }
        ["wait"] => {
            let epoch = body.text().and_then(Uuid::parse);
            let epoch = epoch.ok_or_else(|| invalid("an epoch is a UUID"))?;
            engine.node_wait(&node, epoch).map(Answer::Json)
        }
        ["runs", run, "end"] => {
            let run = Uuid::parse(run).ok_or_else(stale)?;
            let claim = uuid(&body, "claim")?;
            if request
                .header("x-lina-claim")
                .is_some_and(|header| Uuid::parse(header) != Some(claim))
            {
                return Err(invalid("the header names another claim"));
            }
            let end = end(body.text_at(&["cause"]) == Some("exit"))?;
            engine.node_end(run, &Claim::new(&node, claim), end)?;
            Ok(Answer::Empty)
        }
        // For `lina-node --result`, which shows the hash of its claim and not the claim.
        _ => {
            let hash = body.text_at(&["claim_hash"]).and_then(unhex);
            let hash = hash.ok_or_else(|| invalid("claim_hash is not a SHA-256"))?;
            if body.text_at(&["node"]) != Some(&node) {
                return Err(stale());
            }
            let claim = Claim::hashed(&node, hash);
            engine.node_end(uuid(&body, "run")?, &claim, end(true)?)?;
            Ok(Answer::Empty)
        }
    }
}
