// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! How an agent's character shows a feeling: its pace, how much it reveals and how it covers, as its persona or the
//! person's fixed rules say (lina#179, lina#89). These are settings of the agent's identity on `world.agents`, not
//! feelings, and they hold with World off. The words come from a closed list that cognition reads.

use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

/// The stored words of an agent's display rule.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Character {
    pub pace: Option<String>,
    pub reveal: Option<String>,
    pub covers: Vec<String>,
    pub slip_sentence: Option<String>,
    pub source: Option<String>,
    /// Read from the persona: does it bother this agent when a message it sent first gets no answer?
    pub minds_unanswered_first: bool,
}

/// The character of `agent`. A fixed rule of the person on how much it shows goes before what its persona says.
pub async fn of(tx: &Transaction<'_>, agent: &AgentId) -> Result<Character, StoreError> {
    let row = tx
        .query_opt(
            "SELECT mood_pace, coalesce(feeling_rule_reveal, display_reveal), display_covers, display_slip_sentence,
                    CASE WHEN feeling_rule_reveal IS NULL THEN display_rule_source ELSE 'fixed_rule' END,
                    minds_unanswered_first
             FROM world.agents
             WHERE agent_id = $1 AND deleted_at IS NULL",
            &[&agent.as_str()],
        )
        .await?;
    Ok(row.map_or_else(Character::default, |row| Character {
        pace: row.get(0),
        reveal: row.get(1),
        covers: row.get::<_, Option<Vec<String>>>(2).unwrap_or_default(),
        slip_sentence: row.get(3),
        source: row.get(4),
        minds_unanswered_first: row.get(5),
    }))
}

/// How strong a mood of the calling agent may start, as its own fixed rules say.
pub async fn strength_cap(tx: &Transaction<'_>) -> Result<Option<String>, StoreError> {
    let sql =
        "SELECT mood_strength_cap FROM world.agents WHERE agent_id = public.lina_current_agent()";
    Ok(tx.query_opt(sql, &[]).await?.and_then(|row| row.get(0)))
}

/// The calling agent's persona while no display rule stands: neither its first reading nor a fixed rule (#89).
pub(crate) async fn unread_persona(tx: &Transaction<'_>) -> Result<Option<String>, StoreError> {
    let sql = "SELECT persona FROM world.agents
        WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL
            AND display_rule_source IS NULL AND btrim(persona) <> ''";
    Ok(tx.query_opt(sql, &[]).await?.map(|row| row.get(0)))
}

/// Reads the calling agent's own stored persona text for appraisal context (never another agent).
pub async fn read_persona(tx: &Transaction<'_>) -> Result<Option<String>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT persona FROM world.agents WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL",
            &[],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// What a display-rule reading starts from: the persona, the agent's own model and the last reading's digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingSource {
    pub persona: String,
    pub model: String,
    pub effort: String,
    pub last_digest: Option<String>,
}

pub async fn reading_source(tx: &Transaction<'_>) -> Result<Option<ReadingSource>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT persona, model, reasoning_effort, display_rule_digest FROM world.agents
             WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL
                 AND model IS NOT NULL AND btrim(persona) <> ''",
            &[],
        )
        .await?
        .map(|row| ReadingSource {
            persona: row.get(0),
            model: row.get(1),
            effort: row.get(2),
            last_digest: row.get(3),
        }))
}

/// Stores the calling agent's pace and display rule. `false` when a reading of the persona met a fixed rule (#89).
pub async fn set_display_rule(
    tx: &Transaction<'_>,
    pace: Option<&str>,
    reveal: &str,
    covers: &[&str],
    slip_sentence: Option<&str>,
    source: &str,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT world.bond_set_display_rule($1, $2, $3, $4, $5)",
            &[&pace, &reveal, &covers, &slip_sentence, &source],
        )
        .await?;
    Ok(row.get(0))
}

/// One reading of the persona and the agent's own fixed rules, in the stored words.
pub struct Reading<'a> {
    pub digest: &'a str,
    pub pace: Option<&'a str>,
    pub reveal: &'a str,
    pub covers: &'a [&'a str],
    pub slip_sentence: Option<&'a str>,
    pub source: &'a str,
    pub strength_cap: Option<&'a str>,
    pub minds_unanswered_first: bool,
    pub moods_start_stronger: bool,
}

/// Replaces everything a reading gives with `reading`.
pub async fn set_reading(tx: &Transaction<'_>, reading: &Reading<'_>) -> Result<(), StoreError> {
    tx.execute(
        "SELECT world.bond_set_reading($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        &[
            &reading.digest,
            &reading.pace,
            &reading.reveal,
            &reading.covers,
            &reading.slip_sentence,
            &reading.source,
            &reading.strength_cap,
            &reading.minds_unanswered_first,
            &reading.moods_start_stronger,
        ],
    )
    .await?;
    Ok(())
}

/// Sets how much of a feeling the calling agent shows, as the person's fixed rule `rule_id` says (#89). It holds until that
/// rule is changed, ended or forgotten. The persona's reading, which gives everything else, stays beside it.
pub async fn set_feeling_rule(
    tx: &Transaction<'_>,
    rule_id: Uuid,
    reveal: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "SELECT world.set_feeling_rule($1, $2)",
        &[&rule_id, &reveal],
    )
    .await?;
    Ok(())
}
