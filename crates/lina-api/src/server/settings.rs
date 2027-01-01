// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The routes of `/settings`. A change names the version that it was made on with `If-Match`.

use std::io::BufReader;
use std::net::TcpStream;

use super::app::{CLIENTS, number};
use super::{Answer, not_found};
use crate::engine::{Edit, Engine, Refusal, Refused};
use crate::http::{BODY, Request};
use crate::json::Json;

pub(super) fn route(
    engine: &Engine,
    request: &Request,
    path: &[&str],
    reader: &mut BufReader<TcpStream>,
) -> Result<Answer, Refusal> {
    match path {
        [] if request.method == "PATCH" => {
            let held = held(request)?;
            let patch = request.body(reader, BODY)?;
            if !matches!(patch, Json::Object(_)) {
                let why = "a merge patch of the settings is an object";
                return Err(Refusal::new(400, "invalid_patch", why));
            }
            edit(engine, request, held, &Edit::Patch(patch))
        }
        [] => {
            request.expect("GET")?;
            let core = engine.core();
            let etag = core.settings_tag();
            let view = (!request.holds(&etag)).then(|| core.settings_view());
            Ok(Answer::Tagged(etag, view))
        }
        ["rollback"] => {
            request.expect("POST")?;
            edit(engine, request, held(request)?, &Edit::RollBack)
        }
        ["history"] => {
            request.expect("GET")?;
            let limit = request.query("limit").map_or(Ok(20), |limit| {
                let why = "limit is 1 to 500";
                number(limit, 500).map_err(|_| Refusal::new(400, "invalid_limit", why))
            })?;
            Ok(Answer::Json(engine.core().settings_history(limit)))
        }
        ["history", rev] => {
            request.expect("GET")?;
            let digits = rev.strip_prefix(['r', 'R']).unwrap_or(rev);
            let digits = Some(digits).filter(|text| text.bytes().all(|b| b.is_ascii_digit()));
            let found = digits.and_then(|text| engine.core().settings_revision(text.parse().ok()?));
            let none = || Refusal::new(404, "unknown_revision", "there is no such version");
            found.map(Answer::Json).ok_or_else(none)
        }
        _ => Err(not_found()),
    }
}

fn held(request: &Request) -> Result<&str, Refusal> {
    let held = request.header("if-match").ok_or_else(|| {
        let why = "send the ETag of the settings that were read as If-Match";
        Refusal::new(428, "precondition_required", why)
    })?;
    Ok(held.strip_prefix("W/").unwrap_or(held))
}

fn edit(engine: &Engine, request: &Request, held: &str, edit: &Edit) -> Result<Answer, Refusal> {
    let client = request.header("x-lina-client");
    // The app shows no device for `local`.
    let device = client.filter(|name| CLIENTS.contains(name));
    match engine.edit_settings(held, edit, device.unwrap_or("local")) {
        Ok((etag, written)) => Ok(Answer::Tagged(etag, Some(written))),
        Err(Refused::Stale(etag)) => {
            let why = "the settings changed since they were read; read them again";
            Ok(Answer::Stale(etag, Refusal::new(412, "stale", why)))
        }
        Err(Refused::Other(refusal)) => Err(refusal),
    }
}
