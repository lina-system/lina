// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What came of the work, and the pages and messages behind it.

use std::cmp::Reverse;

use super::{id, seconds};
use crate::backend::WebPage;
use crate::digest::{hex, sha256};
use crate::engine::{Core, GoalRow, ReportVersion};
use crate::ids::Uuid;
use crate::json::Json;

const SUMMARY: usize = 200;
const TITLE: usize = 80;
const EXCERPT: usize = 600;

/// The first line with something on it.
fn first_line(text: &str) -> &str {
    let mut lines = text.lines().map(str::trim);
    lines.find(|line| !line.is_empty()).unwrap_or_default()
}

fn start(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

impl ReportVersion {
    fn summary(&self) -> String {
        let line = first_line(&self.results[0]);
        let short = start(line, SUMMARY);
        if short.len() < line.len() {
            format!("{short}…")
        } else {
            short
        }
    }

    fn body(&self) -> String {
        let mut body = self.results.join("\n\n---\n\n");
        if let Some(research) = &self.research {
            if research.sources.is_empty() {
                body.push_str("\n\nNo page was read, so no source confirms this.");
            } else {
                let list = research.sources.join("\n- ");
                body.push_str(&format!("\n\nPages read:\n- {list}"));
            }
        }
        body
    }
}

impl Core {
    /// The reports, or only those of one item. The one that changed last comes first.
    pub(crate) fn report_list(&self, item: Option<&str>) -> Json {
        let of_item = |goal: &&GoalRow| item.is_none_or(|item| item == goal.id.to_string());
        let goals = self.goals.iter().filter(of_item);
        let mut newest: Vec<_> = goals
            .filter_map(|goal| Some((goal, goal.reports.last()?)))
            .collect();
        newest.sort_by_key(|(goal, version)| (Reverse(version.changed), goal.report_id()));
        let reports = newest.into_iter();
        let reports = reports.map(|(goal, version)| self.report_summary(goal, version));
        Json::object([("reports", reports.collect::<Vec<_>>().into())])
    }

    /// One report, in its newest version or the one with this number.
    pub(crate) fn report(&self, wanted: Uuid, number: Option<usize>) -> Option<Json> {
        let goal = self.goals.iter().find(|goal| goal.report_id() == wanted)?;
        let shown = match number {
            None => goal.reports.last()?,
            Some(number) => goal.reports.iter().find(|one| one.number == number)?,
        };
        let versions = goal.reports.iter().map(|version| {
            Json::object([
                ("version", version.number.into()),
                ("at", seconds(version.changed)),
                ("title", version.title.as_str().into()),
                ("summary", version.summary().into()),
            ])
        });
        Some(
            self.report_summary(goal, shown)
                .with("body", shown.body())
                .with("shownVersion", shown.number)
                .with("versions", versions.collect::<Vec<_>>()),
        )
    }

    /// The words are those of `shown`, and the rest is about the whole report.
    fn report_summary(&self, goal: &GoalRow, shown: &ReportVersion) -> Json {
        let (first, last) = (&goal.reports[0], goal.reports.last().expect("a version"));
        Json::object([
            ("id", id(goal.report_id())),
            ("title", shown.title.as_str().into()),
            ("summary", shown.summary().into()),
            ("agent", self.config.agent.as_str().into()),
            ("item_id", id(goal.id)),
            ("private", false.into()),
            ("version", last.number.into()),
            ("createdAt", seconds(first.created)),
            ("updatedAt", seconds(last.changed)),
        ])
    }

    /// The saved files that the owner sent along with a message to the goal, and what was made
    /// from them. A message takes only text so far and nothing keeps files, so there are none. A
    /// source without an origin would say that one was withdrawn. `None` without such a goal.
    pub(crate) fn goal_sources(&self, goal: Uuid) -> Option<Json> {
        self.goals.iter().find(|row| row.id == goal)?;
        Some(Json::object([
            ("goal", id(goal)),
            ("sources", vec![].into()),
        ]))
    }
}

/// Pages that were read, as the app offers them to quote.
pub(crate) fn pages(agent: &str, pages: &[WebPage]) -> Json {
    let pages = pages.iter().map(|page| {
        let excerpt = start(page.text.trim(), EXCERPT);
        // JSON keeps the parts apart, whatever is in them.
        let parts = [agent, &page.url, &excerpt].map(Json::from);
        let reference = sha256(Json::List(parts.to_vec()).to_string().as_bytes());
        Json::object([
            ("reference", hex(&reference).into()),
            ("title", start(first_line(&excerpt), TITLE).into()),
            ("origin", page.url.as_str().into()),
            ("excerpt", excerpt.into()),
        ])
    });
    Json::List(pages.collect())
}
