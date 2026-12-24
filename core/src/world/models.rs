// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! One routing table for World steps (lina#1951).
//!
//! Cheap steps use the configured cheap model; only steps whose text the owner reads use the
//! stronger model. No allowance or cap lives here (owner decision 2026-12-18).

pub const SELECTION_PREFIX: &str = "world:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(usize)]
pub enum WorldStep {
    InnerJudgment = 0,
    DayGeneration = 1,
    SpeakCheck = 2,
    PairExchange = 3,
    PictureReview = 4,
    OwnerText = 5,
}

pub const STEPS: usize = WorldStep::ALL.len();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelTier {
    Cheap,
    Strong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepRoute {
    pub step: WorldStep,
    pub tier: ModelTier,
    pub owner_reads: bool,
    pub effort: &'static str,
}

const fn route(
    step: WorldStep,
    tier: ModelTier,
    owner_reads: bool,
    effort: &'static str,
) -> StepRoute {
    StepRoute {
        step,
        tier,
        owner_reads,
        effort,
    }
}

#[rustfmt::skip]
pub const TABLE: [StepRoute; STEPS] = [
    route(WorldStep::InnerJudgment, ModelTier::Cheap,  false, "low"),
    route(WorldStep::DayGeneration, ModelTier::Cheap,  false, "low"),
    route(WorldStep::SpeakCheck,    ModelTier::Cheap,  false, "low"),
    route(WorldStep::PairExchange,  ModelTier::Cheap,  false, "low"),
    route(WorldStep::PictureReview, ModelTier::Cheap,  false, "low"),
    route(WorldStep::OwnerText,     ModelTier::Strong, true,  "medium"),
];

const _: () = {
    let mut at = 0;
    while at < STEPS {
        assert!(TABLE[at].step as usize == at);
        assert!(matches!(TABLE[at].tier, ModelTier::Strong) == TABLE[at].owner_reads);
        at += 1;
    }
};

impl WorldStep {
    pub const ALL: [Self; 6] = [
        Self::InnerJudgment,
        Self::DayGeneration,
        Self::SpeakCheck,
        Self::PairExchange,
        Self::PictureReview,
        Self::OwnerText,
    ];

    pub const fn spec(self) -> StepRoute {
        TABLE[self as usize]
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::InnerJudgment => "inner_judgment",
            Self::DayGeneration => "day_generation",
            Self::SpeakCheck => "speak_check",
            Self::PairExchange => "pair_exchange",
            Self::PictureReview => "picture_review",
            Self::OwnerText => "owner_text",
        }
    }

    pub const fn selection(self) -> &'static str {
        match self {
            Self::InnerJudgment => "world:inner_judgment",
            Self::DayGeneration => "world:day_generation",
            Self::SpeakCheck => "world:speak_check",
            Self::PairExchange => "world:pair_exchange",
            Self::PictureReview => "world:picture_review",
            Self::OwnerText => "world:owner_text",
        }
    }

    /// Existing `public.model_calls.purpose` value until a dedicated `world` purpose exists.
    /// `selection` (`world:<step>`) separates every World row from existing purpose totals.
    pub const fn ledger_purpose(self) -> &'static str {
        match self {
            Self::InnerJudgment | Self::SpeakCheck | Self::PictureReview => "judge",
            Self::DayGeneration | Self::PairExchange | Self::OwnerText => "sentence",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.name() == name)
    }

    pub fn from_selection(selection: &str) -> Option<Self> {
        selection
            .strip_prefix(SELECTION_PREFIX)
            .and_then(Self::parse)
    }
}

/// Configured cheap and strong model ids resolved through [`TABLE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldModels {
    pub cheap: String,
    pub strong: String,
    /// The effort the settings name for the cheap model; the table's when there is none.
    pub cheap_effort: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedModel<'a> {
    pub step: WorldStep,
    pub model: &'a str,
    pub effort: &'a str,
}

impl WorldModels {
    pub fn resolve(&self, step: WorldStep) -> ResolvedModel<'_> {
        let spec = step.spec();
        let (model, effort) = match spec.tier {
            ModelTier::Cheap => (
                self.cheap.as_str(),
                self.cheap_effort.as_deref().unwrap_or(spec.effort),
            ),
            ModelTier::Strong => (self.strong.as_str(), spec.effort),
        };
        ResolvedModel {
            step,
            model,
            effort,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_owner_read_steps_use_the_strong_model() {
        let models = WorldModels {
            cheap: "cheap-model".into(),
            strong: "strong-model".into(),
            cheap_effort: None,
        };
        for step in WorldStep::ALL {
            let spec = step.spec();
            let resolved = models.resolve(step);
            assert_eq!(WorldStep::parse(step.name()), Some(step));
            assert_eq!(WorldStep::from_selection(step.selection()), Some(step));
            assert!(step.selection().starts_with(SELECTION_PREFIX));
            assert!(crate::world::agent::EFFORTS.contains(&resolved.effort));
            if spec.owner_reads {
                assert_eq!(step, WorldStep::OwnerText);
                assert_eq!(spec.tier, ModelTier::Strong);
                assert_eq!(resolved.model, "strong-model");
            } else {
                assert_eq!(spec.tier, ModelTier::Cheap);
                assert_eq!(resolved.model, "cheap-model");
            }
        }
        assert_eq!(WorldStep::from_selection("subagent.S"), None);
        assert_eq!(WorldStep::from_selection("world:unknown"), None);
    }
}
