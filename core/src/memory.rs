//! Memory domain: pages, briefings, collector intake, linking, refinement, and sources.

pub(crate) mod admission;
pub mod ask;
pub mod bonds;
pub mod briefing;
pub(crate) mod corrections;
pub mod exclusion;
pub mod expand;
pub mod feed;
pub mod forget;
pub mod friendships;
pub mod habits;
pub mod impact;
pub mod inner;
pub mod inner_deriver;
pub mod interpretations;
pub mod keep;
pub mod learn;
pub(crate) mod lines;
pub(crate) mod mail_period;
pub mod milestones;
pub(crate) mod notebook;
pub use lina_cognition::ontology;
pub(crate) mod own_words;
pub mod pages;
pub mod people;
pub mod reads;
pub(crate) mod recall;
pub mod reembed;
pub(crate) mod refine;
pub(crate) mod relationship;
#[cfg(feature = "test-tools")]
pub use refine::{
    Refiner,
    consolidate::Consolidate,
    extract::{Extract, Outcome as ExtractionOutcome},
    peer::{Outcome as PeerOutcome, Peer},
    person::{Outcome as PersonOutcome, Person},
    promote::Promote,
    summary::Summary,
};
pub mod rhythm;
pub mod routine_outputs;
pub(crate) mod source_times;
pub(crate) mod sources;
pub mod style;
pub(crate) mod summaries;
pub mod tastes;
pub mod terms;
pub mod trust;
