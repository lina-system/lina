// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Agents, and the goals, tasks and to-dos they keep (`contracts/openapi/{world,goals}.yaml`).
//!
//! Only the fields a conversation list and the waiting list draw. The rest of an item is read when it is opened.

use serde::{Deserialize, Serialize};

use crate::{AgentId, ItemId};

/// The answer of `GET /agents`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AgentList {
    /// The agents, in the core's order.
    pub agents: Vec<Agent>,
}

/// One agent, as a row of the conversation list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    /// Its id.
    pub id: AgentId,
    /// Its name.
    pub name: String,
    /// What it is good at.
    pub specialty: String,
    /// Its colour, as `#RRGGBB`.
    pub color: Option<String>,
    /// When its conversation last had a message, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<f64>,
}

/// The answer of `GET /goals/items`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ItemList {
    /// The items, in the core's order.
    pub items: Vec<Item>,
}

/// A goal, a task or a to-do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Its id.
    pub id: ItemId,
    /// Its title.
    pub title: String,
    /// How it stands.
    pub state: ItemState,
    /// One line about how it stands.
    pub line: String,
    /// When it last changed, in Unix seconds.
    pub since: i64,
    /// The agent that keeps it.
    pub agent: AgentId,
    /// Whether it waits on the owner.
    pub on_person: bool,
    /// The goal it belongs to.
    pub goal_id: Option<ItemId>,
    /// The day it is due, as `YYYY-MM-DD`.
    pub due: Option<String>,
    /// What only its kind has.
    #[serde(flatten)]
    pub detail: ItemDetail,
}

impl Item {
    /// The to-do, when this item is an open one that was shown to the owner and still needs them.
    pub fn waiting_todo(&self) -> Option<&Todo> {
        let ItemDetail::Todo { todo } = &self.detail else {
            return None;
        };
        let open = !matches!(self.state, ItemState::Done | ItemState::Dropped);
        (open && self.on_person && todo.shown && !todo.went_ahead).then_some(&**todo)
    }
}

/// How an item stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    /// Nothing was done yet.
    NotStarted,
    /// Work is under way.
    Running,
    /// It waits for someone or something.
    Waiting,
    /// It was stopped.
    Stopped,
    /// It cannot go on by itself.
    Stuck,
    /// It ended with its result.
    Done,
    /// It was given up.
    Dropped,
    /// A state this build does not know.
    #[serde(other)]
    Other,
}

/// What only one kind of item has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemDetail {
    /// An outcome an agent works toward. It has its own conversation.
    Goal {
        /// Its details.
        goal: Goal,
    },
    /// A step of a goal.
    Task,
    /// Something only the owner can do or decide.
    Todo {
        /// Its details.
        todo: Box<Todo>,
    },
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// The details of a goal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    /// The line its agent wrote about the work under way.
    #[serde(rename = "nowLine")]
    pub now_line: Option<String>,
    /// What it waits for.
    pub waits: Vec<GoalWait>,
}

/// One thing a goal waits for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalWait {
    /// What kind of wait it is, such as `running`, `queued` or `todo`.
    pub kind: String,
    /// The title of the task it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The title of the to-do it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo: Option<String>,
}

/// The details of a to-do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    /// The offered answers.
    pub options: Vec<String>,
    /// The answer the agent recommends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommend: Option<String>,
    /// Why it is asked.
    pub reason: String,
    /// The answer.
    pub answer: Option<String>,
    /// Who answered.
    pub answered_by: Option<AnsweredBy>,
    /// Who opened it. The owner's own to-dos are not questions.
    pub opened_by: OpenedBy,
    /// Whether the core has shown it to the owner.
    pub shown: bool,
    /// Whether it went ahead on its recommendation.
    pub went_ahead: bool,
    /// Whether the owner may tick it off without an answer.
    pub endable: bool,
    /// On an approval card: what is asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
}

/// Who answered a to-do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    /// The owner.
    Person,
    /// An agent.
    Agent,
    /// The core.
    Core,
    /// Someone this build does not know.
    #[serde(other)]
    Other,
}

/// Who opened a to-do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenedBy {
    /// The owner.
    Person,
    /// An agent.
    Agent,
    /// Someone this build does not know.
    #[serde(other)]
    Other,
}

/// What an approval card asks for. An answer sends the target and revision back, so it counts only for what was shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// The action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// What the action is on.
    pub target: String,
    /// The version of the target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The decision the card is bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecision>,
    /// The request in the owner's words.
    pub words: ApprovalWords,
}

/// The decision an approval card is bound to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    /// Its id.
    pub id: i64,
}

/// An approval in the owner's words, the same on every surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalWords {
    /// What is to be done.
    pub action: String,
    /// What it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Whether `action` is a command to draw as code.
    pub command: bool,
    /// What else to say beside it.
    pub beside: Vec<String>,
    /// All of it on one line.
    pub text: String,
}
