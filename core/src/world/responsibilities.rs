//! Standing per-area responsibility assignments (lina#1633).
//!
//! Keeps who handles new work by default separate from `world.agents.persona`, voice, tastes,
//! conversation history, tool grants, and existing goals. Works identically whether World
//! simulation is on or off.

use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use serde::{Deserialize, Serialize};
use tokio_postgres::Client;

use crate::events;
use crate::store::{AgentId, StoreError, Transaction};

pub const DEFAULT_SCOPE: &str = "default";

const PROMPT_HEADING: &str = "Current standing areas of responsibility:";

const LIST_AREAS: &str = "SELECT area, scope, label, keywords
    FROM world.responsibility_areas
    ORDER BY area, scope";

const LIST_ROWS: &str = "SELECT a.area, a.scope, a.label, a.keywords, r.agent_id, r.is_default
    FROM world.responsibility_areas AS a
    JOIN world.responsibilities AS r
      ON r.area = a.area AND r.scope = a.scope
    ORDER BY a.area, a.scope, r.is_default DESC, r.agent_id";

const LIST_ELIGIBLE_ROWS: &str = "SELECT a.area, a.scope, a.label, a.keywords,
        r.agent_id, r.is_default, (el.id IS NOT NULL) AS eligible
    FROM world.responsibility_areas AS a
    LEFT JOIN world.responsibilities AS r
      ON r.area = a.area AND r.scope = a.scope
    LEFT JOIN world.agent_list AS el
      ON el.id = r.agent_id AND el.model IS NOT NULL
    ORDER BY a.area, a.scope, r.is_default DESC, r.agent_id";

const ACTIVE_LEAD: &str = "SELECT el.id
    FROM world.person AS p
    JOIN world.agent_list AS el ON el.id = p.lina_agent AND el.model IS NOT NULL
    LIMIT 1";

const SERVED_AGENTS: &str =
    "SELECT id, name FROM world.agent_list WHERE model IS NOT NULL ORDER BY id";

const AGENT_ELIGIBLE: &str =
    "SELECT EXISTS (SELECT FROM world.agent_list WHERE id = $1 AND model IS NOT NULL)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServedAgent {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Responsibility {
    pub area: String,
    pub scope: String,
    pub label: String,
    pub keywords: Vec<String>,
    pub agent_id: String,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AreaView {
    pub area: String,
    pub scope: String,
    pub label: String,
    pub keywords: Vec<String>,
    pub default_agent: Option<String>,
    pub agents: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedBy {
    AreaDefault,
    ActiveLead,
    Unassigned,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub agent_id: Option<String>,
    pub area: Option<String>,
    pub scope: Option<String>,
    pub by: ResolvedBy,
}

#[derive(Clone, Debug)]
pub struct SetRequest<'a> {
    pub area: &'a str,
    pub scope: Option<&'a str>,
    pub label: Option<&'a str>,
    pub keywords: Option<&'a [String]>,
    pub agent_id: &'a str,
    /// `Some(true)` promotes this agent and demotes any previous default for `(area, scope)`.
    /// `Some(false)` adds coverage without displacing an existing default.
    /// `None` sets default only if `(area, scope)` has no default yet.
    pub make_default: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerIntent {
    OneOff,
    Unclear,
    SetStandingDefault { area: String, scope: String },
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("the area must not be empty")]
    EmptyArea,
    #[error("the scope must not be empty")]
    EmptyScope,
    #[error("the agent must not be empty")]
    EmptyAgent,
    #[error("no served agent has the id {0}")]
    UnknownAgent(String),
}

impl Fault {
    pub fn field(&self) -> &'static str {
        match self {
            Fault::EmptyArea => "area",
            Fault::EmptyScope => "scope",
            Fault::EmptyAgent | Fault::UnknownAgent(_) => "agent",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetError {
    #[error(transparent)]
    Fault(#[from] Fault),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
}

pub fn normalize_area(raw: &str) -> Result<String, Fault> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(Fault::EmptyArea);
    }
    Ok(trimmed.to_lowercase())
}

pub fn normalize_scope(raw: Option<&str>) -> Result<String, Fault> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SCOPE.to_owned());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(Fault::EmptyScope);
    }
    Ok(trimmed.to_lowercase())
}

fn normalize_label(raw: Option<&str>, area_key: &str) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .unwrap_or(area_key)
        .to_owned()
}

pub fn normalize_keywords(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw {
        let k = item.trim().to_lowercase();
        if !k.is_empty() && !k.chars().any(char::is_control) && seen.insert(k.clone()) {
            out.push(k);
        }
    }
    out.sort();
    out
}

struct PreparedSet {
    area: String,
    scope: String,
    label: String,
    label_given: bool,
    keywords: Option<Vec<String>>,
    agent: String,
    make_default: Option<bool>,
}

fn prepare_set(req: &SetRequest<'_>) -> Result<PreparedSet, Fault> {
    let area = normalize_area(req.area)?;
    let scope = normalize_scope(req.scope)?;
    let agent = req.agent_id.trim();
    if agent.is_empty() {
        return Err(Fault::EmptyAgent);
    }
    let label = normalize_label(req.label, &area);
    let keywords = req.keywords.map(normalize_keywords);
    Ok(PreparedSet {
        area,
        scope,
        label,
        label_given: req.label.is_some(),
        keywords,
        agent: agent.to_owned(),
        make_default: req.make_default,
    })
}

/// Applies the row updates for [`assign`] inside an owner transaction whose caller already holds
/// `events::LOCK`, so intake admission can keep the reassignment gated by `lock_request_key`.
pub(crate) async fn assign_rows(
    tx: &tokio_postgres::Transaction<'_>,
    req: &SetRequest<'_>,
) -> Result<(String, String, String), SetError> {
    let prepared = prepare_set(req)?;
    apply_set_rows(tx, &prepared).await?;
    Ok((prepared.area, prepared.scope, prepared.agent))
}

async fn apply_set_rows(
    tx: &tokio_postgres::Transaction<'_>,
    prepared: &PreparedSet,
) -> Result<(), SetError> {
    if !tx
        .query_one(AGENT_ELIGIBLE, &[&prepared.agent])
        .await?
        .get::<_, bool>(0)
    {
        return Err(Fault::UnknownAgent(prepared.agent.clone()).into());
    }
    tx.execute(
        "INSERT INTO world.responsibility_areas (area, scope, label, keywords, updated_at)
         VALUES ($1, $2, $3, coalesce($4, '{}'::text[]), now())
         ON CONFLICT (area, scope) DO UPDATE
           SET label = CASE WHEN $5 THEN EXCLUDED.label ELSE world.responsibility_areas.label END,
               keywords = CASE WHEN $4 IS NOT NULL THEN EXCLUDED.keywords ELSE world.responsibility_areas.keywords END,
               updated_at = now()",
        &[
            &prepared.area,
            &prepared.scope,
            &prepared.label,
            &prepared.keywords,
            &prepared.label_given,
        ],
    )
    .await?;

    let make_default = match prepared.make_default {
        Some(flag) => flag,
        None => !tx
            .query_one(
                "SELECT EXISTS (
                     SELECT FROM world.responsibilities
                     WHERE area = $1 AND scope = $2 AND is_default
                 )",
                &[&prepared.area, &prepared.scope],
            )
            .await?
            .get::<_, bool>(0),
    };
    if make_default {
        tx.execute(
            "UPDATE world.responsibilities
             SET is_default = false, updated_at = now()
             WHERE area = $1 AND scope = $2 AND is_default AND agent_id <> $3",
            &[&prepared.area, &prepared.scope, &prepared.agent],
        )
        .await?;
        tx.execute(
            "INSERT INTO world.responsibilities (area, scope, agent_id, is_default, assigned_at, updated_at)
             VALUES ($1, $2, $3, true, now(), now())
             ON CONFLICT (area, scope, agent_id) DO UPDATE
               SET is_default = true, updated_at = now()",
            &[&prepared.area, &prepared.scope, &prepared.agent],
        )
        .await?;
    } else {
        tx.execute(
            "INSERT INTO world.responsibilities (area, scope, agent_id, is_default, assigned_at, updated_at)
             VALUES ($1, $2, $3, false, now(), now())
             ON CONFLICT (area, scope, agent_id) DO NOTHING",
            &[&prepared.area, &prepared.scope, &prepared.agent],
        )
        .await?;
    }
    Ok(())
}

/// Assigns an agent to cover `(area, scope)` using owner credentials.
///
/// Setting `make_default = true` atomically demotes any previous default for that `(area, scope)`
/// inside the same transaction. Setting `make_default = false` adds coverage without displacing
/// the existing default. Never touches `persona`, `specialty`, `mcp_servers`, memory, or goals.
pub async fn assign(client: &mut Client, req: &SetRequest<'_>) -> Result<AreaView, SetError> {
    let prepared = prepare_set(req)?;
    let tx = client.transaction().await?;
    tx.execute(events::LOCK, &[]).await?;
    apply_set_rows(&tx, &prepared).await?;
    tx.execute(
        "INSERT INTO public.events (source, kind, id) VALUES ('agents', 'responsibilities', $1)",
        &[&prepared.agent],
    )
    .await?;
    let view = read_area(&tx, &prepared.area, &prepared.scope).await?;
    tx.commit().await?;
    Ok(view)
}

/// Removes one agent's assignment for `(area, scope)` using owner credentials.
pub async fn remove(
    client: &mut Client,
    area: &str,
    scope: Option<&str>,
    agent_id: &str,
) -> Result<bool, SetError> {
    let area = normalize_area(area)?;
    let scope = normalize_scope(scope)?;
    let agent = agent_id.trim();
    if agent.is_empty() {
        return Err(Fault::EmptyAgent.into());
    }
    let tx = client.transaction().await?;
    tx.execute(events::LOCK, &[]).await?;
    let deleted = tx
        .execute(
            "DELETE FROM world.responsibilities WHERE area = $1 AND scope = $2 AND agent_id = $3",
            &[&area, &scope, &agent],
        )
        .await?
        > 0;
    if deleted {
        tx.execute(
            "INSERT INTO public.events (source, kind, id) VALUES ('agents', 'responsibilities', $1)",
            &[&agent],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(deleted)
}

async fn read_area(
    tx: &tokio_postgres::Transaction<'_>,
    area: &str,
    scope: &str,
) -> Result<AreaView, tokio_postgres::Error> {
    let meta = tx
        .query_one(
            "SELECT area, scope, label, keywords
             FROM world.responsibility_areas WHERE area = $1 AND scope = $2",
            &[&area, &scope],
        )
        .await?;
    let members = tx
        .query(
            "SELECT agent_id, is_default
             FROM world.responsibilities
             WHERE area = $1 AND scope = $2
             ORDER BY is_default DESC, agent_id",
            &[&area, &scope],
        )
        .await?;
    let mut default_agent = None;
    let mut agents = Vec::with_capacity(members.len());
    for row in members {
        let id: String = row.get(0);
        let is_default: bool = row.get(1);
        if is_default {
            default_agent = Some(id.clone());
        }
        agents.push(id);
    }
    Ok(AreaView {
        area: meta.get(0),
        scope: meta.get(1),
        label: meta.get(2),
        keywords: meta.get(3),
        default_agent,
        agents,
    })
}

pub async fn list(tx: &Transaction<'_>) -> Result<Vec<Responsibility>, StoreError> {
    Ok(tx
        .query(LIST_ROWS, &[])
        .await?
        .into_iter()
        .map(|row| Responsibility {
            area: row.get(0),
            scope: row.get(1),
            label: row.get(2),
            keywords: row.get(3),
            agent_id: row.get(4),
            is_default: row.get(5),
        })
        .collect())
}

pub async fn list_areas(tx: &Transaction<'_>) -> Result<Vec<AreaView>, StoreError> {
    let mut by_key: BTreeMap<(String, String), AreaView> = BTreeMap::new();
    for row in tx.query(LIST_AREAS, &[]).await? {
        let area: String = row.get(0);
        let scope: String = row.get(1);
        by_key.insert(
            (area.clone(), scope.clone()),
            AreaView {
                area,
                scope,
                label: row.get(2),
                keywords: row.get(3),
                default_agent: None,
                agents: Vec::new(),
            },
        );
    }
    for row in tx.query(LIST_ROWS, &[]).await? {
        let area: String = row.get(0);
        let scope: String = row.get(1);
        let agent_id: String = row.get(4);
        let is_default: bool = row.get(5);
        if let Some(entry) = by_key.get_mut(&(area, scope)) {
            if is_default {
                entry.default_agent = Some(agent_id.clone());
            }
            entry.agents.push(agent_id);
        }
    }
    Ok(by_key.into_values().collect())
}

/// Stable hash of the current area assignments for settings ETags.
pub fn areas_hash(areas: &[AreaView]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for area in areas {
        area.area.hash(&mut hasher);
        area.scope.hash(&mut hasher);
        area.label.hash(&mut hasher);
        area.keywords.hash(&mut hasher);
        area.default_agent.hash(&mut hasher);
        area.agents.hash(&mut hasher);
    }
    hasher.finish()
}

struct EligibleArea {
    area: String,
    scope: String,
    label: String,
    keywords: Vec<String>,
    default_agent: Option<String>,
}

async fn load_eligible_areas(
    tx: &Transaction<'_>,
    scope: &str,
) -> Result<Vec<EligibleArea>, StoreError> {
    let mut by_area: BTreeMap<String, EligibleArea> = BTreeMap::new();
    for row in tx.query(LIST_ELIGIBLE_ROWS, &[]).await? {
        let row_scope: String = row.get(1);
        if row_scope != scope {
            continue;
        }
        let area: String = row.get(0);
        let entry = by_area.entry(area.clone()).or_insert_with(|| EligibleArea {
            area,
            scope: row_scope,
            label: row.get(2),
            keywords: row.get(3),
            default_agent: None,
        });
        let agent_id: Option<String> = row.get(4);
        let is_default: Option<bool> = row.get(5);
        let eligible: bool = row.get(6);
        if is_default == Some(true)
            && eligible
            && let Some(id) = agent_id
        {
            entry.default_agent = Some(id);
        }
    }
    Ok(by_area.into_values().collect())
}

pub async fn active_lead(tx: &Transaction<'_>) -> Result<Option<String>, StoreError> {
    Ok(tx.query_opt(ACTIVE_LEAD, &[]).await?.map(|r| r.get(0)))
}

pub async fn served_agents(tx: &Transaction<'_>) -> Result<Vec<ServedAgent>, StoreError> {
    Ok(tx
        .query(SERVED_AGENTS, &[])
        .await?
        .into_iter()
        .map(|row| ServedAgent {
            id: row.get(0),
            name: row.get(1),
        })
        .collect())
}

/// The served agent `text` opens by calling, by id or display name: "Beta, ...", "@beta ..." or "베타야 ...". The
/// longest name called wins. A name two agents share, or one the sentence only mentions, calls nobody.
pub fn named_agent<'a>(text: &str, served: &'a [ServedAgent]) -> Option<&'a str> {
    let lower = text.trim_start().to_lowercase();
    let (at, said) = match lower.strip_prefix('@') {
        Some(rest) => (true, rest),
        None => (false, lower.as_str()),
    };
    let called = |name: &str| {
        let name = name.trim().to_lowercase();
        let rest = said
            .strip_prefix(name.as_str())
            .filter(|_| !name.is_empty())?;
        let (vocative, rest) = match rest.strip_prefix(['야', '아', '님']) {
            Some(after) => (true, after),
            None => (at, rest),
        };
        let stop = rest.trim_start_matches([',', '.', ':', '!', '?', '，', '、']);
        let calls = stop.is_empty()
            || stop.starts_with(char::is_whitespace) && (vocative || stop.len() < rest.len());
        calls.then_some(name.len())
    };
    let mut found: Vec<(usize, &str)> = served
        .iter()
        .filter_map(|a| Some((called(&a.id).max(called(&a.name))?, a.id.as_str())))
        .collect();
    found.sort_unstable_by(|a, b| b.cmp(a));
    match found[..] {
        [(first, _), (second, _), ..] if first == second => None,
        [(_, agent), ..] => Some(agent),
        [] => None,
    }
}

/// Resolves who should handle an unaddressed statement using ONLY `world.responsibility_areas`,
/// `world.responsibilities`, `world.agent_list`, and `world.person.lina_agent`.
///
/// Past titles in `persona` or `memory.summaries` are never consulted.
pub async fn resolve_for_text(
    tx: &Transaction<'_>,
    text: &str,
    scope: Option<&str>,
) -> Result<Resolution, StoreError> {
    let scope = scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_else(|| DEFAULT_SCOPE.to_owned());
    let areas = load_eligible_areas(tx, &scope).await?;
    let candidates: Vec<MatchArea<'_>> = areas
        .iter()
        .map(|a| MatchArea {
            area: &a.area,
            scope: &a.scope,
            label: &a.label,
            keywords: &a.keywords,
        })
        .collect();
    if let Some((matched_area, _)) = match_unique_area(text, &candidates)
        && let Some(found) = areas.iter().find(|a| a.area == matched_area)
    {
        if let Some(agent_id) = found.default_agent.clone() {
            return Ok(Resolution {
                agent_id: Some(agent_id),
                area: Some(found.area.clone()),
                scope: Some(found.scope.clone()),
                by: ResolvedBy::AreaDefault,
            });
        }
        return Ok(lead_resolution(
            active_lead(tx).await?,
            Some(found.area.clone()),
            Some(scope),
        ));
    }
    Ok(lead_resolution(active_lead(tx).await?, None, Some(scope)))
}

/// Returns the matching area's eligible default agent if one uniquely matches `text`.
/// Leaves unmatched or ambiguous statements as `None` so callers can keep their existing fallback.
pub async fn resolve_area_default(
    tx: &Transaction<'_>,
    text: &str,
    scope: Option<&str>,
) -> Result<Option<(String, String)>, StoreError> {
    let res = resolve_for_text(tx, text, scope).await?;
    if res.by == ResolvedBy::AreaDefault
        && let (Some(agent_id), Some(area)) = (res.agent_id, res.area)
    {
        return Ok(Some((agent_id, area)));
    }
    Ok(None)
}

fn lead_resolution(
    lead: Option<String>,
    area: Option<String>,
    scope: Option<String>,
) -> Resolution {
    match lead {
        Some(agent_id) => Resolution {
            agent_id: Some(agent_id),
            area,
            scope,
            by: ResolvedBy::ActiveLead,
        },
        None => Resolution {
            agent_id: None,
            area,
            scope,
            by: ResolvedBy::Unassigned,
        },
    }
}

/// Renders the authoritative current-responsibility block appended to an agent's system prompt
/// when any responsibility area exists. Returns `None` when no areas are configured so existing
/// prompts stay byte-for-byte unchanged.
pub async fn prompt_note(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Option<String>, StoreError> {
    let areas = list_areas(tx).await?;
    Ok(render_prompt_note(&areas, agent.as_str()))
}

pub fn render_prompt_note(areas: &[AreaView], agent: &str) -> Option<String> {
    if areas.is_empty() {
        return None;
    }
    let mut own = Vec::new();
    let mut others = Vec::new();
    for area in areas {
        let scope_suffix = if area.scope == DEFAULT_SCOPE {
            String::new()
        } else {
            format!(" [scope: {}]", area.scope)
        };
        if area.default_agent.as_deref() == Some(agent) {
            own.push(format!("{}{scope_suffix} (default)", area.label));
        } else if area.agents.iter().any(|id| id == agent) {
            own.push(format!("{}{scope_suffix} (backup)", area.label));
        }
        if let Some(default_id) = area.default_agent.as_deref()
            && default_id != agent
        {
            others.push(format!("{}{scope_suffix}: {default_id}", area.label));
        }
    }
    let yours = if own.is_empty() {
        "none".to_owned()
    } else {
        own.join(", ")
    };
    let mut out = format!(
        "{PROMPT_HEADING}\n\
         Your current areas: {yours}."
    );
    if !others.is_empty() {
        out.push_str(&format!(
            "\nCurrent defaults held by others: {}.",
            others.join("; ")
        ));
    }
    out.push_str(
        "\nThese current assignments supersede any past job title in your persona or summaries. \
         Changing an area grants no extra tools, private memory, or source access.",
    );
    Some(out)
}

pub fn apply_note(base: String, note: Option<&str>) -> String {
    match note {
        Some(note) if !note.is_empty() => format!("{base}\n\n{note}"),
        _ => base,
    }
}

/// Checks whether a stored system prompt already carries the exact current responsibility note
/// (or neither has one).
pub fn prompt_matches(stored: &str, note: Option<&str>) -> bool {
    let existing = stored.find(PROMPT_HEADING).map(|at| {
        let rest = &stored[at..];
        let end = rest.find("\n\n").unwrap_or(rest.len());
        rest[..end].trim_end()
    });
    match (existing, note) {
        (None, None) => true,
        (Some(have), Some(want)) => have == want.trim_end(),
        _ => false,
    }
}

/// Classifies whether an owner message is a one-off request, an unclear/misdirected standing
/// instruction, or an unambiguous standing reassignment explicitly targeting `addressed_agent`
/// for one configured area.
pub fn classify_standing_request(
    text: &str,
    areas: &[AreaView],
    addressed_agent: &str,
    known_agents: &[ServedAgent],
) -> OwnerIntent {
    let lower = text.trim().to_lowercase();
    if lower.is_empty() {
        return OwnerIntent::OneOff;
    }
    if !has_future_marker(&lower) {
        return OwnerIntent::OneOff;
    }
    if is_unclear_or_negated(&lower)
        || !has_assignment_verb(&lower)
        || !targets_addressed_agent(&lower, addressed_agent, known_agents)
    {
        return OwnerIntent::Unclear;
    }
    let Some(scoped) = pick_scope(&lower, areas) else {
        return OwnerIntent::Unclear;
    };
    let candidates: Vec<MatchArea<'_>> = areas
        .iter()
        .filter(|a| a.scope == scoped)
        .map(|a| MatchArea {
            area: &a.area,
            scope: &a.scope,
            label: &a.label,
            keywords: &a.keywords,
        })
        .collect();
    if candidates.is_empty() {
        return OwnerIntent::Unclear;
    }
    match match_unique_area(&lower, &candidates) {
        Some((area, scope)) => OwnerIntent::SetStandingDefault { area, scope },
        None => OwnerIntent::Unclear,
    }
}

fn has_assignment_verb(lower: &str) -> bool {
    const ASCII_VERBS: &[&str] = &[
        "handle",
        "handles",
        "handling",
        "take over",
        "take on",
        "take future",
        "takes over",
        "takes on",
        "own future",
        "be responsible for",
        "is responsible for",
        "are responsible for",
        "in charge of",
        "assigned to",
        "assign",
    ];
    const NON_ASCII_VERBS: &[&str] = &["담당", "맡아", "맡기", "책임져", "책임지"];
    ASCII_VERBS
        .iter()
        .any(|verb| find_term_span(lower, verb).is_some())
        || NON_ASCII_VERBS.iter().any(|verb| lower.contains(verb))
}

fn targets_addressed_agent(
    lower: &str,
    addressed_agent: &str,
    known_agents: &[ServedAgent],
) -> bool {
    let addressed_id = addressed_agent.trim().to_lowercase();
    let addressed_name = known_agents
        .iter()
        .find(|a| a.id.trim().eq_ignore_ascii_case(addressed_agent.trim()))
        .map(|a| a.name.trim().to_lowercase())
        .filter(|n| !n.is_empty());

    // Refuse if any other served agent's id or display name is named in the message.
    for other in known_agents {
        let other_id = other.id.trim().to_lowercase();
        if other_id == addressed_id {
            continue;
        }
        if !other_id.is_empty() && find_term_span(lower, &other_id).is_some() {
            return false;
        }
        let other_name = other.name.trim().to_lowercase();
        if !other_name.is_empty()
            && other_name != addressed_id
            && addressed_name.as_deref() != Some(other_name.as_str())
            && find_term_span(lower, &other_name).is_some()
        {
            return false;
        }
    }

    let is_self_subject = |word: &str| {
        let cleaned = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-');
        cleaned == addressed_id
            || addressed_name.as_deref() == Some(cleaned)
            || matches!(cleaned, "you" | "you're" | "youre" | "please" | "always")
    };

    // Third-person English subjects ("Alice handles ...", "Alice takes over ...") must match this agent.
    for verb in ["handles", "takes over", "takes on", "is responsible for"] {
        if let Some((start, _)) = find_term_span(lower, verb) {
            let before = lower[..start].trim_end();
            let Some(subject) = before.split_whitespace().last() else {
                return false;
            };
            if !is_self_subject(subject) {
                return false;
            }
        }
    }

    // "assign ... to <target>" and "assigned to <target>" must name this agent or "you".
    if let Some((start, end)) = find_term_span(lower, "assigned to").or_else(|| {
        find_term_span(lower, "assign").and_then(|(s, _)| {
            let after = &lower[s..];
            find_term_span(after, "to").map(|(ts, te)| (s + ts, s + te))
        })
    }) && start < end
    {
        let Some(target) = lower[end..].split_whitespace().next() else {
            return false;
        };
        if !is_self_subject(target) {
            return false;
        }
    }

    true
}

fn has_future_marker(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "from now on",
        "going forward",
        "for future",
        "handle future",
        "take future",
        "all future",
        "future statements",
        "take over",
        "own future",
        "앞으로",
        "이제부터",
        "향후",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

fn is_unclear_or_negated(lower: &str) -> bool {
    if lower.contains('?') || lower.contains('？') {
        return true;
    }
    const UNCLEAR: &[&str] = &[
        "maybe",
        "perhaps",
        "might",
        "possibly",
        "not sure",
        "probably",
        "sometime",
        "later",
        "just this",
        "only this",
        "this one",
        "one statement",
        "once",
        "don't",
        "don’t",
        "do not",
        "never",
        "without changing",
        "leave the default",
        "keep the default",
        "what if",
        "do you think",
        "should ",
        "could ",
        "would ",
        "can we",
        "someone else",
        "another agent",
        "who should",
        "혹시",
        "아마",
        "나중에",
        "글쎄",
        "할까",
        "어떨까",
        "이번만",
        "이번 것만",
        "이번 건만",
        "하나만",
        "한 번만",
        "바꾸지",
        "하지 마",
        "말고",
        "아니라",
        "제외",
    ];
    UNCLEAR.iter().any(|w| lower.contains(w))
}

fn pick_scope(lower: &str, areas: &[AreaView]) -> Option<String> {
    let mut mentioned = Vec::new();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != ':')
        .filter(|t| !t.is_empty())
        .collect();
    const FILLER: &[&str] = &[
        "in", "the", "of", "to", "for", "on", "a", "an", "and", "or", "is", "from",
    ];
    fn clean(raw: &str) -> &str {
        raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
    }
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some(after) = tok.strip_prefix("scope:") {
            let name = clean(after);
            if !name.is_empty() && !mentioned.contains(&name.to_owned()) {
                mentioned.push(name.to_owned());
            }
            continue;
        }
        if *tok != "scope" {
            continue;
        }
        if let Some(next) = tokens.get(idx + 1) {
            let name = clean(next);
            if !name.is_empty() && !FILLER.contains(&name) && !mentioned.contains(&name.to_owned())
            {
                mentioned.push(name.to_owned());
                continue;
            }
        }
        if idx > 0 {
            let prev = clean(tokens[idx - 1]);
            if !prev.is_empty() && !FILLER.contains(&prev) && !mentioned.contains(&prev.to_owned())
            {
                mentioned.push(prev.to_owned());
            }
        }
    }
    match mentioned.as_slice() {
        [] => Some(DEFAULT_SCOPE.to_owned()),
        [only] => areas.iter().any(|a| a.scope == *only).then(|| only.clone()),
        _ => None,
    }
}

struct MatchArea<'a> {
    area: &'a str,
    scope: &'a str,
    label: &'a str,
    keywords: &'a [String],
}

fn match_unique_area(text: &str, areas: &[MatchArea<'_>]) -> Option<(String, String)> {
    let lower = text.to_lowercase();
    let mut hits: Vec<(&MatchArea<'_>, usize, usize)> = Vec::new();
    for area in areas {
        let label_lower = area.label.to_lowercase();
        for term in [area.area, label_lower.as_str()]
            .into_iter()
            .chain(area.keywords.iter().map(String::as_str))
        {
            for (start, end) in find_term_spans(&lower, term) {
                hits.push((area, start, end));
            }
        }
    }
    if hits.is_empty() {
        return None;
    }
    // Discard any occurrence wholly contained inside a strictly longer hit from another area,
    // preserving separate occurrences of the same shorter term elsewhere in the text.
    let mut unique: Option<(&str, &str)> = None;
    for &(area, start, end) in &hits {
        let contained = hits.iter().any(|&(other, ostart, oend)| {
            other.area != area.area
                && ostart <= start
                && end <= oend
                && (oend - ostart) > (end - start)
        });
        if contained {
            continue;
        }
        let key = (area.area, area.scope);
        match unique {
            None => unique = Some(key),
            Some(existing) if existing == key => {}
            Some(_) => return None,
        }
    }
    unique.map(|(area, scope)| (area.to_owned(), scope.to_owned()))
}

fn next_char_offset(text: &str, start: usize) -> usize {
    text[start..]
        .chars()
        .next()
        .map_or(text.len(), |ch| start + ch.len_utf8())
}

fn find_term_span(text: &str, raw_term: &str) -> Option<(usize, usize)> {
    find_term_spans(text, raw_term).into_iter().next()
}

fn find_term_spans(text: &str, raw_term: &str) -> Vec<(usize, usize)> {
    let term = raw_term.trim().to_lowercase();
    if term.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    if !term.is_ascii() {
        let mut offset = 0;
        while let Some(rel) = text[offset..].find(&term) {
            let start = offset + rel;
            spans.push((start, start + term.len()));
            offset = next_char_offset(text, start);
        }
        return spans;
    }
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(rel) = text[offset..].find(&term) {
        let start = offset + rel;
        let mut end = start + term.len();
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        if before_ok {
            if term.len() >= 4 && !term.ends_with('s') && end < bytes.len() && bytes[end] == b's' {
                end += 1;
            }
            let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if after_ok {
                spans.push((start, end));
            }
        }
        offset = next_char_offset(text, start);
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(
        key: &str,
        label: &str,
        keywords: &[&str],
        default: Option<&str>,
        agents: &[&str],
    ) -> AreaView {
        AreaView {
            area: key.to_owned(),
            scope: DEFAULT_SCOPE.to_owned(),
            label: label.to_owned(),
            keywords: keywords.iter().map(|s| (*s).to_owned()).collect(),
            default_agent: default.map(str::to_owned),
            agents: agents.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn matches_plural_terms_and_respects_word_boundaries() {
        let accounts = area(
            "accounts",
            "Accounts",
            &["statement", "tax"],
            Some("muse"),
            &["muse"],
        );
        let c = [MatchArea {
            area: &accounts.area,
            scope: &accounts.scope,
            label: &accounts.label,
            keywords: &accounts.keywords,
        }];
        assert_eq!(
            match_unique_area("Check October statements please", &c),
            Some(("accounts".into(), "default".into()))
        );
        assert_eq!(match_unique_area("Fix the syntax error", &c), None);
    }

    #[test]
    fn standing_request_parser_distinguishes_one_off_unclear_and_explicit() {
        let areas = vec![
            area(
                "accounts",
                "Accounts",
                &["statement", "invoice"],
                Some("muse"),
                &["muse"],
            ),
            area(
                "scheduling",
                "Scheduling",
                &["calendar"],
                Some("muse"),
                &["muse"],
            ),
        ];
        let agents = vec![
            ServedAgent {
                id: "muse".into(),
                name: "뮤즈".into(),
            },
            ServedAgent {
                id: "beta".into(),
                name: "Beta".into(),
            },
        ];
        let parse = |text: &str| classify_standing_request(text, &areas, "beta", &agents);
        assert_eq!(
            parse("Check just this one statement for October."),
            OwnerIntent::OneOff
        );
        assert_eq!(
            parse("Handle future statements from now on."),
            OwnerIntent::SetStandingDefault {
                area: "accounts".into(),
                scope: "default".into(),
            }
        );
        assert_eq!(
            parse("From now on, Beta handles accounts."),
            OwnerIntent::SetStandingDefault {
                area: "accounts".into(),
                scope: "default".into(),
            }
        );
        assert_eq!(
            parse("From now on, you handle accounts."),
            OwnerIntent::SetStandingDefault {
                area: "accounts".into(),
                scope: "default".into(),
            }
        );
        assert_eq!(
            parse("앞으로 statements 담당해줘"),
            OwnerIntent::SetStandingDefault {
                area: "accounts".into(),
                scope: "default".into(),
            }
        );
        assert_eq!(
            parse("From now on, Muse handles accounts."),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("From now on, Alice handles accounts."),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("Use larger text for future statements."),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("앞으로 뮤즈가 statements 담당해줘"),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("앞으로 statements는 큰 글씨로 보여줘"),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("앞으로 명세서 말고 accounts 담당해줘"),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("Maybe handle future statements?"),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("From now on, handle accounts and scheduling."),
            OwnerIntent::Unclear
        );
        assert_eq!(
            parse("Handle future stuff from now on."),
            OwnerIntent::Unclear
        );
        let scoped_areas = vec![
            area(
                "accounts",
                "Accounts",
                &["statement"],
                Some("muse"),
                &["muse"],
            ),
            AreaView {
                area: "accounts".into(),
                scope: "work".into(),
                label: "Work Accounts".into(),
                keywords: vec!["statement".into()],
                default_agent: Some("muse".into()),
                agents: vec!["muse".into()],
            },
            AreaView {
                area: "accounts".into(),
                scope: "home".into(),
                label: "Home Accounts".into(),
                keywords: vec!["statement".into()],
                default_agent: Some("muse".into()),
                agents: vec!["muse".into()],
            },
        ];
        assert_eq!(
            classify_standing_request(
                "From now on, handle accounts in scope work.",
                &scoped_areas,
                "beta",
                &agents,
            ),
            OwnerIntent::SetStandingDefault {
                area: "accounts".into(),
                scope: "work".into(),
            }
        );
        assert_eq!(
            classify_standing_request(
                "From now on, handle accounts in scope work and scope home.",
                &scoped_areas,
                "beta",
                &agents,
            ),
            OwnerIntent::Unclear
        );
        assert_eq!(
            classify_standing_request(
                "From now on, handle accounts in scope unknown.",
                &scoped_areas,
                "beta",
                &agents,
            ),
            OwnerIntent::Unclear
        );
    }

    #[test]
    fn only_a_message_that_opens_by_calling_one_agent_names_it() {
        let served = [
            ("muse", "뮤즈"),
            ("beta", "Beta"),
            ("b2", "Beta Two"),
            ("twin", "Muse"),
        ]
        .map(|(id, name)| ServedAgent {
            id: id.into(),
            name: name.into(),
        });
        for (text, named) in [
            ("Beta, what is next?", Some("beta")),
            ("@beta what is next?", Some("beta")),
            ("beta two: what is next?", Some("b2")),
            ("@beta two what is next?", Some("b2")),
            ("뮤즈야 오늘 일정 알려줘", Some("muse")),
            ("Beta", Some("beta")),
            ("Beta testing starts today", None),
            ("beta.example.com is down", None),
            ("Ask Beta, please", None),
            ("Muse, sing", None),
        ] {
            assert_eq!(named_agent(text, &served), named, "{text}");
        }
    }

    #[test]
    fn prompt_note_is_none_without_areas_and_detects_staleness() {
        assert_eq!(render_prompt_note(&[], "muse"), None);
        assert!(prompt_matches("You are Muse.", None));
        let areas = vec![area(
            "accounts",
            "Accounts",
            &["statement"],
            Some("muse"),
            &["muse", "beta"],
        )];
        let muse_note = render_prompt_note(&areas, "muse").unwrap();
        let beta_note = render_prompt_note(&areas, "beta").unwrap();
        assert!(muse_note.contains("Your current areas: Accounts (default)."));
        assert!(beta_note.contains("Your current areas: Accounts (backup)."));
        assert!(beta_note.contains("Current defaults held by others: Accounts: muse."));
        let rendered = apply_note("You are Muse.".into(), Some(&muse_note));
        assert!(prompt_matches(&rendered, Some(&muse_note)));
        let with_tastes = format!("{rendered}\n\nAdopted tastes:\n- loves vinyl");
        assert!(prompt_matches(&with_tastes, Some(&muse_note)));
        assert!(!prompt_matches(&with_tastes, Some(&beta_note)));
        assert!(!prompt_matches(&rendered, Some(&beta_note)));
        assert!(!prompt_matches(&rendered, None));
    }

    #[test]
    fn longer_phrase_wins_when_containing_shorter_term_and_disjoint_areas_stay_ambiguous() {
        let areas = [
            area(
                "general",
                "General",
                &["statement"],
                Some("lead"),
                &["lead"],
            ),
            area(
                "accounts",
                "Accounts",
                &["bank statement"],
                Some("muse"),
                &["muse"],
            ),
        ];
        let c: Vec<MatchArea<'_>> = areas
            .iter()
            .map(|a| MatchArea {
                area: &a.area,
                scope: &a.scope,
                label: &a.label,
                keywords: &a.keywords,
            })
            .collect();
        assert_eq!(
            match_unique_area("Check last month's bank statement", &c),
            Some(("accounts".into(), "default".into()))
        );
        let calendar_areas = [
            area(
                "scheduling",
                "Scheduling",
                &["calendar"],
                Some("muse"),
                &["muse"],
            ),
            area(
                "office",
                "Office",
                &["work calendar"],
                Some("beta"),
                &["beta"],
            ),
        ];
        let cc: Vec<MatchArea<'_>> = calendar_areas
            .iter()
            .map(|a| MatchArea {
                area: &a.area,
                scope: &a.scope,
                label: &a.label,
                keywords: &a.keywords,
            })
            .collect();
        assert_eq!(
            match_unique_area("Update my work calendar.", &cc),
            Some(("office".into(), "default".into()))
        );
        assert_eq!(
            match_unique_area("Update my work calendar and personal calendar.", &cc),
            None
        );
        assert_eq!(
            match_unique_area("Update my personal calendar and work calendar.", &cc),
            None
        );
        assert_eq!(
            match_unique_area("Check my calendar and another calendar.", &cc),
            Some(("scheduling".into(), "default".into()))
        );
        let agents = [
            ServedAgent {
                id: "muse".into(),
                name: "Muse".into(),
            },
            ServedAgent {
                id: "beta".into(),
                name: "Beta".into(),
            },
        ];
        assert_eq!(
            classify_standing_request(
                "From now on, handle my work calendar and personal calendar.",
                &calendar_areas,
                "beta",
                &agents,
            ),
            OwnerIntent::Unclear
        );
    }
}
