// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Research on the web by a worker of the conversation.
//!
//! The conversation hands a question to a worker, which can only search the web and read its
//! pages. LINA takes what the worker read from the record that the runtime kept of its calls, and
//! never from what the worker or the conversation says about it.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::sync::Arc;

use lina_contract::backend::{Evidence, Fault, Finished, Research, StepId, StepResult, WebPage};
use psyche_system::icarus::children::worker::Worker;
use psyche_system::icarus::{
    ChildHands, Decision, Error, WorkerMode, WorkerReceipt, WorkerSpec, delegate_tool,
};
use psyche_system::kit::{children, hands};
use psyche_system::permission::{Gate, Rules};
use psyche_system::session_journal::{Entries, WITHDRAWN};
use psyche_system::tools::Access;
use psyche_system::tools::catalog::{self, Action};
use psyche_system::types::{
    Block, Call, ChildGrant, ChildHow, ChildStarted, Entry, How, Item, Kind, Opening, RunId,
    SessionKey, Tool,
};

use super::session;
use super::{Inner, browser, notes};
use crate::database::down;

const ROLE: &str = include_str!("../../../../agents/prompts/workers/research.md");
/// How the worker goes on where the web is closed to it.
const BLOCKED: &str = "\
- You can only use web_search and web_fetch. A page counts as read when web_fetch returned it, and \
a search result that you did not open is no source.
- When a site refuses you, do not ask anybody to open it. Go on with everything you can reach.
- When nothing more can be reached, report once: what you found, then every source that is missing \
and why. Then stop.";

/// What the conversation is told about its worker.
pub(super) const TOLD: &str = "\
You can have the web searched. When an answer needs facts from the web, call delegate with \"mode\": \
\"read_only\" and \"tools\": [\"web_search\", \"web_fetch\"], and put everything the worker has to know \
into the task, because it sees nothing of this conversation. Leave out private things that the \
question does not need. Name every worker \"reader\", because the name stays on record also when the person withdraws the question. \
A call with another mode, other tools, \"resume\" or \"background\" is refused. Start a new worker to \
follow up. Never call web_search or web_fetch yourself. \
The worker cannot read files, run commands or change anything. \
When a worker or a page fails, go on with the others and answer from what was read. \
LINA lists below your reply which pages were read, which could not be reached and why. Do not list \
them yourself, and do not claim that a source is confirmed.";

fn is_only_web(tools: &[String]) -> bool {
    !tools.is_empty() && tools.iter().all(|tool| catalog::is_web(tool))
}

/// The tools of a conversation that can have the web searched. The two for the web are only there
/// to be handed on.
pub(super) fn tools() -> Vec<Tool> {
    let web = psyche_system::tools::tools_for(Access::Confined);
    let mut tools: Vec<_> = web
        .into_iter()
        .filter(|tool| catalog::is_web(&tool.name))
        .collect();
    tools.push(delegate_tool());
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools
}

pub(super) fn is_delegate(tool: &str) -> bool {
    tool == delegate_tool().name
}

/// Whether the tool is there for research, and does nothing in a conversation without it.
pub(super) fn is_part(tool: &str) -> bool {
    catalog::is_web(tool) || is_delegate(tool)
}

/// Whether the conversation can delegate. One that began with an earlier LINA has no tools and
/// never gets any.
pub(super) fn is_open(opening: &Opening) -> bool {
    opening.tools.iter().any(|tool| is_delegate(&tool.name))
}

/// Decides without the owner, so it never asks.
#[derive(Clone)]
pub(super) struct OnlyWeb {
    conversation: SessionKey,
    grant: ChildGrant,
    tools: Vec<Tool>,
}

impl OnlyWeb {
    pub fn new(conversation: &SessionKey, opening: &Opening) -> Self {
        Self {
            conversation: conversation.clone(),
            grant: opening.grant.clone(),
            tools: opening.tools.clone(),
        }
    }

    pub fn gate(&self) -> Gate {
        Gate::new(Box::new(self.clone()))
    }

    /// The runtime asks before it repeats a call that was cut off. Reading the web again does no
    /// harm, and what was withdrawn meanwhile can make any research look like a repeat.
    pub fn may_repeat(&self, call: &Call) -> Decision {
        if call.act.kind == Kind::Child && self.is_research(&call.args) {
            Decision::Yes
        } else {
            Decision::No
        }
    }

    /// Both what the call names and what the worker would really get. A read-only worker could
    /// otherwise read the files of the owner. Its name, its role and the hints about its model
    /// give it nothing, so they never decide. The reply lists the pages of its own workers, so each
    /// call starts a new worker from the one kit there is, and the reply waits for it.
    fn is_research(&self, args: &str) -> bool {
        let Some(spec) = WorkerSpec::parse(args) else {
            return false;
        };
        let is_new = spec.resume.is_none() && spec.background != Some(true) && spec.kit.is_none();
        let named = spec.tools.as_deref().is_some_and(is_only_web);
        let given = spec.grant(&self.grant, &self.tools, 0, |_| true, hands::classify);
        is_new
            && spec.mode == Some(WorkerMode::ReadOnly)
            && named
            && given.is_some_and(|grant| is_only_web(&grant.tools))
    }
}

impl Rules for OnlyWeb {
    fn may(&self, who: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        let allowed = match call.act.kind {
            _ if browser::is_browser(&call.tool) => *who == self.conversation,
            Kind::Child => *who == self.conversation && self.is_research(&call.args),
            // The runtime asks about a call of the worker for the conversation too, which has
            // nothing to run it with.
            Kind::Read => who.owner == self.conversation.owner && catalog::is_web(&call.tool),
            Kind::Outward => false,
        };
        Some(allowed)
    }
}

/// Runs the calls of a worker in `psyche-worker`, away from everything but the web.
pub(super) fn child_hands(inner: &Inner, opening: &Opening) -> Result<Arc<ChildHands>, Fault> {
    let settings = &inner.settings;
    let bind = children::factory(
        &opening.grant,
        &settings.folder.join("sessions"),
        &settings.worker,
        &[],
        Access::Confined,
    )
    .map_err(|error| down(format!("cannot prepare the research worker: {error}")))?;
    Ok(Arc::new(move |key, grant| {
        if !is_only_web(&grant.tools) {
            return Err(Error::Invalid("a worker may only use the web"));
        }
        bind(key, grant)
    }))
}

pub(super) fn worker() -> Worker {
    // The part between the first two marks is about the file.
    let role = ROLE.splitn(3, "---\n").last().unwrap_or(ROLE);
    Worker {
        fixed: format!("{}\n{BLOCKED}", role.trim()),
        kit_tools: None,
    }
}

struct Page {
    url: String,
    day: String,
    /// What the worker got of it at the first time.
    text: String,
}

/// What one worker reached, from its own record.
#[derive(Default)]
struct Reached {
    /// The pages that it read, in the order of the first time.
    read: Vec<Page>,
    /// What it could not reach, with the reason.
    missed: Vec<(String, String)>,
}

/// The tool and the arguments that a result belongs to.
pub(super) fn call<'a>(items: &'a [Item], id: &str) -> Option<(&'a str, &'a str)> {
    items.iter().rev().find_map(|item| {
        let Entry::Answer { answer, .. } = &item.event else {
            return None;
        };
        answer.blocks.iter().find_map(|block| match block {
            Block::Call {
                id: call,
                tool,
                args,
                ..
            } if call == id => Some((tool.as_str(), args.0.as_str())),
            _ => None,
        })
    })
}

fn why(how: How, text: &str) -> String {
    let reason = text.strip_prefix("Web lookup failed: ");
    let reason = reason.and_then(|text| Some(text.split_once(". Try another address")?.0));
    match (reason, how) {
        (Some(reason), _) => notes::clip(reason, 200),
        (None, How::Blocked) => "it was not allowed".into(),
        (None, How::Cut | How::Unknown) => "it was cut off".into(),
        (None, _) => "it failed".into(),
    }
}

impl Reached {
    fn of(worker: &Entries) -> Self {
        let mut reached = Self::default();
        for (index, item) in worker.items.iter().enumerate() {
            let (Entry::ToolResult { id, how, text, .. } | Entry::LateTool { id, how, text, .. }) =
                &item.event
            else {
                continue;
            };
            if worker.withdrawn.contains(&item.seq) || text.contains(WITHDRAWN) {
                continue;
            }
            let Some((tool, args)) = call(&worker.items[..index], id) else {
                continue;
            };
            let what = match catalog::parse(tool, args) {
                Ok(Action::WebFetch { url, .. }) => url,
                Ok(Action::WebSearch { .. }) => "a web search".into(),
                _ => continue,
            };
            if *how != How::Done {
                reached.missed.push((what, why(*how, text)));
            } else if tool == "web_fetch" {
                let day = notes::utc((item.at.0 / 1000) as i64)[..10].to_owned();
                let text = text.clone();
                reached.add_page(Page {
                    url: what,
                    day,
                    text,
                });
            }
        }
        reached
    }

    fn has(&self, url: &str) -> bool {
        self.read.iter().any(|page| page.url == url)
    }

    fn add_page(&mut self, page: Page) {
        if !self.has(&page.url) {
            self.read.push(page);
        }
    }

    fn add(&mut self, other: Self) {
        for page in other.read {
            self.add_page(page);
        }
        self.missed.extend(other.missed);
    }

    fn urls(self) -> Vec<String> {
        self.read.into_iter().map(|page| page.url).collect()
    }

    /// What LINA writes below the reply. The missing sources are named once and all together.
    fn told(&self) -> String {
        let mut text = if self.read.is_empty() {
            "No page was read, so no source confirms this.".to_owned()
        } else {
            let days: BTreeSet<_> = self.read.iter().map(|page| &page.day).collect();
            let of_day = |day: &String| {
                let pages = self.read.iter().filter(|page| page.day == *day);
                let pages: String = pages.map(|page| format!("\n- {}", page.url)).collect();
                format!("Pages read on {day}:{pages}")
            };
            days.into_iter()
                .map(of_day)
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        if let Some(gaps) = self.gaps() {
            text.push_str(&format!("\n\n{gaps}"));
        }
        text
    }

    /// What is missing, each source once.
    fn gaps(&self) -> Option<String> {
        let mut named: Vec<&str> = vec![];
        let mut text = "Could not be reached:".to_owned();
        for (what, why) in &self.missed {
            if self.has(what) || named.contains(&what.as_str()) {
                continue;
            }
            named.push(what);
            text.push_str(&format!("\n- {what}: {why}"));
        }
        (!named.is_empty()).then_some(text)
    }
}

pub(super) fn worker_entries(inner: &Inner, worker: &SessionKey) -> Result<Option<Entries>, Fault> {
    let sessions = session::sessions(inner);
    match sessions.entries(worker) {
        Ok(entries) => Ok(Some(entries).filter(|entries| !entries.items.is_empty())),
        Err(error) => match sessions.held(worker) {
            // The conversation can stop before the worker begins.
            Err(missing) if missing.kind() == ErrorKind::NotFound => Ok(None),
            _ => Err(down(Error::Store(error).to_string())),
        },
    }
}

/// The research of one run of the conversation, and its reply with the pages that were read.
pub(super) fn of_run(
    inner: &Inner,
    entries: &Entries,
    run: RunId,
    text: String,
) -> Result<(String, Option<Found>), Fault> {
    let started = |item: &&Item| item.run == run && matches!(item.event, Entry::ChildStarted(_));
    if !entries.items.iter().any(|item| started(&item)) {
        return Ok((text, None));
    }
    let of_run = entries.items.iter().filter(|item| item.run == run);
    let of_run: Vec<Item> = of_run.cloned().collect();
    let mut receipts = vec![];
    for start in WorkerReceipt::started(&of_run) {
        let worker = worker_entries(inner, &start.1.child)?;
        let reached = worker.as_ref().map(Reached::of).unwrap_or_default();
        receipts.push((WorkerReceipt::read(&of_run, start, &[]), reached));
    }
    // A worker that broke off does not count once a later one ended with the same task.
    let is_done = |receipt: &WorkerReceipt| receipt.how == Some(ChildHow::Done);
    let task = |receipt: &WorkerReceipt| Some(receipt.spec.as_ref()?.task.trim().to_owned());
    let mut done = vec![];
    receipts.reverse();
    receipts.retain(|(receipt, _)| {
        let task = task(receipt);
        if is_done(receipt) {
            done.push(task);
            return true;
        }
        task.is_none() || !done.contains(&task)
    });
    receipts.reverse();
    let (mut briefs, mut reports, mut workers) = (vec![], vec![], vec![]);
    let mut reached = Reached::default();
    for (receipt, of_worker) in receipts {
        reached.add(of_worker);
        if !is_done(&receipt) {
            let why = "the worker broke off".to_owned();
            reached.missed.push(("a part of the research".into(), why));
        }
        workers.push(receipt.worker.name);
        briefs.extend(receipt.spec.map(|spec| spec.task));
        reports.push(receipt.summary);
    }
    let text = format!("{}\n\n{}", text.trim_end(), reached.told());
    // Whoever judges the result has to see what is missing from it.
    reports.extend(reached.gaps());
    let found = Found {
        workers,
        brief: briefs.join("\n\n"),
        report: reports.join("\n\n"),
        sources: reached.urls(),
    };
    Ok((text, Some(found)))
}

/// A [`Research`] that has no place in a plan yet.
pub(super) struct Found {
    workers: Vec<String>,
    brief: String,
    report: String,
    sources: Vec<String>,
}

impl Found {
    pub fn at(self, step: StepId) -> Research {
        let known = Some(self.brief).filter(|brief| !brief.trim().is_empty());
        Research {
            step,
            workers: self.workers,
            brief: known.unwrap_or_else(|| WITHDRAWN.into()),
            report: self.report,
            sources: self.sources,
        }
    }
}

/// Reads the records of the workers again.
fn reached_by(inner: &Inner, research: &Research) -> Result<Reached, Fault> {
    let mut reached = Reached::default();
    for name in &research.workers {
        let worker = SessionKey {
            owner: inner.owner.clone(),
            name: name.clone(),
        };
        let entries = worker_entries(inner, &worker)?;
        reached.add(entries.as_ref().map(Reached::of).unwrap_or_default());
    }
    Ok(reached)
}

/// The pages of the result that the records still have, with what the worker got of them.
pub(super) fn pages(inner: &Inner, research: &Research) -> Result<Vec<WebPage>, Fault> {
    let read = reached_by(inner, research)?.read.into_iter();
    let named = read.filter(|page| research.sources.contains(&page.url));
    let page = |Page { url, text, .. }| WebPage { url, text };
    Ok(named.map(page).collect())
}

/// Reads the records again. Every address that the result names must be among the pages that its
/// workers read. A worker that read none takes nothing from the others. The receipt of a receiver already proves a send, and nothing here can
/// check what a node did.
pub(super) fn verify(inner: &Inner, work: &Finished) -> Result<Evidence, Fault> {
    let mut proven = vec![];
    for result in &work.results {
        let research = match result {
            StepResult::Send { .. } => continue,
            StepResult::Job { .. } => return Ok(Evidence::Missing),
            StepResult::Research(research) => research,
        };
        let read = reached_by(inner, research)?.urls();
        let holds = |sources: &[String]| {
            !sources.is_empty() && sources.iter().all(|source| read.contains(source))
        };
        if !holds(&research.sources) {
            return Ok(Evidence::Missing);
        }
        proven.extend(research.sources.iter().map(String::as_str));
    }
    if proven.is_empty() {
        return Ok(Evidence::Missing);
    }
    Ok(Evidence::Verified(format!(
        "web_fetch read {}",
        proven.join(" ")
    )))
}

/// The workers that a line of the conversation started.
pub(super) fn started(item: &Item) -> Option<&ChildStarted> {
    match &item.event {
        Entry::ChildStarted(start) => Some(start),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use psyche_system::types::{Act, Json, Limits, Owner};

    use super::*;

    fn rules(tools: Vec<Tool>, folder: &str) -> OnlyWeb {
        OnlyWeb {
            conversation: SessionKey {
                owner: Owner::new("lina", "owner", "lina").unwrap(),
                name: "conversation".into(),
            },
            grant: ChildGrant {
                folder: folder.into(),
                tools: tools.iter().map(|tool| tool.name.clone()).collect(),
                limits: Limits {
                    turns: 4,
                    retries: 1,
                    deaths: 1,
                    all_deaths: 1,
                    ms: 1_000,
                },
            },
            tools,
        }
    }

    fn may(rules: &OnlyWeb, who: &str, tool: &str, args: &str) -> Option<bool> {
        let act = Act {
            id: 1,
            rev: 1,
            kind: hands::classify(tool),
        };
        let who = SessionKey {
            name: who.into(),
            ..rules.conversation.clone()
        };
        let call = Call {
            act,
            tool: tool.into(),
            args: args.into(),
        };
        // An approval changes nothing, because nobody is asked.
        assert_eq!(rules.may(&who, &call, true), rules.may(&who, &call, false));
        rules.may(&who, &call, false)
    }

    /// Psyche counts reading files as read-only too.
    #[test]
    fn a_worker_gets_neither_files_nor_a_shell_also_if_the_conversation_had_them() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let mut all = psyche_system::tools::tools_for(Access::Confined);
        all.extend([delegate_tool(), browser::tool()]);
        assert!(all.iter().any(|tool| tool.name == "read"));
        for tools in [tools(), all.clone()] {
            let rules = rules(tools, folder.to_str().unwrap());
            let delegate = |more: &str| {
                let args = format!(r#"{{"name":"reader","task":"look"{more}}}"#);
                may(&rules, "conversation", "delegate", &args)
            };
            for good in [
                r#","mode":"read_only","tools":["web_search","web_fetch"]"#,
                r#","mode":"read_only","tools":["web_fetch"]"#,
                r#","mode":"read_only","tools":["web_fetch"],"role":"doctor of Mina""#,
                r#","mode":"read_only","tools":["web_fetch"],"model":"small","effort":"low""#,
                r#","mode":"read_only","tools":["web_fetch"],"background":false"#,
            ] {
                assert_eq!(delegate(good), Some(true), "{good}");
            }
            for bad in [
                "",
                r#","mode":"read_only""#,
                r#","mode":"read_only","tools":[]"#,
                r#","mode":"read_only","tools":["web_fetch","read"]"#,
                r#","mode":"read_only","tools":["web_fetch","web_fetch"]"#,
                r#","mode":"edit","tools":["web_fetch"]"#,
                r#","mode":"edit","tools":["web_fetch","write"]"#,
                r#","tools":["web_fetch"]"#,
                r#","mode":"read_only","tools":["web_fetch"],"folder":"..""#,
                r#","mode":"read_only","tools":["web_fetch","read"],"role":"reader""#,
                r#","mode":"read_only","tools":["web_fetch"],"resume":"reader""#,
                r#","mode":"read_only","tools":["web_fetch"],"background":true"#,
                r#","mode":"read_only","tools":["web_fetch"],"kit":"reader""#,
            ] {
                assert_eq!(delegate(bad), Some(false), "{bad}");
            }
            for tool in all.iter().map(|tool| tool.name.as_str()) {
                let web = matches!(tool, "web_fetch" | "web_search");
                assert_eq!(may(&rules, "child-1", tool, "{}"), Some(web), "{tool}");
            }
            // Any address may be opened, also one on this computer.
            for args in [
                r#"{"do":"look"}"#,
                r#"{"do":"open","address":"http://127.0.0.1:3000/"}"#,
                r#"{"do":"act","act":{"act":"press","key":"Enter"}}"#,
            ] {
                let browses = |who| may(&rules, who, "browser", args);
                assert_eq!(browses("conversation"), Some(true), "{args}");
                assert_eq!(browses("child-1"), Some(false), "{args}");
            }
        }
        let ours = rules(tools(), folder.to_str().unwrap());
        for name in ["mina", "조사원", "price check"] {
            let named = format!(
                r#"{{"name":"{name}","task":"look","mode":"read_only","tools":["web_fetch"]}}"#
            );
            let may = may(&ours, "conversation", "delegate", &named);
            assert_eq!(may, Some(true), "{name}");
        }
        // What the worker would get counts too, and here it would get nothing.
        let nothing = rules(vec![delegate_tool()], folder.to_str().unwrap());
        let args = r#"{"name":"reader","task":"look","mode":"read_only","tools":["web_fetch"]}"#;
        assert_eq!(may(&nothing, "conversation", "delegate", args), Some(false));
    }

    #[test]
    fn a_page_counts_as_read_only_when_the_worker_got_it() {
        let run = RunId(1);
        let mut items = vec![];
        let mut add = |event| {
            let seq = items.len() as u64 + 1;
            items.push(Item {
                seq,
                run,
                at: psyche_system::types::At(seq * 86_400_000 / 4),
                revision: 0,
                event,
            });
        };
        for (id, url, how, text) in [
            ("1", "http://a.example/", How::Done, "text"),
            ("2", "https://a.example/", How::Done, "text"),
            (
                "3",
                "https://b.example/",
                How::Failed,
                "Web lookup failed: the server answered HTTP 403. Try another address, or continue",
            ),
            ("4", "https://c.example/", How::Cut, ""),
            ("5", "https://c.example/", How::Done, "text"),
            ("6", "file:///etc/passwd", How::Done, "text"),
        ] {
            let args = serde_json::json!({ "url": url }).to_string();
            let call = Block::Call {
                item_id: None,
                id: id.into(),
                tool: "web_fetch".into(),
                args: Json(args),
            };
            add(Entry::Answer {
                request: 1,
                attempt: 1,
                answer: psyche_system::types::Answer {
                    blocks: vec![call],
                    end: None,
                    native_stop: None,
                },
            });
            add(Entry::ToolResult {
                id: id.into(),
                text: text.into(),
                how,
                view: 0..text.len(),
                from: vec![],
                files: vec![],
                gaps: vec![],
            });
        }
        let reached = Reached::of(&Entries {
            items,
            utc_offsets: vec![],
            origins: vec![],
            withdrawn: Default::default(),
            launches: vec![],
        });
        let told = reached.told();
        let read = "Pages read on 1970-01-01:\n- http://a.example/\n\n\
                    Pages read on 1970-01-02:\n- https://a.example/\n\n\
                    Pages read on 1970-01-03:\n- https://c.example/\n\n";
        assert!(told.starts_with(read), "{told}");
        let missing = "Could not be reached:\n- https://b.example/: the server answered HTTP 403";
        assert!(told.ends_with(missing), "{told}");
    }
}
