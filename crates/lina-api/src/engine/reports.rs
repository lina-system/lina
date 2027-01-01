// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What finished work of a goal brought, for the owner to read. A goal has one report with a
//! version for each of its plans, so a correction never changes what an earlier plan had brought.
//! All of it comes from entries that the journal has for other reasons.

use super::{Core, Engine, GoalRow, Refusal, guarded};
use crate::backend::*;

/// The most pages that [`Engine::read_pages`] gives.
const PAGES: usize = 12;

/// What the steps of one plan have brought so far.
pub(crate) struct ReportVersion {
    /// The number of the plan. One without any result has no version.
    pub(crate) number: usize,
    /// The title of the goal when the first result came.
    pub(crate) title: String,
    pub(crate) created: u64,
    pub(crate) changed: u64,
    /// In the order in which they came.
    pub(crate) results: Vec<String>,
    pub(crate) research: Option<Research>,
}

impl GoalRow {
    pub(crate) fn report_id(&self) -> Uuid {
        Uuid::derived("goal report", self.id, 0)
    }
}

impl Core {
    /// Takes what a step of the current plan brought into the report. It says nothing about
    /// whether the result holds, which the goal shows.
    pub(crate) fn add_result(
        &mut self,
        goal: usize,
        result: &str,
        research: Option<Research>,
        at: u64,
    ) {
        let row = &mut self.goals[goal];
        let result = result.trim();
        // Of a withdrawn request only the shape is left.
        if row.withdrawn || result.is_empty() {
            return;
        }
        let number = row.work.goal.plan_version();
        if row.reports.last().is_none_or(|last| last.number != number) {
            row.reports.push(ReportVersion {
                number,
                title: row.shown_title().to_owned(),
                created: at,
                changed: at,
                results: vec![],
                research: None,
            });
        }
        let version = row.reports.last_mut().expect("the version");
        version.changed = at;
        version.results.push(result.to_owned());
        version.research = research.or(version.research.take());
        self.feed
            .push("reports", "report", row.report_id().to_string(), at);
    }
}

impl Engine {
    /// The pages that workers read last, the newest first and each address once.
    pub(crate) fn read_pages(&self) -> Result<Vec<WebPage>, Refusal> {
        let mut found: Vec<_> = {
            let core = self.core();
            let versions = core.goals.iter().flat_map(|goal| &goal.reports);
            versions
                .filter_map(|version| Some((version.created, version.research.clone()?)))
                .collect()
        };
        // Within a moment the later goal is the newer one.
        found.sort_by_key(|(at, _)| *at);
        let mut pages: Vec<WebPage> = vec![];
        for (_, research) in found.into_iter().rev() {
            // The records are files, so they are read without the lock of the core.
            let read = guarded(|| self.runtime.pages(&research))?;
            for page in read.into_iter().rev() {
                let known = pages.iter().any(|known| known.url == page.url);
                if !known && !page.text.trim().is_empty() {
                    pages.push(page);
                }
            }
            if pages.len() >= PAGES {
                pages.truncate(PAGES);
                break;
            }
        }
        Ok(pages)
    }

    /// The files that a message can name.
    pub(crate) fn work_files(&self, part: &str) -> Vec<String> {
        let folder = self.runtime.work_folder();
        folder.map_or(vec![], |folder| crate::files::matching(&folder, part))
    }
}
