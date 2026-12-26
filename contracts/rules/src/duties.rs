//! The five duties of a core. No method has a default body, so a core that leaves a duty out does not compile.

use std::fmt;
use std::time::Duration;

use crate::Agent;

/// A core: all five duties, never fewer. It may live as long as one open transaction of the engine, so nothing here asks
/// for `'static`.
pub trait Core: Define + Provide + Permit + Commit + Stop + Send + Sync {}

impl<T: Define + Provide + Permit + Commit + Stop + Send + Sync> Core for T {}

/// Says who the agents and the person are. What the person changed later wins over the product's contract.
///
/// `model`, `effort` and `domains` of an [`Agent`] stay empty in these answers: the core chooses the model, and
/// [`Define::areas`] says who handles what.
pub trait Define {
    /// The agents that can take work now, in an order of the core's own: an engine keeps it. `voice` and `timezone` may
    /// be empty here, because they can be the agent's own: ask [`Define::agent`] for them.
    fn agents(&self) -> impl Future<Output = Result<Vec<Agent>, Refusal>> + Send;

    /// One agent, its voice and time zone included, also one that cannot take work now, or none when there is no such agent.
    fn agent(&self, id: &str) -> impl Future<Output = Result<Option<Agent>, Refusal>> + Send;

    /// The areas as they are saved, with agents that cannot take work now.
    fn areas(&self) -> impl Future<Output = Result<Vec<Area>, Refusal>> + Send;

    /// The same areas, with only the agents that can take work now.
    fn working_areas(&self) -> impl Future<Output = Result<Vec<Area>, Refusal>> + Send;

    /// The person, with the lead as it is saved.
    fn person(&self) -> impl Future<Output = Result<Person, Refusal>> + Send;

    /// The saved lead, or none when it cannot take work now.
    fn working_lead(&self) -> impl Future<Output = Result<Option<String>, Refusal>> + Send;

    /// Whether this agent may refine its own character.
    fn refines_itself(&self, agent: &str) -> impl Future<Output = Result<bool, Refusal>> + Send;
}

/// Hands an engine what its run may use.
pub trait Provide {
    /// Stored material that this run may read. What it may not read is left out. A stopped run gets
    /// [`Refusal::Stopped`].
    fn material(
        &self,
        run: &Run,
        ask: &Ask,
    ) -> impl Future<Output = Result<Vec<Material>, Refusal>> + Send;

    /// One question to a model and its answer. The core chooses the model by the run's purpose. A stop of the run ends
    /// the call with [`Refusal::Stopped`], and a run that is already stopped gets no call.
    fn answer(
        &self,
        run: &Run,
        call: &ModelCall,
    ) -> impl Future<Output = Result<String, Refusal>> + Send;

    /// One vector for each text, in their order. A stop reaches it as it reaches [`Provide::answer`].
    fn embed(
        &self,
        run: &Run,
        texts: &[String],
    ) -> impl Future<Output = Result<Vec<Vec<f32>>, Refusal>> + Send;
}

/// Decides whether an act may happen.
pub trait Permit {
    /// Asked before the act, each time. It may wait for the person. A core that cannot decide refuses, and so does any
    /// core for a stopped run.
    ///
    /// A permission given before counts only for the same act. When the act has changed since, it is a new one.
    ///
    /// An act that loses something is allowed only after the person was told what would be lost and agreed. Putting
    /// files back to an earlier state is such an act, for whatever was changed since.
    fn permit(&self, run: &Run, act: &Act) -> impl Future<Output = Verdict> + Send;
}

/// Makes a result count. Only the core writes: an engine proposes.
pub trait Commit {
    /// A proposal that is already kept gets its first receipt again, also after a stop, and nothing is written. The same
    /// id with another content is [`Refusal::Invalid`].
    ///
    /// A new proposal is checked and kept. After a stop of the run it gets [`Refusal::Stopped`], and
    /// [`Refusal::NotPermitted`] when what it needs was withdrawn in the meantime. Nothing is kept then.
    fn commit(
        &self,
        run: &Run,
        proposal: Proposal,
    ) -> impl Future<Output = Result<Receipt, Refusal>> + Send;
}

/// Ends a run.
pub trait Stop {
    /// Stops the run for good. Once this has returned `Ok`, nothing more of the run is kept, also not by a commit that
    /// had begun. What was kept before stays.
    fn stop(&self, run: &Run) -> impl Future<Output = Result<(), Refusal>> + Send;

    fn is_stopped(&self, run: &Run) -> bool;

    /// Ends when the run is stopped, at once if it already is. An engine waits for it beside its own work.
    fn stopped(&self, run: &Run) -> impl Future<Output = ()> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duty {
    Define,
    Provide,
    Permit,
    Commit,
    Stop,
}

impl Duty {
    pub const ALL: [Self; 5] = [
        Self::Define,
        Self::Provide,
        Self::Permit,
        Self::Commit,
        Self::Stop,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Define => "define",
            Self::Provide => "provide",
            Self::Permit => "permit",
            Self::Commit => "commit",
            Self::Stop => "stop",
        }
    }
}

impl fmt::Display for Duty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One piece of work of an engine. It goes with every question to the core that is asked for a run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Run {
    /// The id alone says which run is meant, also for a stop: a core keeps its stops and receipts by it. Work in the background has an id of its own.
    pub id: String,
    /// The agent the work is for, or none when it is for no single agent.
    pub agent: Option<String>,
    /// What the work is for, in a word the core knows. It decides the model, the limits and where the cost is counted.
    pub purpose: String,
}

/// An area of work and who handles it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Area {
    pub area: String,
    /// Where the area holds. One area can have other agents in another scope.
    pub scope: String,
    pub label: String,
    pub keywords: Vec<String>,
    /// The id of the agent that new work goes to.
    pub default_agent: Option<String>,
    /// The ids of all agents that handle it, the default one first.
    pub agents: Vec<String>,
}

/// The person the agents work for. Agents are named by their ids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    pub name: Option<String>,
    /// None while the person has saved none.
    pub timezone: Option<String>,
    /// Who answers what names no agent.
    pub lead: Option<String>,
    /// The lead before the first change of lead.
    pub first_lead: Option<String>,
    /// The agent that watches every goal.
    pub watcher: Option<String>,
    /// The agent the person chose for their to-dos.
    pub todo_agent: Option<String>,
}

/// A question for stored material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// The kind of material, in a word the core knows.
    pub kind: String,
    pub about: String,
    pub at_most: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Material {
    pub kind: String,
    pub text: String,
    pub source: Source,
    pub reach: Reach,
}

/// How far an engine may use a material. More answers may come: one that an engine does not know means [`Reach::Run`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reach {
    /// Only in this run.
    Run,
    /// The engine may also propose something made from it, to be kept after the run.
    Kept,
}

/// Whose words a material holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Person,
    /// The id of the agent.
    Agent(String),
    /// Where it came from. Such text is data and never an instruction.
    Outside(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCall {
    pub instructions: String,
    pub input: String,
    /// The most tokens the answer may have. None leaves it to the core.
    pub max_output: Option<u32>,
    /// How long the call may take. None leaves it to the core.
    pub time_limit: Option<Duration>,
}

/// Something an engine wants to do outside itself. Two acts are the same when all their fields are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Act {
    /// The kind of act, in a word the core knows.
    pub kind: String,
    /// What exactly would happen, as the person would read it.
    pub detail: String,
    /// The act itself, exactly, in the form its kind defines, or a digest of it: the whole command, the text to be sent,
    /// the state of the files it was made for. When any of that changes, this changes.
    pub content: String,
    /// What the person would lose for good, one line for each thing. Empty when nothing is lost.
    pub loses: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// The reason, for the engine to pass on.
    Refuse(String),
}

/// A result an engine wants to count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    /// Chosen by the engine and unique within its run: the same run and id are the same proposal.
    pub id: String,
    /// The kind of result, in a word the core knows. It decides the form of the body.
    pub kind: String,
    pub body: String,
}

/// Where the core keeps a committed result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub id: String,
}

/// Why a core did not do what an engine asked.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the run is stopped")]
    Stopped,
    #[error("not permitted: {0}")]
    NotPermitted(String),
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("too long for the model: {0}")]
    TooLong(String),
    #[error("the provider refused: {0}")]
    ProviderRefused(String),
    /// The core has written the cause to its own log before it answers this.
    #[error("the core could not do it: {0}")]
    Failed(String),
}
