//! Memory domain: pages, briefings, channel intake, linking, refinement, and sources.

pub(crate) mod admission;
pub mod ask;
pub mod briefing;
pub(crate) mod channel_notice;
pub(crate) mod corrections;
pub mod expand;
pub mod forget;
pub mod inner;
pub mod inner_deriver;
pub mod interpretations;
pub mod keep;
pub mod learn;
pub(crate) mod mail_period;
pub mod milestones;
pub(crate) mod notebook;
pub use lina_cognition::ontology;
pub(crate) mod own_words;
pub mod pages;
pub mod people;
pub mod readers;
pub mod reads;
pub(crate) mod recall;
pub mod reembed;
pub(crate) mod refine;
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
pub mod routine_outputs;
pub(crate) mod source_times;
pub(crate) mod sources;
pub mod style;
pub(crate) mod summaries;
pub mod terms;
pub mod trust;

pub use channel_notice::channel_notices;
pub use sources::{NoPassage, passage_in_entry};
