// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the owner does to goals and to-dos by hand. Each act is one entry of the journal, and an
//! act that would change nothing writes none, so a repeated request does no harm.

use std::time::{Duration, UNIX_EPOCH};

use lina_goals::sdk::{Error, GoalStatus, StepState, Todo};

use super::{Card, CardState, Core, Engine, Refusal, now};
use crate::backend::*;
use crate::json::Json;

/// A to-do of the owner, which no goal has.
pub(crate) struct TodoRow {
    pub(crate) id: Uuid,
    pub(crate) todo: Todo,
    /// Since when it is open or ended.
    pub(crate) since: u64,
    pub(crate) changed: u64,
    next_seq: u64,
}

fn unknown(what: &str) -> Refusal {
    Refusal::new(404, "unknown_item", format!("no {what} has this id"))
}

fn conflict(code: &'static str, message: &str) -> Refusal {
    Refusal::new(409, code, message)
}

impl Core {
    pub(super) fn apply_goal_step(
        &mut self,
        id: Uuid,
        step: GoalStep,
        at: u64,
        withdrawn: bool,
    ) -> Result<(), &'static str> {
        let goal = self.goal(id).ok_or("no such goal")?;
        let row = &mut self.goals[goal];
        row.next_seq += 1;
        // What the owner wrote went with the request.
        let kept = |text| (!withdrawn).then_some(text);
        match step {
            GoalStep::Renamed(title) => row.name = kept(title),
            GoalStep::Filed(area) => row.area = kept(area),
            GoalStep::Seen => row.seen = true,
            GoalStep::MarkedDone => {
                self.service
                    .mark_done(&mut row.work, UNIX_EPOCH + Duration::from_millis(at))
                    .map_err(|_| "the goal had work left")?;
                self.end_goal_work(goal, at);
                return Ok(());
            }
            GoalStep::Undone => {
                let undone = row.work.goal.undo_done(at);
                undone.map_err(|_| "no done mark could be taken back")?;
                self.goal_changed(goal, at);
                return Ok(());
            }
        }
        // None of these is a change of the work, so the goal keeps its place and its time.
        self.feed.push("goals", "item", id.to_string(), at);
        Ok(())
    }

    pub(super) fn apply_todo_step(
        &mut self,
        id: Uuid,
        step: TodoStep,
        at: u64,
    ) -> Result<(), &'static str> {
        let known = self.todos.iter_mut().find(|row| row.id == id);
        match (step, known) {
            (TodoStep::Written(content), None) => self.todos.push(TodoRow {
                id,
                todo: Todo::new(*content),
                since: at,
                changed: at,
                next_seq: 1,
            }),
            (_, None) => return Err("no such to-do"),
            (step, Some(row)) => {
                let end = row.todo.end().cloned();
                match step {
                    TodoStep::Written(content) => row.todo.revise(*content),
                    TodoStep::Answered(words) => {
                        row.todo.answer(words).map_err(|_| "the to-do had ended")?;
                    }
                    TodoStep::Reopened => {
                        row.todo.reopen().map_err(|_| "no answer to take back")?;
                    }
                }
                if row.todo.end() != end.as_ref() {
                    row.since = at;
                }
                row.changed = at;
                row.next_seq += 1;
            }
        }
        self.feed.push("goals", "item", id.to_string(), at);
        Ok(())
    }

    fn goal(&self, id: Uuid) -> Option<usize> {
        self.goals.iter().position(|row| row.id == id)
    }

    pub(crate) fn todo(&self, id: Uuid) -> Option<&TodoRow> {
        self.todos.iter().find(|row| row.id == id)
    }

    /// Whether the owner can take their rejection back: the send still waits in the goal's plan.
    /// An approval is used up at once, so there is nothing of it to take back.
    pub(crate) fn can_be_reopened(&self, card: &Card) -> bool {
        !card.withdrawn && self.has_open_rejection(card)
    }

    /// What a journal entry needs to replay. The request can have been withdrawn after the
    /// rejection was taken back.
    pub(super) fn has_open_rejection(&self, card: &Card) -> bool {
        let goal = &self.goals[card.goal];
        card.state == CardState::Rejected
            && !goal.held
            && goal.work.goal.status() == GoalStatus::Open
            && matches!(goal.work.goal.state(card.step), StepState::Queued(_))
    }

    fn act_on_goal(&mut self, goal: usize, step: GoalStep, at: u64) -> Result<(), Refusal> {
        let key = LogKey {
            request_id: self.goals[goal].id,
            log_seq: self.goals[goal].next_seq,
        };
        Ok(self.record(key, Entry::Goal { step, at })?)
    }

    fn act_on_todo(&mut self, id: Uuid, step: TodoStep) -> Result<(), Refusal> {
        let key = LogKey {
            request_id: id,
            log_seq: self.todo(id).map_or(0, |row| row.next_seq),
        };
        Ok(self.record(key, Entry::Todo { step, at: now() })?)
    }

    fn shown(&self, id: Uuid) -> Result<Json, Refusal> {
        self.item(id).ok_or_else(|| unknown("item"))
    }
}

impl Engine {
    /// Runs an act on the core that is ready and tells everyone who waits for a change.
    pub(super) fn act<T>(
        &self,
        act: impl FnOnce(&mut Core) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let mut core = self.core();
        core.ready()?;
        let result = act(&mut core);
        drop(core);
        self.notify();
        result
    }

    fn act_on_goal(
        &self,
        id: Uuid,
        decide: impl FnOnce(&Core, usize, u64) -> Result<Option<GoalStep>, Refusal>,
    ) -> Result<Json, Refusal> {
        self.act(|core| {
            let goal = core.goal(id).ok_or_else(|| unknown("goal"))?;
            let at = now();
            if let Some(step) = decide(core, goal, at)? {
                core.act_on_goal(goal, step, at)?;
            }
            core.shown(id)
        })
    }

    pub(crate) fn rename_goal(&self, id: Uuid, title: &str) -> Result<Json, Refusal> {
        self.act_on_goal(id, |core, goal, _| {
            let same = core.goals[goal].shown_title() == title;
            Ok((!same).then(|| GoalStep::Renamed(title.into())))
        })
    }

    pub(crate) fn file_goal(&self, id: Uuid, area: &str) -> Result<Json, Refusal> {
        self.act_on_goal(id, |core, goal, _| {
            let row = &core.goals[goal];
            if row.area.as_deref() == Some(area) {
                return Ok(None);
            }
            if row.work.goal.status() != GoalStatus::Open {
                return Err(conflict("not_open", "the goal is not open"));
            }
            Ok(Some(GoalStep::Filed(area.into())))
        })
    }

    pub(crate) fn mark_goal_done(&self, id: Uuid) -> Result<Json, Refusal> {
        self.act_on_goal(id, |core, goal, _| {
            let row = &core.goals[goal];
            if row.held || !row.work.goal.can_be_marked_done() {
                return Err(conflict(
                    "not_done",
                    "the goal is not open, or a part of it has no result yet",
                ));
            }
            Ok(Some(GoalStep::MarkedDone))
        })
    }

    pub(crate) fn undo_goal_done(&self, id: Uuid) -> Result<Json, Refusal> {
        self.act_on_goal(id, |core, goal, at| {
            let row = &core.goals[goal];
            match row.work.goal.can_undo_done(at) {
                Ok(()) if row.withdrawn || core.is_corrected(row.turn) => Err(conflict(
                    "not_undoable",
                    "its request was corrected or withdrawn since",
                )),
                Ok(()) => Ok(Some(GoalStep::Undone)),
                Err(Error::Expired) => Err(conflict(
                    "undo_expired",
                    "more than 10 minutes have passed since it was marked done",
                )),
                Err(_) => Err(conflict(
                    "not_undoable",
                    "the goal's last end is not the owner's done mark",
                )),
            }
        })
    }

    pub(crate) fn see_goal(&self, id: Uuid) -> Result<Json, Refusal> {
        self.act_on_goal(id, |core, goal, _| {
            let row = &core.goals[goal];
            let news = row.work.goal.status() != GoalStatus::Open && !row.seen;
            Ok(news.then_some(GoalStep::Seen))
        })
    }

    /// Returns the to-do and whether it is a new one.
    pub(crate) fn add_todo(&self, content: TodoContent) -> Result<(Json, bool), Refusal> {
        self.act(|core| {
            let key = content.once_key.as_ref();
            let known = core
                .todos
                .iter()
                .find(|row| key.is_some() && row.todo.content().once_key.as_ref() == key);
            let (id, opened, wanted) = match known {
                Some(row) => (row.id, false, row.todo.is_revised_by(&content)),
                None => {
                    let id = Uuid::random();
                    let id =
                        id.map_err(|error| Refusal::new(503, "transient", error.to_string()))?;
                    (id, true, true)
                }
            };
            if wanted {
                core.act_on_todo(id, TodoStep::Written(Box::new(content)))?;
            }
            Ok((core.shown(id)?, opened))
        })
    }

    pub(crate) fn answer_todo(&self, id: Uuid, words: &str) -> Result<Json, Refusal> {
        self.act(|core| {
            let row = core.todo(id).ok_or_else(|| unknown("to-do"))?;
            if row.todo.end().is_some() {
                return Err(conflict("not_open", "the item is not an open to-do"));
            }
            core.act_on_todo(id, TodoStep::Answered(words.into()))?;
            core.shown(id)
        })
    }

    /// Opens what the owner ended again and takes their answer back.
    pub(crate) fn reopen(&self, id: Uuid) -> Result<Json, Refusal> {
        self.act(|core| {
            let refused = || {
                Err(conflict(
                    "not_reopenable",
                    "the to-do is open, the owner did not end it, or its answer was used",
                ))
            };
            if let Some(row) = core.todo(id) {
                if !row.todo.can_be_reopened() {
                    return refused();
                }
                core.act_on_todo(id, TodoStep::Reopened)?;
            } else if let Some(card) = core.card(id) {
                if !core.can_be_reopened(&core.cards[card]) {
                    return refused();
                }
                core.reconsider(card)?;
            } else if core.question(id).is_some() {
                return refused();
            } else if core.goal(id).is_some() {
                return Err(conflict(
                    "goal_not_reopenable",
                    "a goal is never opened again: say what is still wanted",
                ));
            } else {
                return Err(unknown("to-do"));
            }
            core.shown(id)
        })
    }

    /// Nothing here goes ahead by itself: no to-do has a recommendation yet.
    pub(crate) fn hold(&self, id: Uuid) -> Result<Json, Refusal> {
        self.act(|core| {
            if core.goal(id).is_some() || core.item(id).is_none() {
                return Err(unknown("to-do"));
            }
            Err(conflict(
                "not_holdable",
                "only an open question that goes ahead by itself is put on hold",
            ))
        })
    }

    /// No to-do has evidence yet, so the first one is always the one to name.
    pub(crate) fn check_off(&self, first: Uuid) -> Result<Json, Refusal> {
        self.act(|_| {
            Err(conflict(
                "no_evidence",
                &format!(
                    "{first} is not an open to-do with evidence that the person checks off; none was ended"
                ),
            ))
        })
    }
}
