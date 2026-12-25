//! report: a markdown report document with a pointing message in the chat.

mod images;
mod length;

use serde_json::{Value, json};

use super::{Ctx, Needs, Step, Tools, arg_str, err, one_line, store_err};
use crate::goals::{self, NewReport, ReportImage, session};
use crate::talk;
use crate::talk::point::{self, Pointer, PointerKind};
use crate::talk::presend::PendingReport;

const TITLE_MAX: usize = 200;
const SUMMARY_MAX: usize = 280;
const BUDGET: usize = 200;

/// The report tools as the model is offered them, shared with the trial that sends the same text (lina#69).
const DEFINITIONS: &str =
    include_str!("../../../../toolbox/skills/report-document/references/tools.json");

/// The description and the parameters of one of the report tools.
pub(super) fn definition(name: &str) -> (String, Value) {
    let mut all: Value = serde_json::from_str(DEFINITIONS).expect("tools.json is JSON");
    let tool = &mut all[name];
    (
        arg_str(tool, "description").to_owned(),
        tool["parameters"].take(),
    )
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (description, parameters) = definition("report");
    tools.add(
        "report",
        description,
        parameters,
        Step::Report,
        Some(BUDGET),
        |args| one_line(arg_str(args, "title")),
        (
            Ctx::new(needs),
            needs.services.home.clone(),
            needs.held_outputs.clone(),
        ),
        |(ctx, home, held_outputs), args, call| async move {
            let (title, summary) = (one_line(arg_str(&args, "title")), one_line(arg_str(&args, "summary")));
            let (body, line) = (arg_str(&args, "body").trim(), arg_str(&args, "line").trim());
            ensure!(!title.is_empty(), "a report needs a title");
            ensure!(!summary.is_empty(), "a report needs a one-line summary: the line the chat shows");
            ensure!(title.chars().count() <= TITLE_MAX, "the title is longer than 200 characters");
            ensure!(summary.chars().count() <= SUMMARY_MAX, "the summary is longer than 280 characters: it is one line in a chat");
            ensure!(!body.is_empty(), "a report needs a body (markdown)");
            let visible = length::visible(body);
            ensure!(visible <= length::VISIBLE_MAX, format!("the report shows {visible} characters, over the {} limit: cut it or move detail into a block that opens with `lina:fold <title>`, then call report again", length::VISIBLE_MAX));
            ensure!(!line.is_empty(), "a report needs a line: what the person must do with it");
            let (body, images) = if body.contains("![") {
                let folder = talk::workspace(&ctx.store, &ctx.agent).await.map_err(store_err)?
                    .and_then(|(folder, _)| folder);
                let body = body.to_owned();
                tokio::task::spawn_blocking(move || images::collect(&body, folder.as_deref(), &home))
                    .await.map_err(|_| err("could not read the report pictures"))?.map_err(err)?
            } else {
                (body.to_owned(), Vec::new())
            };
            if let Some(held_outputs) = &held_outputs
                && held_outputs.is_active()
            {
                let id = goals::new_report_id();
                if held_outputs.push_report_if_active(PendingReport {
                    id: id.clone(),
                    call_id: call.clone(),
                    title: title.clone(),
                    summary: summary.clone(),
                    body: body.clone(),
                    images,
                    line: line.to_owned(),
                }) {
                    return Ok(json!({"report_id": id}));
                }
                return Err(err("the report buffer became inactive before saving"));
            }
            let report_images: Vec<ReportImage<'_>> = images
                .iter()
                .map(|image| ReportImage {
                    media: image.media,
                    bytes: &image.bytes,
                })
                .collect();
            let (report_id, message) = ctx.store.scoped(&ctx.agent, async |tx| {
                let item = session::of_conversation(tx, ctx.conv).await?.map(|g| g.id.0);
                let report_id = goals::report_save(
                    tx,
                    &ctx.agent,
                    ctx.conv,
                    &NewReport { title: &title, summary: &summary, body: &body, images: &report_images, item },
                ).await?;
                let message = point::report_message(tx, ctx.conv, ctx.turn, &report_id, line).await?;
                Ok((report_id, message))
            }).await.map_err(store_err)?;
            talk::pointed(&ctx.frames, message, Pointer::to(PointerKind::Report, report_id.clone()), line, Some(call), None);
            Ok(json!({"report_id": report_id}))
        },
    );
}
