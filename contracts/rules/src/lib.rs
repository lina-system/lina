//! The rules of a core, and the form in which a product says how it uses one.
//!
//! **Unstable.** Any name here may change until a second real core has been tried with these rules.
//!
//! An engine is given a [`Core`] and reaches everything else through its five duties: [`Define`], [`Provide`],
//! [`Permit`], [`Commit`] and [`Stop`]. A product gives a folder, read by [`Contract::read`]. The contract has no field
//! for a duty, so no product can switch one off.

mod contract;
mod duties;

pub use contract::{
    Agent, Contract, Domain, FORMAT, Fault, Feature, Methods, Refused, Texts, World,
};
pub use duties::{
    Act, Area, Ask, Commit, Core, Define, Duty, Material, ModelCall, Permit, Person, Proposal,
    Provide, Reach, Receipt, Refusal, Run, Source, Stop, Verdict,
};
