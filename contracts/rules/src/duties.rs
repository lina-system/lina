//! The five duties of a core. No method has a default body, so a core that leaves a duty out does not compile.

use std::fmt;

use crate::Agent;

/// A core: all five duties, never fewer.
pub trait Core: Define + Provide + Permit + Commit + Stop + Send + Sync {}

impl<T: Define + Provide + Permit + Commit + Stop + Send + Sync> Core for T {}

/// Says who the agents are.
pub trait Define {
    /// The agents as they are now. What the person changed later wins over the product's contract.
    fn agents(&self) -> impl Future<Output = Result<Vec<Agent>, Refusal>> + Send;
}

/// Hands an engine what its run may use.
pub trait Provide {
    /// Stored material that this run may read. What it may not read is left out.
    fn material(
        &self,
        run: &Run,
        ask: &Ask,
    ) -> impl Future<Output = Result<Vec<Material>, Refusal>> + Send;

    /// One question to a model and its answer. The core chooses the model by the run's purpose, and ends the call with
    /// [`Refusal::Stopped`] when the run is stopped.
    fn answer(
        &self,
        run: &Run,
        call: &ModelCall,
    ) -> impl Future<Output = Result<String, Refusal>> + Send;
}

/// Decides whether an act may happen.
pub trait Permit {
    /// Asked before the act, each time. It may wait for the person. A core that cannot decide refuses.
    fn permit(&self, run: &Run, act: &Act) -> impl Future<Output = Verdict> + Send;
}

/// Makes a result count. Only the core writes: an engine proposes.
pub trait Commit {
    /// Checks the proposal and keeps it. After a stop of the run it answers [`Refusal::Stopped`] and keeps nothing.
    fn commit(
        &self,
        run: &Run,
        proposal: Proposal,
    ) -> impl Future<Output = Result<Receipt, Refusal>> + Send;
}

/// Ends a run.
pub trait Stop {
    /// Stops the run for good. From the moment this returns, nothing of the run is committed.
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

/// One piece of work of an engine. It goes with every question to the core.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Run {
    pub id: String,
    /// The agent the work is for, or none when it is for no single agent.
    pub agent: Option<String>,
    /// What the work is for, in a word the core knows. It decides the model, the limits and where the cost is counted.
    pub purpose: String,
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
    /// Whether the engine may keep something made from it after the run.
    pub may_keep: bool,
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
    /// The most tokens the answer may have.
    pub max_output: u32,
}

/// Something an engine wants to do outside itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Act {
    /// The kind of act, in a word the core knows.
    pub kind: String,
    /// What exactly would happen, as the person would read it.
    pub detail: String,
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
    #[error("the core could not do it: {0}")]
    Failed(String),
}
