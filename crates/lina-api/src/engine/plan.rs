// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Checks the plan of a reply before it is written, and leaves out what the domains would not take.

use std::collections::{HashMap, HashSet};

use lina_goals::sdk::{Goal, StepKind};

use super::Core;
use crate::backend::*;

/// The work of a reply that is more than text.
#[derive(Clone)]
pub(super) struct Plan {
    pub(super) revises: Option<Uuid>,
    pub(super) steps: Vec<Step>,
    pub(super) sends: Vec<MailDraft>,
    pub(super) jobs: Vec<JobDraft>,
    pub(super) research: Option<Research>,
}

impl Plan {
    /// `None` for a reply that is only text.
    pub(super) fn of(reply: Reply) -> Option<Self> {
        let (revises, steps, sends, jobs, research) = match reply {
            Reply::Text(_) => return None,
            Reply::Goal {
                revises,
                steps,
                sends,
                jobs,
                ..
            } => {
                let sends = sends.into_iter().map(MailDraft::from).collect();
                (revises, steps, sends, jobs, None)
            }
            Reply::Mail {
                revises,
                steps,
                sends,
                jobs,
                ..
            } => (revises, steps, sends, jobs, None),
            Reply::Researched {
                revises,
                steps,
                sends,
                research,
                ..
            } => (revises, steps, sends, vec![], Some(research)),
        };
        Some(Self {
            revises,
            steps,
            sends,
            jobs,
            research,
        })
    }
}

/// A saved step never changes, so the steps of a new plan get numbers the goal has not used.
/// `None` when a step names one that is not in the plan.
pub(super) fn renumber(goal: &Goal, plan: &mut Plan) -> Option<()> {
    let Plan {
        steps,
        sends,
        jobs,
        research,
        ..
    } = plan;
    let saved = goal.plan_versions().iter().flat_map(|plan| &plan.steps);
    let mut last = saved.map(|step| step.id).max().unwrap_or(0);
    let mut numbers = HashMap::new();
    for step in steps.iter() {
        last = last.checked_add(1)?;
        numbers.insert(step.id, last);
    }
    let change = |id: &mut StepId| {
        *id = *numbers.get(id)?;
        Some(())
    };
    for step in steps {
        change(&mut step.id)?;
        step.after.iter_mut().try_for_each(change)?;
        if let Some(condition) = &mut step.when {
            change(&mut condition.step)?;
        }
        step.uses
            .iter_mut()
            .try_for_each(|input| change(&mut input.step))?;
    }
    sends
        .iter_mut()
        .try_for_each(|send| change(&mut send.send.step))?;
    jobs.iter_mut().try_for_each(|job| change(&mut job.step))?;
    research
        .iter_mut()
        .try_for_each(|research| change(&mut research.step))
}

/// One line without anything that starts another one or turns the text around, since the owner
/// reads it on the card and it becomes a header of the mail.
fn is_line(text: &str) -> bool {
    !text.contains(|c: char| {
        c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

/// Leaves out what the domains would not take, before the reply is written, and says so below its
/// text. Only a reply that cannot stand without its plan is refused as a whole.
pub(super) fn check(core: &Core, turn: usize, mut reply: Reply) -> Result<Reply, &'static str> {
    if reply.text().trim().is_empty() {
        return Err("the reply is empty");
    }
    let left_out = leave_out(&mut reply);
    let list = left_out.join("\n- ");
    match check_plan(core, turn, &reply) {
        Ok(()) if left_out.is_empty() => Ok(reply),
        Ok(()) => Ok(with_note(
            reply,
            &format!("This part of the work was left out, and the rest goes on:\n- {list}"),
        )),
        // A plain answer to a correction would stop the goal, which waits for a plan instead.
        Err(wrong) if core.corrected_by(turn).is_some() => Err(wrong),
        Err(wrong) => {
            let why = if left_out.is_empty() { wrong } else { &list };
            let note = format!("None of the work in this reply was started:\n- {why}");
            Ok(with_note(Reply::Text(reply.text().to_owned()), &note))
        }
    }
}

fn with_note(mut reply: Reply, note: &str) -> Reply {
    let (Reply::Text(text)
    | Reply::Goal { text, .. }
    | Reply::Mail { text, .. }
    | Reply::Researched { text, .. }) = &mut reply;
    *text = format!("{}\n\n{note}", text.trim_end());
    reply
}

/// Takes these steps out of the plan, with what they send or have a node do, and the sends and
/// jobs at these places.
fn remove(
    reply: &mut Reply,
    lost: &HashSet<StepId>,
    sends_at: &HashSet<usize>,
    jobs_at: &HashSet<usize>,
) {
    fn keep<T>(
        all: &mut Vec<T>,
        at: &HashSet<usize>,
        lost: &HashSet<StepId>,
        step: fn(&T) -> StepId,
    ) {
        let mut index = 0..;
        all.retain(|one| {
            let here = index.next().is_some_and(|index| at.contains(&index));
            !here && !lost.contains(&step(one))
        });
    }
    let steps = match reply {
        Reply::Text(_) => return,
        Reply::Goal {
            steps, sends, jobs, ..
        } => {
            keep(sends, sends_at, lost, |send| send.step);
            keep(jobs, jobs_at, lost, |job| job.step);
            steps
        }
        Reply::Mail {
            steps, sends, jobs, ..
        } => {
            keep(sends, sends_at, lost, |mail| mail.send.step);
            keep(jobs, jobs_at, lost, |job| job.step);
            steps
        }
        Reply::Researched { steps, sends, .. } => {
            keep(sends, sends_at, lost, |mail| mail.send.step);
            steps
        }
    };
    steps.retain(|step| !lost.contains(&step.id));
}

/// Takes out each send and job that does not fit, with the steps that wait for it. One whose step
/// already belongs to something else goes alone. Returns a line for the owner about each of them.
fn leave_out(reply: &mut Reply) -> Vec<String> {
    const TAKEN: &str = "its step belongs to something else";
    const EMPTY: &str = "it is empty or has no step of its own";
    const WAITS: &str = "it waits for something that was left out";
    let Some(plan) = Plan::of(reply.clone()) else {
        return vec![];
    };
    let mut lost = HashSet::new();
    let mut taken: HashSet<StepId> = plan.research.iter().map(|one| one.step).collect();
    let fits = |id: StepId| {
        plan.steps
            .iter()
            .any(|step| step.id == id && step.outputs.is_empty() && step.kind == StepKind::Worker)
    };
    let (mut sends, mut jobs) = (HashMap::new(), HashMap::new());
    let (mut second_sends, mut second_jobs) = (HashSet::new(), HashSet::new());
    for (index, send) in plan.sends.iter().enumerate() {
        let step = send.send.step;
        let named = |file: &MailFile| {
            let (name, mime) = (&file.name, &file.mime);
            !name.trim().is_empty() && !mime.trim().is_empty() && is_line(name) && is_line(mime)
        };
        if !taken.insert(step) {
            second_sends.insert(index);
            sends.insert(index, TAKEN);
        } else if !fits(step) || send.send.body.trim().is_empty() {
            lost.insert(step);
            sends.insert(index, EMPTY);
        } else if !is_line(&send.subject) || !send.attachments.iter().all(named) {
            lost.insert(step);
            sends.insert(index, "its subject or the name of a file is invalid");
        }
    }
    for (index, job) in plan.jobs.iter().enumerate() {
        if !taken.insert(job.step) {
            second_jobs.insert(index);
            jobs.insert(index, TAKEN);
        } else if !fits(job.step)
            || job.brief.trim().is_empty()
            || job.tool.trim().is_empty()
            || job.tool.contains(char::is_control)
        {
            lost.insert(job.step);
            jobs.insert(index, EMPTY);
        }
    }
    loop {
        let waits = |step: &&Step| {
            let when = step.when.iter().map(|condition| condition.step);
            let uses = step.uses.iter().map(|input| input.step);
            let mut needs = step.after.iter().copied().chain(when).chain(uses);
            !lost.contains(&step.id) && needs.any(|id| lost.contains(&id))
        };
        let more: Vec<_> = plan
            .steps
            .iter()
            .filter(waits)
            .map(|step| step.id)
            .collect();
        if more.is_empty() {
            break;
        }
        lost.extend(more);
    }
    let mut lines = vec![];
    for (index, mail) in plan.sends.iter().enumerate() {
        let waits = lost.contains(&mail.send.step).then_some(WAITS);
        if let Some(why) = sends.get(&index).copied().or(waits) {
            let about = [&mail.subject, &mail.send.body];
            let about = about.into_iter().find(|text| !text.trim().is_empty());
            let to = brief(mail.send.recipient.as_str());
            lines.push(format!("a message to {to}{}: {why}", quoted(about)));
        }
    }
    for (index, job) in plan.jobs.iter().enumerate() {
        let waits = lost.contains(&job.step).then_some(WAITS);
        if let Some(why) = jobs.get(&index).copied().or(waits) {
            let about = Some(&job.brief).filter(|text| !text.trim().is_empty());
            lines.push(format!("a job{}: {why}", quoted(about)));
        }
    }
    for step in &plan.steps {
        if lost.contains(&step.id) && !taken.contains(&step.id) {
            lines.push(format!("step {}: {WAITS}", step.id));
        }
    }
    remove(reply, &lost, &second_sends, &second_jobs);
    lines
}

fn quoted(about: Option<&String>) -> String {
    about.map_or_else(String::new, |text| {
        format!(" (\u{201c}{}\u{201d})", brief(text))
    })
}

/// The start of a text in one line, without anything that [`is_line`] refuses.
fn brief(text: &str) -> String {
    const MOST: usize = 80;
    let plain = text.replace(|c: char| !is_line(c.encode_utf8(&mut [0; 4])), " ");
    let mut line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = line.char_indices().nth(MOST) {
        line.truncate(end);
        line.push('…');
    }
    line
}

/// Whether the domains take the plan as a whole.
fn check_plan(core: &Core, turn: usize, reply: &Reply) -> Result<(), &'static str> {
    let Some(mut plan) = Plan::of(reply.clone()) else {
        return Ok(());
    };
    let steps = &plan.steps;
    if steps.is_empty() {
        return Err("the plan has no steps");
    }
    Goal::new(0, "owner", "agent", "request", steps.clone()).map_err(|_| "the plan is invalid")?;
    if let Some(research) = &plan.research {
        // It has reported before the plan begins, so nothing can come before it.
        let is_first = steps.contains(&Step::new(research.step));
        if !is_first || research.brief.trim().is_empty() {
            return Err("the research does not fit the plan");
        }
    }
    if let Some(goal) = core.target(turn, plan.revises)? {
        let goal = &core.goals[goal].work.goal;
        renumber(goal, &mut plan).ok_or("the plan is invalid")?;
    }
    Ok(())
}
