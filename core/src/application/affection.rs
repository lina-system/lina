// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Joins an agent's affection and mood (`memory::bonds`) with its character (`world::character`): how fast a mood fades,
//! how strong it may start and how much of it shows are settings of the agent, not feelings (lina#179).

use chrono::{DateTime, Utc};

use crate::memory::bonds::{
    self, ApplyResult, BondError, BondEventInput, BondState, Character, DisplayRule, MoodPace,
    MoodStrength, validate_slip_sentence,
};
use crate::store::{AgentId, StoreError, Transaction};
use crate::world::character;

/// The state of `(agent, person)` at `now`, as this agent's character lets it fade and show.
pub async fn read(
    tx: &Transaction<'_>,
    agent: &AgentId,
    person: &str,
    now: DateTime<Utc>,
) -> Result<BondState, StoreError> {
    let words = character::of(tx, agent).await?;
    let character = Character::from_words(
        words.pace.as_deref(),
        words.reveal.as_deref(),
        &words.covers,
        words.slip_sentence,
        words.source.as_deref(),
        words.minds_unanswered_first,
    );
    bonds::read(tx, agent, person, character, now).await
}

/// Applies one observed event. Without a cap of its own it takes the one of the agent's fixed rules (#89).
pub async fn apply(tx: &Transaction<'_>, input: &BondEventInput) -> Result<ApplyResult, BondError> {
    if input.strength_cap.is_some() {
        return bonds::apply(tx, input).await;
    }
    let cap = character::strength_cap(tx).await?;
    let capped = BondEventInput {
        strength_cap: cap.as_deref().map(MoodStrength::parse),
        ..input.clone()
    };
    bonds::apply(tx, &capped).await
}

/// Sets the calling agent's own pace and display rule on `world.agents`.
/// Returns `false` if a `persona` read attempted to overwrite an existing `fixed_rule` (#89).
pub async fn set_display_rule(tx: &Transaction<'_>, rule: &DisplayRule) -> Result<bool, BondError> {
    if let Some(slip) = rule
        .slip_sentence
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let persona = character::read_persona(tx).await?;
        if !validate_slip_sentence(persona.as_deref().unwrap_or(""), slip) {
            return Err(BondError::InvalidSlipSentence);
        }
    }
    let pace = rule.pace.map(MoodPace::as_str);
    let covers: Vec<&str> = rule.covers.iter().map(|c| c.as_str()).collect();
    let slip = rule
        .slip_sentence
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (reveal, source) = (rule.reveal.as_str(), rule.source.as_str());
    Ok(character::set_display_rule(tx, pace, reveal, &covers, slip, source).await?)
}

/// Replaces the agent's display rule, its strength cap, whether an unanswered first message bothers it and whether its
/// moods start one word stronger with one reading of its persona and its own fixed rules.
pub async fn set_reading(
    tx: &Transaction<'_>,
    digest: &str,
    rule: &DisplayRule,
    strength_cap: Option<MoodStrength>,
    minds_unanswered_first: bool,
    moods_start_stronger: bool,
) -> Result<(), StoreError> {
    let covers: Vec<&str> = rule.covers.iter().map(|c| c.as_str()).collect();
    let reading = character::Reading {
        digest,
        pace: rule.pace.map(MoodPace::as_str),
        reveal: rule.reveal.as_str(),
        covers: &covers,
        slip_sentence: rule.slip_sentence.as_deref(),
        source: rule.source.as_str(),
        strength_cap: strength_cap.map(MoodStrength::as_str),
        minds_unanswered_first,
        moods_start_stronger,
    };
    character::set_reading(tx, &reading).await
}
