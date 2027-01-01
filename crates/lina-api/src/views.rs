// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The answers of `contracts/openapi/`, made from the core's state.

use lina_goals::sdk::{Evidence, GoalStatus, StepState, TodoEnd};
use lina_talk::sdk::TurnState;

use crate::digest::hex;
use crate::engine::{Card, CardState, Core, GoalRow, Lookup, TodoRow, Turn, cause};
use crate::ids::Uuid;
use crate::json::Json;
use crate::telegram::Origin;

mod reports;
mod screen;
mod settings;
pub(crate) use reports::pages;
pub(crate) use screen::Needle;

fn seconds(at: u64) -> Json {
    Json::Int((at / 1000) as i64)
}

fn id(id: Uuid) -> Json {
    id.to_string().into()
}

pub(crate) struct ItemFilter {
    pub(crate) kind: Option<String>,
    pub(crate) on_person: Option<bool>,
    pub(crate) ended: Option<bool>,
    /// Only what belongs to the conversation, so none of the owner's own to-dos.
    pub(crate) in_conversation: bool,
    pub(crate) limit: usize,
}

impl Core {
    fn turn_state(&self, index: usize) -> &'static str {
        let index = self.opener(index);
        // A stopped or replaced reply runs until everything under it has ended.
        if self
            .running
            .as_ref()
            .is_some_and(|(turn, _)| *turn == index)
        {
            return "running";
        }
        match self.thread.turns()[index].state {
            TurnState::Pending { .. } => "queued",
            TurnState::Answered(_) => "complete",
            TurnState::TimedOut => "failed",
            TurnState::Interrupted if self.turns[index].failure.is_some() => "failed",
            TurnState::Interrupted | TurnState::Superseded { .. } | TurnState::Joined { .. } => {
                "interrupted"
            }
        }
    }

    fn reply_id(&self, turn: &Turn) -> String {
        format!("{}:reply", self.message_id(turn.request))
    }

    /// Every message that the conversation shows, with its id.
    fn messages(&self) -> Vec<(String, Json)> {
        let mut messages = vec![];
        self.push_notes(0, &mut messages);
        for (index, turn) in self.turns.iter().enumerate() {
            let message = self.message_id(turn.request);
            let state = self.turn_state(index);
            let opener = self.opener(index);
            let replied = &self.turns[opener];
            let mut asked = Json::object([
                ("id", message.as_str().into()),
                ("role", "user".into()),
                ("content", turn.text.as_str().into()),
                ("text", turn.text.as_str().into()),
                ("timestamp", seconds(turn.at)),
                ("turn_id", id(replied.request)),
                ("state", state.into()),
            ]);
            if opener != index {
                asked = asked.with("steered_into", self.message_id(replied.request));
            }
            let (held, version) = self.editing(index);
            if held {
                asked = asked.with("edit_held", true);
            }
            if version > 0 {
                asked = asked.with("edit_version", Json::Int(version as i64));
            }
            if state == "failed" {
                let cause = replied
                    .failure
                    .as_ref()
                    .map_or("ended_early", |f| cause(f.kind));
                asked = asked.with("cause", cause);
            }
            messages.push((message, asked));
            // The reply comes after everything that it answers.
            if let Some(answer) = self.shown_answer(opener)
                && self.members(opener).last() == Some(index)
            {
                let reply = self.reply_id(replied);
                let answered = Json::object([
                    ("id", reply.as_str().into()),
                    ("role", "assistant".into()),
                    ("content", answer.into()),
                    ("timestamp", seconds(replied.ended_at)),
                    ("turn_id", id(replied.request)),
                ]);
                messages.push((reply, answered));
            }
            self.push_notes(index + 1, &mut messages);
        }
        messages
    }

    /// The newest `limit` messages before the message `before`.
    pub(crate) fn history(&self, limit: Option<usize>, before: Option<&str>) -> Option<Json> {
        let mut messages = self.messages();
        if let Some(before) = before {
            let end = messages.iter().position(|(id, _)| id == before)?;
            messages.truncate(end);
        }
        let skipped = messages.len() - limit.unwrap_or(messages.len()).min(messages.len());
        let messages = messages.split_off(skipped);
        let oldest = messages.first().map(|(id, _)| id.clone());
        let mut view = Json::object([
            ("agent", self.config.agent.as_str().into()),
            ("session_id", id(self.session)),
            (
                "messages",
                messages
                    .into_iter()
                    .map(|(_, message)| message)
                    .collect::<Vec<_>>()
                    .into(),
            ),
        ]);
        if let Some(oldest) = oldest.filter(|_| skipped > 0) {
            view = view.with("next_before", oldest);
        }
        if let Some((running, _)) = &self.running
            && self.pending(*running)
            && self.turns[*running].begun
        {
            let turn = &self.turns[*running];
            let partial = Json::object([
                ("id", self.reply_id(turn).into()),
                ("content", turn.deltas.concat().into()),
            ]);
            view = view.with("reply", vec![partial]);
        }
        Some(view)
    }

    fn push_notes(&self, after: usize, messages: &mut Vec<(String, Json)>) {
        for note in self.notes.iter().filter(|note| note.after == after) {
            let message = self.message_id(note.id);
            let (role, content, from) = match &note.origin {
                Origin::Report => ("assistant", note.text.clone(), None),
                Origin::Telegram {
                    forwarded_from: Some(from),
                    ..
                } => (
                    "user",
                    format!("> {}", note.text.replace('\n', "\n> ")),
                    Some(from),
                ),
                Origin::Telegram { .. } => ("user", note.text.clone(), None),
            };
            let mut view = Json::object([
                ("id", message.as_str().into()),
                ("role", role.into()),
                ("content", content.into()),
                ("timestamp", seconds(note.at)),
            ]);
            if let Some(from) = from {
                let piece = Json::object([
                    ("from", from.as_str().into()),
                    ("date", Json::Null),
                    ("text", note.text.as_str().into()),
                ]);
                view = view.with("forwarded", vec![piece]);
            }
            messages.push((message, view));
        }
    }

    pub(crate) fn items(&self, filter: &ItemFilter) -> Vec<Json> {
        let goals = self.goals.iter().enumerate().map(|(index, goal)| {
            let (state, on_person) = self.goal_state(index);
            (
                goal.changed,
                "goal",
                state,
                on_person,
                self.goal_item(index),
            )
        });
        let cards = self.cards.iter().map(|card| {
            let open = card.state == CardState::Open;
            (
                card.changed,
                "todo",
                card_state(card),
                open,
                self.card_item(card),
            )
        });
        let questions = self.cards.iter().filter_map(|card| {
            let state = question_state(card);
            let item = self.question_item(card, card.asked_at?);
            Some((card.changed, "todo", state, state == "waiting", item))
        });
        let own = self.todos.iter().filter(|_| !filter.in_conversation);
        let todos = own.map(|row| {
            let state = todo_state(row);
            let open = row.todo.end().is_none();
            (row.changed, "todo", state, open, self.todo_item(row))
        });
        let mut items: Vec<_> = goals
            .chain(cards)
            .chain(questions)
            .chain(todos)
            .filter(|(_, kind, state, on_person, _)| {
                let ended = matches!(*state, "done" | "stopped" | "dropped");
                filter.kind.as_deref().is_none_or(|wanted| wanted == *kind)
                    && filter.on_person.is_none_or(|wanted| wanted == *on_person)
                    && filter.ended.is_none_or(|wanted| wanted == ended)
            })
            .collect();
        items.sort_by_key(|(changed, ..)| std::cmp::Reverse(*changed));
        items
            .into_iter()
            .take(filter.limit)
            .map(|(.., item)| item)
            .collect()
    }

    pub(crate) fn item(&self, wanted: Uuid) -> Option<Json> {
        if let Some(card) = self.card(wanted) {
            return Some(self.card_item(&self.cards[card]));
        }
        if let Some(card) = self.question(wanted) {
            let card = &self.cards[card];
            return Some(self.question_item(card, card.asked_at?));
        }
        if let Some(todo) = self.todo(wanted) {
            return Some(self.todo_item(todo));
        }
        let goal = self.goals.iter().position(|goal| goal.id == wanted)?;
        Some(self.goal_item(goal))
    }

    fn cards_of(&self, goal: usize) -> impl Iterator<Item = &Card> {
        self.cards.iter().filter(move |card| card.goal == goal)
    }

    fn goal_state(&self, index: usize) -> (&'static str, bool) {
        let goal = &self.goals[index].work.goal;
        match goal.status() {
            GoalStatus::Done => return ("done", false),
            GoalStatus::Stopped => return ("stopped", false),
            GoalStatus::Open => {}
        }
        if self.goals[index].held {
            return if self.pending(self.goals[index].turn) {
                ("waiting", false)
            } else {
                ("stuck", true)
            };
        }
        // A corrected goal keeps the cards of its earlier plans.
        let any = |state: CardState| {
            let planned = |card: &&Card| goal.state(card.step) != StepState::Removed;
            self.cards_of(index)
                .filter(planned)
                .any(|card| card.state == state)
        };
        let steps = &goal.plan().steps;
        let failed = steps
            .iter()
            .any(|step| self.job_failure(index, step.id).is_some());
        let reported = steps
            .iter()
            .any(|step| matches!(goal.state(step.id), StepState::Reported(_)));
        if failed
            || self.review_failure(index).is_some()
            || any(CardState::Unknown)
            || any(CardState::Rejected)
        {
            ("stuck", true)
        } else if any(CardState::Sending) || self.job_running(index) {
            ("running", false)
        } else if any(CardState::Open) {
            ("waiting", true)
        } else if reported {
            ("waiting", false)
        } else {
            ("not_started", false)
        }
    }

    /// Why a finished result does not complete the goal.
    fn review_failure(&self, index: usize) -> Option<&'static str> {
        let goal = &self.goals[index].work.goal;
        let record = goal.record(goal.plan_version());
        match (record.verification, record.review) {
            (Some(Evidence::Missing | Evidence::Unreadable), _) => {
                Some("the result could not be verified")
            }
            (_, Some(review)) if !review.accepted => Some("the result is not what was asked for"),
            _ => None,
        }
    }

    fn goal_item(&self, index: usize) -> Json {
        let row = &self.goals[index];
        let (state, on_person) = self.goal_state(index);
        let sent = self
            .cards_of(index)
            .filter(|card| card.state == CardState::Sent)
            .filter(|card| matches!(row.work.goal.state(card.step), StepState::Reported(_)))
            .count();
        let progress = row.work.goal.progress();
        let open = row.work.goal.status() == GoalStatus::Open;
        let flag = if on_person && state == "stuck" {
            Json::from("stuck")
        } else if state == "stopped" {
            "stopped".into()
        } else {
            Json::Null
        };
        let detail = Json::object([
            ("purpose", Json::Null),
            ("area", row.area.as_deref().into()),
            ("direction", row.title.as_str().into()),
            ("expected", row.title.as_str().into()),
            ("decisions", vec![].into()),
            ("finish", Json::Null),
            // A receipt proves its own step. The check of the whole result proves them all.
            ("tasks_verified", sent.max(progress.verified).into()),
            ("tasks_planned", progress.planned.into()),
            (
                "waits",
                if open { self.waits(index, row) } else { vec![] }.into(),
            ),
            ("follows", Json::Null),
            ("followed_by", vec![].into()),
            ("since", seconds(row.at)),
            ("nowLine", Json::Null),
            ("workers", vec![].into()),
            ("flag", flag),
        ]);
        self.item_base(row.id, "goal", row.shown_title(), state, on_person)
            .with("since", seconds(row.changed))
            .with("detail", vec![])
            .with("line", "")
            .with("goal_id", Json::Null)
            .with("goal", detail)
    }

    fn waits(&self, index: usize, row: &GoalRow) -> Vec<Json> {
        let why = |kind: &str, why: &str| {
            vec![Json::object([("kind", kind.into()), ("why", why.into())])]
        };
        if row.held {
            return why("held", "the request was corrected and has no new plan yet");
        }
        if let Some(failure) = self.review_failure(index) {
            return why("checks", failure);
        }
        let goal = &row.work.goal;
        let steps = &goal.plan().steps;
        steps
            .iter()
            .filter_map(|step| {
                let card = self.cards_of(index).filter(|c| c.step == step.id).last();
                if let Some(card) = card {
                    if card.state == CardState::Unknown && card.lookup == Lookup::Asked {
                        let question = ("todo", id(card.question()));
                        return Some(Json::object([("kind", "owner".into()), question]));
                    }
                    let (kind, why) = match card.state {
                        CardState::Unknown if card.lookup == Lookup::Altered => {
                            ("held", Some("what arrived is not what the owner approved"))
                        }
                        CardState::Open => ("owner", None),
                        CardState::Sending => ("running", None),
                        CardState::Unknown => {
                            ("checks", Some("the outcome of the send is unknown"))
                        }
                        CardState::Rejected => ("held", Some("the owner rejected the send")),
                        CardState::Sent | CardState::NotSent | CardState::Withdrawn => return None,
                    };
                    let mut wait = Json::object([("kind", kind.into()), ("todo", id(card.id))]);
                    if let Some(why) = why {
                        wait = wait.with("why", why);
                    }
                    return Some(wait);
                }
                if let Some(why) = self.job_failure(index, step.id) {
                    return Some(Json::object([("kind", "held".into()), ("why", why.into())]));
                }
                let kind = match goal.state(step.id) {
                    StepState::Queued(_) => "to_start",
                    StepState::Running(_) => "running",
                    StepState::Waiting(_) | StepState::Held(_) => "held",
                    StepState::Skipped(_) => "skipped",
                    StepState::Reported(_) => "checks",
                    _ => return None,
                };
                Some(Json::object([("kind", kind.into())]))
            })
            .collect()
    }

    fn card_item(&self, card: &Card) -> Json {
        let open = card.state == CardState::Open;
        let target = card.target();
        let line = match (&card.state, card.lookup) {
            (CardState::Unknown, Lookup::Altered) => {
                "What arrived is not what you approved. It is not sent again."
            }
            (CardState::Unknown, _) => "It may have been sent. The receiver has to be checked.",
            (CardState::NotSent, _) => "It was approved but did not go out.",
            (CardState::Withdrawn, _) if card.withdrawn => "You withdrew the request behind it.",
            (CardState::Withdrawn, _) => "The request behind it was corrected.",
            _ => "",
        };
        let answer = match card.state {
            CardState::Open | CardState::Withdrawn => None,
            CardState::Rejected => Some("reject"),
            _ => Some("approve"),
        };
        let words = Json::object([
            ("action", "Send a message".into()),
            ("about", target.as_str().into()),
            ("command", false.into()),
            ("beside", vec![Json::from(card.body.as_str())].into()),
            (
                "text",
                format!(
                    "Send a message from {} to {target}: {}",
                    card.act.account, card.body
                )
                .into(),
            ),
        ]);
        let mut data = Json::object([
            ("account", card.act.account.as_str().into()),
            ("body", card.mail.send.body.as_str().into()),
        ]);
        if !card.mail.subject.is_empty() {
            data = data.with("subject", card.mail.subject.as_str());
        }
        if !card.mail.attachments.is_empty() {
            let files = card.mail.attachments.iter().zip(&card.act.attachments);
            let files = files.map(|(file, approved)| {
                Json::object([
                    ("name", file.name.as_str().into()),
                    ("mime", file.mime.as_str().into()),
                    ("size", Json::Int(file.bytes.len() as i64)),
                    ("sha256", hex(&approved.digest.0).into()),
                ])
            });
            data = data.with("attachments", files.collect::<Vec<_>>());
        }
        let approval = Json::object([
            ("target", target.as_str().into()),
            ("code", "message_send".into()),
            ("data", data),
            ("words", words),
        ]);
        let title = format!("Send to {target}");
        self.item_base(card.id, "todo", &title, card_state(card), open)
            .with("since", seconds(if open { card.at } else { card.changed }))
            .with("detail", vec![])
            .with("line", line)
            .with("goal_id", id(self.goals[card.goal].id))
            .with(
                "todo",
                TodoView {
                    approval: true,
                    open,
                    reopenable: self.can_be_reopened(card),
                    material: &card.body,
                    answer,
                    by: answer.map(|_| "person"),
                }
                .json()
                .with("approval", approval),
            )
    }

    /// Asks the owner whether a send went out that the core could not find.
    fn question_item(&self, card: &Card, asked_at: u64) -> Json {
        let state = question_state(card);
        let open = state == "waiting";
        let target = card.target();
        let which = if card.withdrawn {
            "that you approved among those you sent".to_owned()
        } else {
            format!("from {} at {target}", card.act.account)
        };
        let text = format!(
            "Approve only if you found the message {which}. Nothing is sent, whatever you answer. If you reject, it stays unknown and you are not asked again."
        );
        let words = Json::object([
            ("action", "Confirm that a message was sent".into()),
            ("about", target.as_str().into()),
            ("command", false.into()),
            ("beside", vec![Json::from(card.body.as_str())].into()),
            ("text", text.as_str().into()),
        ]);
        let approval = Json::object([("target", target.as_str().into()), ("words", words)]);
        let answer = match card.lookup {
            Lookup::Unconfirmed => Some("reject"),
            _ if state == "done" => Some("approve"),
            _ => None,
        };
        let title = format!("Was the message to {target} sent?");
        let since = if open { asked_at } else { card.changed };
        self.item_base(card.question(), "todo", &title, state, open)
            .with("since", seconds(since))
            .with("detail", vec![])
            .with("line", if open { text.as_str() } else { "" })
            .with("goal_id", id(self.goals[card.goal].id))
            .with(
                "todo",
                TodoView {
                    approval: true,
                    open,
                    reopenable: false,
                    material: &card.body,
                    answer,
                    by: answer.map(|_| "person"),
                }
                .json()
                .with("approval", approval),
            )
    }

    /// A to-do of the owner's own. It belongs to no goal and no conversation.
    fn todo_item(&self, row: &TodoRow) -> Json {
        let open = row.todo.end().is_none();
        let (answer, by) = match row.todo.end() {
            None => (None, None),
            Some(TodoEnd::Owner(words)) => (Some(words.as_str()), Some("person")),
            Some(TodoEnd::Tracker) => (None, Some("core")),
        };
        let content = row.todo.content();
        let mut view = TodoView {
            approval: false,
            open,
            reopenable: row.todo.can_be_reopened(),
            material: "",
            answer,
            by,
        }
        .json();
        let text = |text: &Option<String>| text.as_deref().map(Json::from);
        let state = |closed| Json::from(if closed { "closed" } else { "open" });
        let labels = content.labels.iter().map(|label| label.as_str().into());
        let labels: Vec<Json> = labels.collect();
        let fields = [
            ("once_key", text(&content.once_key)),
            ("external_ref", text(&content.reference)),
            ("external_state", content.closed.map(state)),
            ("external_revision", content.revision.map(Json::Int)),
            ("milestone", text(&content.milestone)),
            ("labels", (!labels.is_empty()).then(|| labels.into())),
        ];
        for (name, value) in fields {
            if let Some(value) = value {
                view = view.with(name, value);
            }
        }
        Json::object([
            ("id", id(row.id)),
            ("kind", "todo".into()),
            ("title", content.text.as_str().into()),
            ("state", todo_state(row).into()),
            ("agent", self.config.agent.as_str().into()),
            ("doer", Json::Null),
            ("on_person", open.into()),
            ("goal_id", Json::Null),
            ("task_id", Json::Null),
            ("conversation_id", Json::Null),
            ("due", content.due.as_deref().into()),
            ("since", seconds(row.since)),
            ("detail", vec![].into()),
            ("line", "".into()),
        ])
        .with("todo", view)
    }

    fn item_base(&self, of: Uuid, kind: &str, title: &str, state: &str, on_person: bool) -> Json {
        Json::object([
            ("id", id(of)),
            ("kind", kind.into()),
            ("title", title.into()),
            ("state", state.into()),
            ("agent", self.config.agent.as_str().into()),
            ("doer", Json::Null),
            ("on_person", on_person.into()),
            ("task_id", Json::Null),
            ("conversation_id", id(self.session)),
            ("due", Json::Null),
        ])
    }
}

fn todo_state(row: &TodoRow) -> &'static str {
    match row.todo.end() {
        None => "not_started",
        Some(_) => "done",
    }
}

fn card_state(card: &Card) -> &'static str {
    match card.state {
        CardState::Open => "waiting",
        CardState::Sending => "running",
        CardState::Unknown => "stuck",
        CardState::Withdrawn => "dropped",
        CardState::Rejected | CardState::Sent | CardState::NotSent => "done",
    }
}

fn question_state(card: &Card) -> &'static str {
    match (&card.state, card.lookup) {
        (CardState::Unknown, Lookup::Asked) => "waiting",
        (_, Lookup::Unconfirmed) => "done",
        (CardState::Sent, _) if card.confirmed => "done",
        // The receiver's record answered it.
        _ => "dropped",
    }
}

/// What every to-do has.
struct TodoView<'a> {
    /// An agent asks for approve or reject. Otherwise it is the owner's own.
    approval: bool,
    open: bool,
    reopenable: bool,
    material: &'a str,
    answer: Option<&'a str>,
    by: Option<&'static str>,
}

impl TodoView<'_> {
    fn json(self) -> Json {
        let options = |wanted: bool| -> Json {
            let options = if wanted {
                vec!["approve".into(), "reject".into()]
            } else {
                vec![]
            };
            options.into()
        };
        let opened_by = if self.approval { "agent" } else { "person" };
        Json::object([
            ("options", options(self.approval)),
            ("reason", "".into()),
            ("material", self.material.into()),
            ("answer", self.answer.into()),
            ("note", Json::Null),
            ("answered_by", self.by.into()),
            ("answer_source", Json::Null),
            ("opened_by", opened_by.into()),
            ("judgement", false.into()),
            ("shown", true.into()),
            ("went_ahead", false.into()),
            ("endable", (!self.approval).into()),
            ("assignedAgent", Json::Null),
            ("prepared", Json::Null),
            (
                "accepts",
                Json::object([
                    ("options", options(self.approval && self.open)),
                    ("reason", (!self.open).then_some("not_open").into()),
                ]),
            ),
            (
                "reopen",
                Json::object([
                    ("allowed", self.reopenable.into()),
                    (
                        "reason",
                        (!self.reopenable).then_some("not_reopenable").into(),
                    ),
                ]),
            ),
        ])
    }
}
