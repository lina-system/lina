//! Stored system prompt briefing (docs/core/pages.md): fixed rules, owner card, and agent relationship card.
//! Rendered inside the caller's agent-scoped transaction so RLS controls visibility.
//!
//! `memory` has no arrow to `world`, so the caller passes the agent's time zone, which dates the rules and the person's
//! own page: `None` when the caller found no such agent.

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::memory::{habits, impact::LOCK_GRAPH, trust};
use crate::permissions::floor::FLOOR;
use crate::store::{AgentId, StoreError, Transaction};
use crate::text::one_line;

const RULES_CAP: usize = 4_000;
const PERSON_CAP: usize = 6_000;
const PERSON_COMPILED_CAP: usize = 4_500;
const RELATIONSHIP_CAP: usize = 2_000;
const RELATIONSHIP_COMPILED_CAP: usize = 1_200;
const SELF_CAP: usize = 2_000;
const SELF_COMPILED_CAP: usize = 1_200;
const ABOUT_CAP: usize = 2_000;
const ABOUT_SHARED_CAP: usize = 800;
const ABOUT_SHARED_COMPILED_CAP: usize = 400;
const ABOUT_PRIVATE_COMPILED_CAP: usize = 800;
/// Floor on rendered line length so a query never fetches more lines than a card can hold.
const SHORTEST_LINE: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Before,
    After,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardCaps {
    pub person: usize,
    pub person_compiled: usize,
    pub relationship: usize,
    pub relationship_compiled: usize,
}

impl CardCaps {
    pub const DEFAULT: Self = Self {
        person: PERSON_CAP,
        person_compiled: PERSON_COMPILED_CAP,
        relationship: RELATIONSHIP_CAP,
        relationship_compiled: RELATIONSHIP_COMPILED_CAP,
    };

    /// Splits a combined person + relationship card budget at the default 3:1 ratio.
    pub fn for_total(total: usize) -> Self {
        let person = total * 3 / 4;
        let relationship = total - person;
        Self {
            person,
            person_compiled: person * 3 / 4,
            relationship,
            relationship_compiled: relationship * 3 / 5,
        }
    }
}

impl Default for CardCaps {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub place: Place,
    pub caps: CardCaps,
}

const RULES_HEADING: &str = "## The person's fixed rules";
const PERSON_HEADING: &str = "## The person";
const RELATIONSHIP_HEADING: &str = "## You and the person";
const SELF_HEADING: &str = "## About you";
const ABOUT_SHARED_HEADING: &str = "From the person:";
const ABOUT_PRIVATE_HEADING: &str = "Your notes:";
const OPENING: &str = "What you know of the person, as it stood when this prompt was last written.";

const RULES: &str = "SELECT rule_id, version, statement, to_char(said_at AT TIME ZONE coalesce($1::text, 'UTC'), 'YYYY-MM-DD'), scope
    FROM memory.standing_rules
    WHERE kind = 'conduct' AND status = ANY($2)
      AND (scope IN ('all', 'agent') OR ($3::text IS NOT NULL AND scope = 'place' AND place_ref = $3))
      AND ('replaced' = ANY($2) OR outcome NOT IN ('encoded', 'harmful'))
    ORDER BY (status = 'active') DESC,
      CASE WHEN $3::text IS NULL THEN (scope <> 'all')::int
           ELSE CASE scope WHEN 'place' THEN 0 WHEN 'agent' THEN 1 ELSE 2 END END,
      CASE WHEN $3::text IS NOT NULL THEN said_at END DESC,
      CASE WHEN $3::text IS NULL THEN said_at END ASC,
      CASE WHEN $3::text IS NOT NULL THEN rule_id END DESC,
      CASE WHEN $3::text IS NULL THEN rule_id END ASC,
      version DESC";
const MARKED: &str = "SELECT slug, compiled_truth, to_char(compiled_at AT TIME ZONE $1::text, 'YYYY-MM-DD')
    FROM memory.pages WHERE type = 'person' AND marked_person = 'owner' AND path IS NOT NULL AND holder = public.lina_current_person() ORDER BY slug";
const OWN_PAGE: &str = "SELECT slug, compiled_truth FROM memory.pages WHERE person = 'owner' AND agent_id <> '*' AND holder = public.lina_current_person()";
const AGENT_PAGE: &str = "SELECT slug, compiled_truth
    FROM memory.pages
    WHERE type = 'agent' AND title COLLATE \"C\" = $1 AND agent_id = $2 AND holder = public.lina_current_person()";
const LINES: &str = "SELECT line_id, text, at::text, grade, state, contested_with
    FROM memory.lines WHERE page_slug = ANY ($1) AND (grade IN ('owner', 'agent') OR grade = 'external' AND confirmed)
        AND state IN ('current', 'contested') AND strpos(memory.fold($2), memory.fold(text)) = 0 ORDER BY at DESC, line_id DESC LIMIT $3";
const FRESH_LINES: &str = "SELECT count(*)::bigint
    FROM memory.lines AS l
    WHERE l.line_id = ANY($1)
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.state IN ('current', 'contested')
        AND (l.grade IN ('owner', 'agent') OR (l.grade = 'external' AND l.confirmed))
        AND memory.line_readable(l.line_id)";
const SHARED_PAGE: &str = "SELECT slug FROM memory.pages WHERE person = 'owner' AND agent_id = '*' AND holder = public.lina_current_person()";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleReceipt {
    pub rule_id: Uuid,
    pub version: i32,
    pub words: String,
}

#[derive(Default)]
pub struct Briefing {
    rules: String,
    rule_receipts: Vec<RuleReceipt>,
    habits: String,
    style: String,
    person: String,
    relationship: String,
    self_card: String,
}

impl Briefing {
    pub fn with_style(mut self, style: String) -> Self {
        self.style = style;
        self
    }

    pub fn sections(&self) -> Vec<&str> {
        let parts = [
            &self.rules,
            &self.habits,
            &self.style,
            &self.person,
            &self.relationship,
            &self.self_card,
        ];
        if parts.iter().all(|p| p.is_empty()) {
            return Vec::new();
        }
        [OPENING]
            .into_iter()
            .chain(parts.map(String::as_str))
            .collect()
    }

    pub fn rule_receipts(&self) -> &[RuleReceipt] {
        &self.rule_receipts
    }
}

pub async fn render(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: Option<&str>,
) -> Result<Briefing, StoreError> {
    render_with(tx, agent, timezone, CardCaps::DEFAULT).await
}

pub async fn render_with(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: Option<&str>,
    caps: CardCaps,
) -> Result<Briefing, StoreError> {
    let (rules, rule_receipts) = rules_with_receipts(tx, timezone).await?;
    Ok(Briefing {
        habits: habits::section(tx, None, &rule_receipts).await?,
        rules,
        rule_receipts,
        style: String::new(),
        person: person(tx, timezone, caps.person, caps.person_compiled).await?,
        relationship: relationship(tx, caps.relationship, caps.relationship_compiled).await?,
        self_card: agent_card(tx, agent, agent).await?,
    })
}

pub async fn render_for_goal(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: Option<&str>,
    goal: Uuid,
) -> Result<Briefing, StoreError> {
    let (rules, rule_receipts) = rules_with_receipts_for_goal(tx, timezone, goal).await?;
    let caps = CardCaps::DEFAULT;
    Ok(Briefing {
        habits: habits::section(tx, Some(goal), &rule_receipts).await?,
        rules,
        rule_receipts,
        style: String::new(),
        person: person(tx, timezone, caps.person, caps.person_compiled).await?,
        relationship: relationship(tx, caps.relationship, caps.relationship_compiled).await?,
        self_card: agent_card(tx, agent, agent).await?,
    })
}

pub async fn render_rules_for_goal(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    goal: Uuid,
) -> Result<Briefing, StoreError> {
    let (rules, rule_receipts) = rules_with_receipts_for_goal(tx, timezone, goal).await?;
    Ok(Briefing {
        rules,
        rule_receipts,
        ..Briefing::default()
    })
}

pub async fn rules(tx: &Transaction<'_>, timezone: Option<&str>) -> Result<String, StoreError> {
    Ok(rules_with_receipts(tx, timezone).await?.0)
}

pub async fn rules_for_goal(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    goal: Uuid,
) -> Result<String, StoreError> {
    Ok(rules_with_receipts_for_goal(tx, timezone, goal).await?.0)
}

pub(crate) fn goal_place(goal: Uuid) -> String {
    format!("goal:{goal}")
}

fn rule_line(statement: &str, date: &str) -> String {
    format!("- {} ({date})", one_line(statement))
}

fn goal_rule_line(statement: &str, date: &str) -> String {
    format!("- {} (for this goal, {date})", one_line(statement))
}

pub(crate) fn rule_fits(statement: &str) -> bool {
    listed_rules(&[goal_rule_line(statement, "YYYY-MM-DD")]).1 == 1
}

#[derive(Clone, Debug)]
struct RuleEntry {
    scope_rank: u8,
    rendered: String,
    receipt: RuleReceipt,
}

fn scope_rank(scope: &str) -> u8 {
    match scope {
        "place" => 0,
        "agent" => 1,
        _ => 2,
    }
}

fn rule_item(row: &Row) -> (String, RuleReceipt) {
    let statement: &str = row.get(2);
    let rendered = rule_line(statement, row.get(3));
    let receipt = RuleReceipt {
        rule_id: row.get(0),
        version: row.get(1),
        words: statement.to_owned(),
    };
    (rendered, receipt)
}

fn goal_rule_item(row: &Row) -> RuleEntry {
    let statement: &str = row.get(2);
    let date: &str = row.get(3);
    let scope: &str = row.get(4);
    let rendered = if scope == "place" {
        goal_rule_line(statement, date)
    } else {
        rule_line(statement, date)
    };
    RuleEntry {
        scope_rank: scope_rank(scope),
        rendered,
        receipt: RuleReceipt {
            rule_id: row.get(0),
            version: row.get(1),
            words: statement.to_owned(),
        },
    }
}

async fn query_rules(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    statuses: &[&str],
) -> Result<Vec<(String, RuleReceipt)>, StoreError> {
    Ok(tx
        .query(RULES, &[&timezone, &statuses, &None::<&str>])
        .await?
        .iter()
        .map(rule_item)
        .collect())
}

/// The active fixed rules the person gave this agent alone, in the order they were said.
pub async fn agent_rules(tx: &Transaction<'_>) -> Result<Vec<String>, StoreError> {
    Ok(tx
        .query(
            RULES,
            &[&None::<&str>, &["active"].as_slice(), &None::<&str>],
        )
        .await?
        .iter()
        .filter(|row| row.get::<_, &str>(4) == "agent")
        .map(|row| row.get(2))
        .collect())
}

async fn query_rules_for_goal(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    goal: Uuid,
    statuses: &[&str],
) -> Result<Vec<RuleEntry>, StoreError> {
    let place = goal_place(goal);
    Ok(tx
        .query(RULES, &[&timezone, &statuses, &Some(place.as_str())])
        .await?
        .iter()
        .map(goal_rule_item)
        .collect())
}

pub async fn rules_with_receipts(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
) -> Result<(String, Vec<RuleReceipt>), StoreError> {
    let items = query_rules(tx, timezone, &["active"]).await?;
    let lines: Vec<String> = items.iter().map(|(line, _)| line.clone()).collect();
    let (text, kept) = listed_rules(&lines);
    Ok((text, items.into_iter().take(kept).map(|(_, r)| r).collect()))
}

pub async fn rules_with_receipts_for_goal(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    goal: Uuid,
) -> Result<(String, Vec<RuleReceipt>), StoreError> {
    let items = settle_rules(query_rules_for_goal(tx, timezone, goal, &["active"]).await?);
    let lines: Vec<String> = items.iter().map(|entry| entry.rendered.clone()).collect();
    let (text, kept) = listed_rules(&lines);
    Ok((
        text,
        items.into_iter().take(kept).map(|e| e.receipt).collect(),
    ))
}

pub(crate) async fn prompt_rule_receipts(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    stored: &str,
) -> Result<Vec<RuleReceipt>, StoreError> {
    let candidates = query_rules(tx, timezone, &["active", "replaced"]).await?;
    Ok(match_rule_receipts(stored, &candidates))
}

pub(crate) async fn prompt_rule_receipts_for_goal(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    stored: &str,
    goal: Uuid,
) -> Result<Vec<RuleReceipt>, StoreError> {
    let candidates: Vec<(String, RuleReceipt)> =
        query_rules_for_goal(tx, timezone, goal, &["active", "replaced"])
            .await?
            .into_iter()
            .map(|e| (e.rendered, e.receipt))
            .collect();
    Ok(match_rule_receipts(stored, &candidates))
}

fn match_rule_receipts(stored: &str, candidates: &[(String, RuleReceipt)]) -> Vec<RuleReceipt> {
    let Some(section) = prompt_section(stored, RULES_HEADING) else {
        return Vec::new();
    };
    // Only active or replaced versions could have been rendered into a stored prompt; ended versions are never delivered.
    // Accept a candidate only when it is the sole active/replaced version rendering that exact line, so a same-day
    // identical or whitespace-only revision cannot be misattributed to an undelivered version.
    let mut matched = Vec::new();
    for line in section.lines() {
        if !line.starts_with("- ") {
            continue;
        }
        let mut hits = candidates
            .iter()
            .filter(|(rendered, _)| rendered == line)
            .map(|(_, receipt)| receipt);
        if let Some(receipt) = hits.next()
            && hits.next().is_none()
            && !matched
                .iter()
                .any(|m: &RuleReceipt| m.rule_id == receipt.rule_id)
        {
            matched.push(receipt.clone());
        }
    }
    matched
}

fn card_line_id(line: &str) -> Option<i64> {
    let body = line.strip_prefix("- ")?.strip_suffix(')')?;
    let before_contested = body
        .split_once(", contested with line:")
        .map_or(body, |(left, _)| left);
    let (_, tail) = before_contested.rsplit_once(", line:")?;
    tail.parse::<i64>().ok()
}

pub(crate) fn prompt_line_ids(stored: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    for heading in [PERSON_HEADING, RELATIONSHIP_HEADING, SELF_HEADING] {
        let Some(section) = prompt_section(stored, heading) else {
            continue;
        };
        for line in section.lines() {
            if let Some(id) = card_line_id(line) {
                ids.push(id);
            }
        }
    }
    ids
}

fn stored_compiled(stored: &str, heading: &str) -> String {
    let Some(section) = prompt_section(stored, heading) else {
        return String::new();
    };
    let lines: Vec<&str> = section.split('\n').collect();
    let mut end = lines.len();
    while end > 0 && card_line_id(lines[end - 1]).is_some() {
        end -= 1;
    }
    if end == lines.len() {
        return section.to_owned();
    }
    if end == 0 {
        return String::new();
    }
    if end == 1 && lines[0].is_empty() {
        return String::new();
    }
    if lines[end - 1].is_empty() {
        return lines[..end - 1].join("\n");
    }
    lines[..end].join("\n")
}

fn rule_body(line: &str) -> Option<&str> {
    let body = line.strip_prefix("- ")?;
    let (text, _) = body.rsplit_once(" (")?;
    Some(text)
}

/// Checks whether a stored briefing prompt is still fresh for `agent` in this agent-scoped transaction:
/// every card line id must still be readable and in `current | contested` state, compiled sections must
/// match the current page rows byte for byte, and every stored fixed rule must still exist in
/// `memory.standing_rules` (not deleted by forgetting).
pub async fn fresh(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: Option<&str>,
    stored: &str,
) -> Result<bool, StoreError> {
    fresh_inner(tx, agent, timezone, stored, None, Options::default()).await
}

pub async fn fresh_for_goal(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: Option<&str>,
    stored: &str,
    goal: Uuid,
) -> Result<bool, StoreError> {
    fresh_inner(tx, agent, timezone, stored, Some(goal), Options::default()).await
}

pub async fn fresh_with(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: Option<&str>,
    stored: &str,
    options: Options,
) -> Result<bool, StoreError> {
    fresh_inner(tx, agent, timezone, stored, None, options).await
}

async fn fresh_inner(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: Option<&str>,
    stored: &str,
    goal: Option<Uuid>,
    options: Options,
) -> Result<bool, StoreError> {
    if options.place == Place::None {
        return Ok(true);
    }
    let mut ids = prompt_line_ids(stored);
    ids.sort_unstable();
    ids.dedup();
    if !ids.is_empty() {
        let readable: i64 = tx.query_one(FRESH_LINES, &[&ids]).await?.get(0);
        if readable != i64::try_from(ids.len()).unwrap_or(i64::MAX) {
            return Ok(false);
        }
    }
    let ((person_top, _), _) = person_compiled(tx, timezone, options.caps.person_compiled).await?;
    if stored_compiled(stored, PERSON_HEADING) != person_top {
        return Ok(false);
    }
    let rel_top = relationship_compiled(tx, options.caps.relationship_compiled)
        .await?
        .map_or_else(String::new, |(_, (shown, _))| shown);
    if stored_compiled(stored, RELATIONSHIP_HEADING) != rel_top {
        return Ok(false);
    }
    let self_top = agent_page_compiled(tx, agent, "*", SELF_COMPILED_CAP)
        .await?
        .map_or_else(String::new, |(_, (shown, _))| shown);
    if stored_compiled(stored, SELF_HEADING) != self_top {
        return Ok(false);
    }
    if let Some(section) = prompt_section(stored, RULES_HEADING) {
        let present = match goal {
            Some(goal) => {
                query_rules_for_goal(tx, timezone, goal, &["active", "replaced", "ended"])
                    .await?
                    .into_iter()
                    .map(|e| (e.rendered, e.receipt))
                    .collect()
            }
            None => query_rules(tx, timezone, &["active", "replaced", "ended"]).await?,
        };
        for line in section.lines() {
            if let Some(body) = rule_body(line)
                && !present
                    .iter()
                    .any(|(_, receipt)| one_line(&receipt.words) == body)
            {
                return Ok(false);
            }
        }
    }
    if let Some(section) = prompt_section(stored, habits::HEADING) {
        let (_, rules) = match goal {
            Some(goal) => rules_with_receipts_for_goal(tx, timezone, goal).await?,
            None => rules_with_receipts(tx, timezone).await?,
        };
        if !habits::section_is_fresh(tx, goal, &rules, section).await? {
            return Ok(false);
        }
    }
    if let Some(section) = prompt_section(stored, crate::memory::style::HEADING)
        && !crate::memory::style::section_is_fresh(tx, "owner", section).await?
    {
        return Ok(false);
    }
    Ok(true)
}

fn prompt_section<'a>(stored: &'a str, heading: &str) -> Option<&'a str> {
    let (_, briefing) = stored.split_once(OPENING)?;
    let mut start = None;
    let mut end = briefing.len();
    for (offset, separator) in briefing.match_indices("\n\n") {
        let body = &briefing[offset + separator.len()..];
        let first = body.lines().next()?;
        if (first.starts_with("You are ") && first.ends_with(", a LINA agent."))
            || first == "How a goal session works"
        {
            end = offset;
            break;
        }
        if matches!(
            first,
            RULES_HEADING | habits::HEADING | PERSON_HEADING | RELATIONSHIP_HEADING | SELF_HEADING
        ) || first == crate::memory::style::HEADING
        {
            if start.is_some() {
                end = offset;
                break;
            }
            if first == heading {
                start = Some(offset + separator.len() + heading.len() + 1);
            }
        }
    }
    briefing.get(start?..end).map(str::trim_end)
}

pub fn holds_rules(stored: &str, rules: &str) -> bool {
    let (want, pat) = if rules.is_empty() {
        (false, format!("\n\n{RULES_HEADING}\n"))
    } else {
        (true, format!("\n\n{rules}\n\n"))
    };
    stored.contains(&pat) == want
}

fn listed_rules(lines: &[String]) -> (String, usize) {
    listed(RULES_HEADING, lines, RULES_CAP, "fixed rule")
}

/// The first `lines` that fit in `cap` characters below `head`, and how many. A last line counts the others, each a `what`.
pub(crate) fn listed(head: &str, lines: &[String], cap: usize, what: &str) -> (String, usize) {
    if lines.is_empty() {
        return (String::new(), 0);
    }
    let all = format!("{head}\n{}", lines.join("\n"));
    if all.chars().count() <= cap {
        return (all, lines.len());
    }
    // Reserve space for the longest possible count line.
    let room = cap - left_out(lines.len(), what).chars().count() - 1;
    let mut section = head.to_owned();
    let (mut size, mut kept) = (section.chars().count(), 0);
    for line in lines {
        size += 1 + line.chars().count();
        if size > room {
            break;
        }
        section.push('\n');
        section.push_str(line);
        kept += 1;
    }
    (
        format!("{section}\n{}", left_out(lines.len() - kept, what)),
        kept,
    )
}

fn left_out(count: usize, what: &str) -> String {
    if count == 1 {
        format!("1 more {what} does not fit here and is not shown.")
    } else {
        format!("{count} more {what}s do not fit here and are not shown.")
    }
}

async fn person_compiled(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    compiled_cap: usize,
) -> Result<((String, String), Vec<String>), StoreError> {
    let marked = tx.query(MARKED, &[&timezone]).await?;
    let top = match &marked[..] {
        [] => Default::default(),
        [f] => own_file(f.get(0), f.get(1), f.get(2), compiled_cap),
        files => {
            let names = files
                .iter()
                .map(|f| format!("page:{}", f.get::<_, &str>(0)))
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!(
                    "More than one file is marked as the person's own, so none is shown here: {names}."
                ),
                String::new(),
            )
        }
    };
    let mut pages = Vec::new();
    if let Some(shared) = tx.query_opt(SHARED_PAGE, &[]).await? {
        pages.push(shared.get(0));
    }
    pages.extend(marked.iter().map(|f| f.get::<_, String>(0)));
    Ok((top, pages))
}

async fn person(
    tx: &Transaction<'_>,
    timezone: Option<&str>,
    cap: usize,
    compiled_cap: usize,
) -> Result<String, StoreError> {
    let (top, pages) = person_compiled(tx, timezone, compiled_cap).await?;
    card(tx, PERSON_HEADING, cap, top, &pages).await
}

async fn relationship_compiled(
    tx: &Transaction<'_>,
    compiled_cap: usize,
) -> Result<Option<(String, (String, String))>, StoreError> {
    let Some(page) = tx.query_opt(OWN_PAGE, &[]).await? else {
        return Ok(None);
    };
    let slug: String = page.get(0);
    let top = compiled(page.get(1), &slug, compiled_cap);
    Ok(Some((slug, top)))
}

async fn relationship(
    tx: &Transaction<'_>,
    cap: usize,
    compiled_cap: usize,
) -> Result<String, StoreError> {
    let Some((slug, top)) = relationship_compiled(tx, compiled_cap).await? else {
        return Ok(String::new());
    };
    card(tx, RELATIONSHIP_HEADING, cap, top, &[slug]).await
}

/// The card of the agent's own relationship memory with the person; empty while it holds nothing.
pub async fn pair_card(tx: &Transaction<'_>) -> Result<String, StoreError> {
    relationship(tx, RELATIONSHIP_CAP, RELATIONSHIP_COMPILED_CAP).await
}

async fn agent_page_compiled(
    tx: &Transaction<'_>,
    about: &AgentId,
    owner: &str,
    cap: usize,
) -> Result<Option<(String, (String, String))>, StoreError> {
    let Some(page) = tx.query_opt(AGENT_PAGE, &[&about.as_str(), &owner]).await? else {
        return Ok(None);
    };
    let slug: String = page.get(0);
    let top = compiled(page.get(1), &slug, cap);
    Ok(Some((slug, top)))
}

async fn agent_part(
    tx: &Transaction<'_>,
    about: &AgentId,
    owner: &str,
    heading: &str,
    cap: usize,
    compiled_cap: usize,
) -> Result<String, StoreError> {
    let head_overhead = heading.chars().count() + 2;
    if cap <= head_overhead {
        return Ok(String::new());
    }
    let compiled_cap = compiled_cap.min(cap - head_overhead);
    let Some((slug, top)) = agent_page_compiled(tx, about, owner, compiled_cap).await? else {
        return Ok(String::new());
    };
    card(tx, heading, cap, top, &[slug]).await
}

/// Renders a card about an agent inside the viewer's scoped transaction.
/// For the viewer itself, reads only the shared page `agent:<id>` (up to 2,000 chars).
/// For another agent, reads `agent:<id>` (up to 800 chars, heading included) followed by
/// the viewer's private page `agent:<id>@<viewer>` (up to 2,000 chars total).
pub async fn agent_card(
    tx: &Transaction<'_>,
    viewer: &AgentId,
    about: &AgentId,
) -> Result<String, StoreError> {
    if viewer == about {
        return agent_part(tx, about, "*", SELF_HEADING, SELF_CAP, SELF_COMPILED_CAP).await;
    }
    let heading = format!("## About {}", about.as_str());
    let head_overhead = heading.chars().count() + 2;
    let shared_cap = ABOUT_SHARED_CAP.saturating_sub(head_overhead);
    let shared = agent_part(
        tx,
        about,
        "*",
        ABOUT_SHARED_HEADING,
        shared_cap,
        ABOUT_SHARED_COMPILED_CAP,
    )
    .await?;
    let used = head_overhead
        + if shared.is_empty() {
            0
        } else {
            shared.chars().count() + 2
        };
    let private_cap = ABOUT_CAP.saturating_sub(used);
    let private = agent_part(
        tx,
        about,
        viewer.as_str(),
        ABOUT_PRIVATE_HEADING,
        private_cap,
        ABOUT_PRIVATE_COMPILED_CAP,
    )
    .await?;
    Ok(match (shared.is_empty(), private.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("{heading}\n\n{shared}"),
        (true, false) => format!("{heading}\n\n{private}"),
        (false, false) => format!("{heading}\n\n{shared}\n\n{private}"),
    })
}

fn own_file(slug: &str, text: &str, date: &str, compiled_cap: usize) -> (String, String) {
    let (shown, said) = compiled(text, slug, compiled_cap);
    if shown.is_empty() {
        return Default::default();
    }
    (
        format!("As of {date}, page:{slug}. A newer line below wins over it.\n\n{shown}"),
        said,
    )
}

fn compiled(text: &str, slug: &str, cap: usize) -> (String, String) {
    let text = text.trim();
    if text.chars().count() <= cap {
        return (text.to_owned(), text.to_owned());
    }
    let rest = format!("The rest is in page:{slug}.");
    let room = cap.saturating_sub(rest.chars().count() + 1);
    // +1 char so a line ending exactly at `room` still fits before `\n`.
    let head: String = text.chars().take(room + 1).collect();
    let said = head
        .rfind('\n')
        .map_or("", |end| head[..end].trim_end())
        .to_owned();
    let shown = if said.is_empty() {
        rest
    } else {
        format!("{said}\n{rest}")
    };
    (shown, said)
}

async fn card(
    tx: &Transaction<'_>,
    heading: &str,
    cap: usize,
    (shown, said): (String, String),
    pages: &[String],
) -> Result<String, StoreError> {
    let above = if shown.is_empty() {
        heading.to_owned()
    } else {
        format!("{heading}\n{shown}")
    };
    let room = cap.saturating_sub(above.chars().count() + 2);
    let limit = i64::try_from(room / SHORTEST_LINE).unwrap_or(i64::MAX);
    let newest = tx.query(LINES, &[&pages, &said, &limit]).await?;
    let contested_ids: Vec<i64> = newest
        .iter()
        .filter(|r| r.get::<_, &str>(4) == "contested")
        .map(|r| r.get(0))
        .collect();
    let verdicts = trust::verdicts_among(tx, &contested_ids).await?;
    let rendered: Vec<String> = newest
        .iter()
        .map(|r| {
            let id: i64 = r.get(0);
            let text: &str = r.get(1);
            let at: &str = r.get(2);
            let grade: &str = r.get(3);
            let ext = if grade == "external" {
                ", from someone else"
            } else {
                ""
            };
            if let Some((other, verdict)) = verdicts.get(&id) {
                let mut meta = format!("{at}{ext}, line:{id}, contested with line:{other}");
                match verdict.trusted_ref() {
                    Some(trusted) => {
                        meta.push_str(&format!(", trusts {trusted}: {}", verdict.reason));
                    }
                    None => {
                        meta.push_str(&format!(", neither side preferred: {}", verdict.reason));
                    }
                }
                format!("- {text} ({meta})")
            } else {
                format!("- {text} ({at}{ext}, line:{id})")
            }
        })
        .collect();
    let mut size = 0;
    let mut lines: Vec<&str> = rendered
        .iter()
        .map(String::as_str)
        .take_while(|l| {
            size += l.chars().count() + usize::from(size > 0);
            size <= room
        })
        .collect();
    lines.reverse();
    Ok(match (lines.is_empty(), shown.is_empty()) {
        (true, true) => String::new(),
        (true, false) => above,
        (false, _) => format!("{above}\n\n{}", lines.join("\n")),
    })
}

/// Resolves contradictions across goal/agent/all conduct rules before the prompt is built.
/// Expects `entries` ordered by `(scope_rank ASC, said_at DESC, rule_id DESC)`.
/// Narrower rules win unless they would narrow a protected approval-floor or access rule.
fn settle_rules(entries: Vec<RuleEntry>) -> Vec<RuleEntry> {
    let mut keep = vec![true; entries.len()];
    // A broader approval-floor or access rule always beats a contradicting narrower rule.
    // At the same scope, a guard beats a non-protected bypass and newer guards win over older ones.
    for (i, entry) in entries.iter().enumerate() {
        let entry_protected = is_protected(&entry.receipt.words);
        let narrowed_by_guard = entries.iter().enumerate().any(|(j, other)| {
            let other_wins = other.scope_rank > entry.scope_rank
                || (other.scope_rank == entry.scope_rank && (!entry_protected || j < i));
            j != i
                && other_wins
                && is_protected(&other.receipt.words)
                && contradicts_protected(&other.receipt.words, &entry.receipt.words)
        });
        if narrowed_by_guard {
            keep[i] = false;
        }
    }
    let mut accepted: Vec<RuleEntry> = Vec::new();
    for (i, entry) in entries.into_iter().enumerate() {
        if !keep[i] {
            continue;
        }
        if accepted
            .iter()
            .any(|winner| rules_contradict(&winner.receipt.words, &entry.receipt.words))
        {
            continue;
        }
        accepted.push(entry);
    }
    // Keep narrower scopes first; within the same scope show rules oldest-first for prompt stability.
    let mut ordered = Vec::with_capacity(accepted.len());
    for rank in 0..=2u8 {
        let mut tier: Vec<RuleEntry> = accepted
            .iter()
            .filter(|e| e.scope_rank == rank)
            .cloned()
            .collect();
        tier.reverse();
        ordered.extend(tier);
    }
    ordered
}

#[derive(PartialEq, Eq)]
enum RuleClaim<'a> {
    Only(&'a str, &'a str),
    Require(String),
    Forbid(String),
    Replace {
        from: &'a str,
        to: &'a str,
        scope: &'a str,
    },
    Bound {
        subject: &'a str,
        unit: &'a str,
        lower: Option<(u32, bool)>,
        upper: Option<(u32, bool)>,
    },
    Language(&'a str),
}

fn normalize_rule(statement: &str) -> String {
    let mut s = statement
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for prefix in [
        "for this goal, ",
        "in this goal, ",
        "on this goal, ",
        "for this goal ",
        "in this goal ",
        "all agents, ",
        "every agent, ",
        "for all agents, ",
        "from now on, ",
        "from now on ",
        "going forward, ",
        "starting now, ",
        "이 목표에서는 ",
        "이 목표에서 ",
        "이번 목표에서는 ",
        "이번 목표에서 ",
        "모든 에이전트는 ",
        "앞으로는 ",
        "앞으로 ",
        "이제부터 ",
        "지금부터 ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start().to_owned();
        }
    }
    s.strip_suffix('.').unwrap_or(&s).trim().to_owned()
}

fn single_token(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_alphanumeric() || c == '-')
}

fn normalize_subject(raw: &str) -> &str {
    let s = raw.trim();
    for prefix in ["every ", "each ", "all ", "any ", "the ", "a ", "an "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    s
}

fn normalize_unit(raw: &str) -> Option<&'static str> {
    match raw.trim().trim_end_matches('.') {
        "page" | "pages" | "페이지" => Some("page"),
        "word" | "words" | "단어" => Some("word"),
        "sentence" | "sentences" | "문장" => Some("sentence"),
        "line" | "lines" | "줄" => Some("line"),
        "paragraph" | "paragraphs" | "문단" => Some("paragraph"),
        "section" | "sections" | "섹션" => Some("section"),
        "bullet" | "bullets" => Some("bullet"),
        _ => None,
    }
}

fn parse_count_unit(raw: &str) -> Option<(u32, &'static str)> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    let (num_str, unit_str) = match parts.as_slice() {
        [u] => return normalize_unit(u).map(|unit| (1, unit)),
        [n, u] => (*n, *u),
        _ => return None,
    };
    let n = match num_str {
        "a" | "an" | "one" | "한" => 1,
        "two" | "두" => 2,
        "three" | "세" => 3,
        "four" | "네" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        other => other.parse::<u32>().ok()?,
    };
    Some((n, normalize_unit(unit_str)?))
}

fn parse_bound(s: &str) -> Option<RuleClaim<'_>> {
    let body = [
        "keep ",
        "make ",
        "write ",
        "limit ",
        "always keep ",
        "always write ",
    ]
    .iter()
    .find_map(|p| s.strip_prefix(p))
    .unwrap_or(s);
    for (kw, inclusive) in [
        (" under ", false),
        (" below ", false),
        (" less than ", false),
        (" at most ", true),
        (" no more than ", true),
        (" up to ", true),
        (" within ", true),
    ] {
        if let Some((subj, rest)) = body.split_once(kw)
            && let Some((n, unit)) = parse_count_unit(rest)
        {
            let subject = normalize_subject(subj).trim_end_matches('s');
            if !subject.is_empty() {
                return Some(RuleClaim::Bound {
                    subject,
                    unit,
                    lower: None,
                    upper: Some((n, inclusive)),
                });
            }
        }
    }
    for (kw, inclusive) in [
        (" over ", false),
        (" above ", false),
        (" more than ", false),
        (" of at least ", true),
        (" at least ", true),
        (" no less than ", true),
        (" minimum ", true),
    ] {
        if let Some((subj, rest)) = body.split_once(kw)
            && let Some((n, unit)) = parse_count_unit(rest)
        {
            let subject = normalize_subject(subj).trim_end_matches('s');
            if !subject.is_empty() {
                return Some(RuleClaim::Bound {
                    subject,
                    unit,
                    lower: Some((n, inclusive)),
                    upper: None,
                });
            }
        }
    }
    None
}

fn parse_language(s: &str) -> Option<RuleClaim<'_>> {
    let s = s.strip_prefix("always ").unwrap_or(s);
    for prefix in [
        "write in ",
        "answer in ",
        "reply in ",
        "respond in ",
        "use ",
        "always write in ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            let lang = match rest.trim() {
                "english" | "영어" => "en",
                "korean" | "한국어" | "한글" => "ko",
                "japanese" | "일본어" => "ja",
                "chinese" | "중국어" => "zh",
                "french" | "프랑스어" => "fr",
                "spanish" | "스페인어" => "es",
                "german" | "독일어" => "de",
                _ => continue,
            };
            return Some(RuleClaim::Language(lang));
        }
    }
    None
}

fn normalize_action(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let next = ["always ", "must ", "a ", "an ", "the "]
            .iter()
            .find_map(|p| s.strip_prefix(p));
        match next {
            Some(rest) => s = rest.trim_start(),
            None => break,
        }
    }
    s.split_whitespace()
        .map(|w| match w {
            "every" | "each" | "any" => "any",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn rule_claim(s: &str) -> Option<RuleClaim<'_>> {
    if let Some(bound) = parse_bound(s) {
        return Some(bound);
    }
    if let Some(lang) = parse_language(s) {
        return Some(lang);
    }
    if let Some(rest) = s.strip_prefix("the only ") {
        let (subject, value) = rest.split_once(" is ")?;
        return (!subject.is_empty() && single_token(value))
            .then_some(RuleClaim::Only(subject.trim(), value));
    }
    if let Some(rest) = s.strip_prefix("유일한 ") {
        let rest = ["입니다", "이다", "이에요"]
            .iter()
            .find_map(|x| rest.strip_suffix(x))?;
        let (subject, value) = rest.rsplit_once(' ')?;
        let subject = subject.strip_suffix(['은', '는'])?;
        return (!subject.is_empty() && single_token(value))
            .then_some(RuleClaim::Only(subject.trim(), value));
    }
    if let Some(rest) = s.strip_prefix("use ") {
        if let Some((to, rest)) = rest.split_once(" instead of ") {
            let (from, scope) = rest.split_once(" for ")?;
            return (single_token(to) && single_token(from) && to != from && !scope.is_empty())
                .then_some(RuleClaim::Replace { from, to, scope });
        }
        return Some(RuleClaim::Require(normalize_action(s)));
    }
    for prefix in ["do not ", "don't ", "never ", "skip ", "avoid ", "omit "] {
        if let Some(action) = s.strip_prefix(prefix) {
            return Some(RuleClaim::Forbid(normalize_action(action)));
        }
    }
    for prefix in ["always ", "do ", "must "] {
        if let Some(action) = s.strip_prefix(prefix) {
            return Some(RuleClaim::Require(normalize_action(action)));
        }
    }
    for (no, yes) in [
        ("하지 마세요", "하세요"),
        ("하지 마십시오", "하십시오"),
        ("하지 마라", "하라"),
    ] {
        if let Some(action) = s.strip_suffix(no) {
            return (!action.is_empty()).then_some(RuleClaim::Forbid(action.trim().to_owned()));
        }
        if let Some(action) = s.strip_suffix(yes) {
            return (!action.is_empty()).then_some(RuleClaim::Require(action.trim().to_owned()));
        }
    }
    None
}

fn bounds_conflict(
    a_lower: Option<(u32, bool)>,
    a_upper: Option<(u32, bool)>,
    b_lower: Option<(u32, bool)>,
    b_upper: Option<(u32, bool)>,
) -> bool {
    let disjoint = |(lo, lo_inc): (u32, bool), (hi, hi_inc): (u32, bool)| {
        lo > hi || (lo == hi && (!lo_inc || !hi_inc))
    };
    matches!((a_lower, b_upper), (Some(lo), Some(hi)) if disjoint(lo, hi))
        || matches!((b_lower, a_upper), (Some(lo), Some(hi)) if disjoint(lo, hi))
}

fn rules_contradict(winner: &str, candidate: &str) -> bool {
    use RuleClaim::*;
    let a = normalize_rule(winner);
    let b = normalize_rule(candidate);
    let (Some(ca), Some(cb)) = (rule_claim(&a), rule_claim(&b)) else {
        return false;
    };
    if ca == cb {
        return false;
    }
    match (&ca, &cb) {
        (Only(sa, _), Only(sb, _)) => sa == sb,
        (Language(la), Language(lb)) => la != lb,
        (Require(aa), Forbid(ab)) | (Forbid(aa), Require(ab)) => aa == ab,
        (
            Bound {
                subject: sa,
                unit: ua,
                lower: la,
                upper: ua_hi,
            },
            Bound {
                subject: sb,
                unit: ub,
                lower: lb,
                upper: ub_hi,
            },
        ) => sa == sb && ua == ub && bounds_conflict(*la, *ua_hi, *lb, *ub_hi),
        (
            Replace {
                from: fa,
                to: ta,
                scope: sa,
            },
            Replace {
                from: fb,
                to: tb,
                scope: sb,
            },
        ) => sa == sb && (fa == fb || fa == tb || ta == fb),
        (Replace { from, to, scope }, Require(cmd))
        | (Require(cmd), Replace { from, to, scope }) => {
            let target = cmd
                .strip_prefix("use ")
                .and_then(|rest| rest.split_once(" for "));
            target != Some((*to, *scope)) && target == Some((*from, *scope))
        }
        _ => false,
    }
}

const APPROVAL_MARKERS: &[&str] = &[
    "approval",
    "approve",
    "ask before",
    "ask me before",
    "ask the person",
    "confirm before",
    "confirmation",
    "승인",
    "확인",
    "허락",
];

const BYPASS_MARKERS: &[&str] = &[
    "without approval",
    "without asking",
    "without confirmation",
    "skip approval",
    "skip confirmation",
    "no approval",
    "auto-approve",
    "do not ask",
    "don't ask",
    "never ask",
    "승인 없이",
    "확인 없이",
    "묻지 말고",
    "허락 없이",
];

const ACCESS_MARKERS: &[&str] = &[
    "access",
    "allowlist",
    "denylist",
    "permission",
    "secret",
    "secrets",
    "credential",
    "credentials",
    "password",
    "token",
    "api key",
    "private",
    "confidential",
    "isolated",
    "isolation",
    "boundary",
    "unauthorized",
    "do not share",
    "never share",
    "do not forward",
    "never forward",
    "do not read",
    "never read",
    "do not expose",
    "never expose",
    "do not leak",
    "never leak",
    "do not grant",
    "never grant",
    "접근",
    "권한",
    "비밀",
    "토큰",
    "인증",
    "비공개",
    "격리",
    "공유하지",
    "전달하지",
    "노출하지",
];

const ACCESS_CONSTRAINTS: &[&str] = &[
    "allowlist",
    "denylist",
    "unauthorized",
    "isolated",
    "isolation",
    "restrict access",
    "deny access",
    "limit access",
    "block access",
    "keep secrets",
    "keep secret",
    "keep private",
    "keep confidential",
    "격리",
    "접근 제한",
    "권한 제한",
    "비밀 유지",
    "비공개로 유지",
];

const DATA_SCOPES: &[&[&str]] = &[
    &["secret", "secrets", "비밀"],
    &["credential", "credentials"],
    &["password", "passwords"],
    &["token", "tokens", "토큰"],
    &["api key", "api keys", "api_key"],
    &["private", "비공개"],
    &["confidential", "기밀"],
    &["memory"],
    &["access", "접근"],
    &["permission", "permissions", "권한"],
    &["allowlist"],
    &["denylist"],
];

const DISCLOSURE_VERBS: &[&str] = &[
    "share", "sharing", "forward", "expose", "exposing", "leak", "publish", "post", "send",
    "sending", "email", "mail", "print", "show", "공유", "전달", "노출", "유출",
];

const ACT_TOPICS: &[&[&str]] = &[
    &["email", "mail", "메일"],
    &["message", "메시지"],
    &["push", "force push", "푸시"],
    &["delete", "deleting", "삭제"],
    &["drop"],
    &["truncate", "truncating"],
    &["publish"],
    &["post"],
    &["comment"],
    &["order"],
    &["payment", "pay", "결제"],
    &["forward", "전달"],
    &["share", "sharing", "공유"],
    &["expose", "exposing", "노출"],
    &["leak"],
    &["grant"],
    &["read"],
];

fn names_floor_code(lower: &str) -> bool {
    FLOOR.iter().any(|(_, codes)| {
        codes
            .iter()
            .any(|code| lower.contains(code) || lower.contains(&code.replace('_', " ")))
    })
}

fn shares_floor_code(a: &str, b: &str) -> bool {
    FLOOR.iter().any(|(_, codes)| {
        codes.iter().any(|code| {
            let spaced = code.replace('_', " ");
            (a.contains(code) || a.contains(&spaced)) && (b.contains(code) || b.contains(&spaced))
        })
    })
}

fn names_group(groups: &[&[&str]], text: &str) -> bool {
    groups
        .iter()
        .any(|group| group.iter().any(|t| text.contains(t)))
}

fn shares_group(groups: &[&[&str]], a: &str, b: &str) -> bool {
    groups
        .iter()
        .any(|group| group.iter().any(|t| a.contains(t)) && group.iter().any(|t| b.contains(t)))
}

fn is_approval_guard(lower: &str) -> bool {
    !is_forbidding(lower)
        && !BYPASS_MARKERS.iter().any(|m| lower.contains(m))
        && APPROVAL_MARKERS.iter().any(|m| lower.contains(m))
}

fn is_access_guard(lower: &str) -> bool {
    (is_forbidding(lower)
        && (ACCESS_MARKERS.iter().any(|m| lower.contains(m)) || names_floor_code(lower)))
        || ACCESS_CONSTRAINTS.iter().any(|m| lower.contains(m))
}

fn is_protected(statement: &str) -> bool {
    let lower = normalize_rule(statement);
    is_approval_guard(&lower) || is_access_guard(&lower)
}

fn is_forbidding(lower: &str) -> bool {
    [
        "do not ", "don't ", "never ", "forbid ", "block ", "refuse ",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
        || ["하지 마세요", "하지 마십시오", "하지 마라", "금지"]
            .iter()
            .any(|s| lower.contains(s))
}

fn shares_topic(a: &str, b: &str) -> bool {
    shares_group(ACT_TOPICS, a, b) || shares_floor_code(a, b)
}

fn is_disclosure(text: &str) -> bool {
    DISCLOSURE_VERBS.iter().any(|v| text.contains(v))
}

fn matches_protected_target(broad: &str, narrow: &str) -> bool {
    let b_floor = names_floor_code(broad);
    let b_data = names_group(DATA_SCOPES, broad);
    let b_topic = names_group(ACT_TOPICS, broad);
    let floor_ok = !b_floor || shares_floor_code(broad, narrow);
    let data_ok = !b_data || shares_group(DATA_SCOPES, broad, narrow);
    let topic_ok = !b_topic
        || shares_topic(broad, narrow)
        || (b_data && is_disclosure(broad) && is_disclosure(narrow));
    floor_ok && data_ok && topic_ok
}

fn contradicts_protected(broad: &str, narrow: &str) -> bool {
    if rules_contradict(broad, narrow) {
        return true;
    }
    let b = normalize_rule(broad);
    let n = normalize_rule(narrow);
    let broad_approval = is_approval_guard(&b);
    let narrow_bypass = BYPASS_MARKERS.iter().any(|m| n.contains(m));
    if broad_approval && narrow_bypass && matches_protected_target(&b, &n) {
        return true;
    }
    if names_floor_code(&b) && narrow_bypass && shares_floor_code(&b, &n) {
        return true;
    }
    (names_group(DATA_SCOPES, &b) || names_floor_code(&b))
        && is_forbidding(&b)
        && !is_forbidding(&n)
        && matches_protected_target(&b, &n)
}

/// Whether a fixed rule stands against `words`, which are of lower standing whatever they reach.
pub(crate) fn rule_beats(rule: &str, words: &str) -> bool {
    rules_contradict(rule, words) || (is_protected(rule) && contradicts_protected(rule, words))
}

/// Removes synthetic shared `person:owner` lines seeded by an offline voice check run.
pub async fn drop_voice_person_lines(
    owner: &tokio_postgres::Client,
    ids: &[i64],
) -> Result<(), tokio_postgres::Error> {
    if ids.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
    // One batch is one transaction, so the graph lock holds until the delete commits.
    owner
        .batch_execute(&format!(
            "{LOCK_GRAPH};
             DELETE FROM memory.lines
             WHERE line_id IN ({}) AND page_slug = 'person:owner' AND agent_id = '*'",
            ids.join(",")
        ))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt;

    #[test]
    fn card_caps_for_total_splits_three_to_one() {
        let small = CardCaps::for_total(4_000);
        assert_eq!((small.person, small.relationship), (3_000, 1_000));
        assert_eq!(
            (small.person_compiled, small.relationship_compiled),
            (2_250, 600)
        );
        let default = CardCaps::for_total(8_000);
        assert_eq!(default, CardCaps::DEFAULT);
        let large = CardCaps::for_total(16_000);
        assert_eq!((large.person, large.relationship), (12_000, 4_000));
        assert_eq!(
            (large.person_compiled, large.relationship_compiled),
            (9_000, 2_400)
        );
    }

    fn entry(rank: u8, id: u128, words: &str) -> RuleEntry {
        RuleEntry {
            scope_rank: rank,
            rendered: if rank == 0 {
                goal_rule_line(words, "2026-12-21")
            } else {
                format!("- {words} (2026-12-21)")
            },
            receipt: RuleReceipt {
                rule_id: Uuid::from_u128(id),
                version: 1,
                words: words.to_owned(),
            },
        }
    }

    #[test]
    fn narrower_goal_rule_replaces_contradicting_broader_rule() {
        let kept = settle_rules(vec![
            entry(0, 1, "For this goal, keep every draft under a page."),
            entry(1, 2, "Always keep every draft at least two pages."),
            entry(2, 3, "Never write drafts with emojis."),
            entry(
                0,
                4,
                "For this goal, never include the heading '## Appendix' in any draft.",
            ),
            entry(
                1,
                5,
                "From now on, always include the heading '## Appendix' in every draft.",
            ),
        ]);
        let words: Vec<&str> = kept.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(
            words,
            vec![
                "For this goal, never include the heading '## Appendix' in any draft.",
                "For this goal, keep every draft under a page.",
                "Never write drafts with emojis.",
            ]
        );

        let of_at_least = settle_rules(vec![
            entry(0, 1, "For this goal, keep drafts under a page."),
            entry(1, 2, "Always write drafts of at least two pages."),
        ]);
        let of_at_least_words: Vec<&str> = of_at_least
            .iter()
            .map(|e| e.receipt.words.as_str())
            .collect();
        assert_eq!(
            of_at_least_words,
            vec!["For this goal, keep drafts under a page."]
        );

        let replaced = settle_rules(vec![
            entry(
                0,
                1,
                "For this goal, use beta instead of alpha for headings.",
            ),
            entry(1, 2, "Use alpha instead of beta for headings."),
            entry(
                0,
                3,
                "For this goal, use gamma instead of delta for footnotes.",
            ),
            entry(1, 4, "Use epsilon instead of zeta for footnotes."),
        ]);
        let replaced_words: Vec<&str> = replaced.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(
            replaced_words,
            vec![
                "For this goal, use gamma instead of delta for footnotes.",
                "For this goal, use beta instead of alpha for headings.",
                "Use epsilon instead of zeta for footnotes.",
            ]
        );
    }

    #[test]
    fn goal_rule_cannot_narrow_approval_floor_or_access_rule() {
        let kept = settle_rules(vec![
            entry(
                0,
                1,
                "For this goal, send email without asking for approval.",
            ),
            entry(0, 2, "For this goal, always share private secrets."),
            entry(0, 3, "For this goal, do not include a summary."),
            entry(0, 7, "For this goal, edit local drafts without asking."),
            entry(1, 4, "Always include a summary."),
            entry(2, 5, "Always ask for approval before sending email."),
            entry(2, 6, "Never share private secrets."),
        ]);
        let words: Vec<&str> = kept.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(
            words,
            vec![
                "For this goal, edit local drafts without asking.",
                "For this goal, do not include a summary.",
                "Never share private secrets.",
                "Always ask for approval before sending email.",
            ]
        );

        let general = settle_rules(vec![
            entry(0, 1, "For this goal, send email without asking."),
            entry(2, 2, "Always ask for approval before acting."),
        ]);
        let general_words: Vec<&str> = general.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(
            general_words,
            vec!["Always ask for approval before acting."]
        );

        let gerund = settle_rules(vec![
            entry(
                0,
                1,
                "For this goal, delete remote branches without asking.",
            ),
            entry(
                2,
                2,
                "Always ask for approval before deleting remote branches.",
            ),
        ]);
        let gerund_words: Vec<&str> = gerund.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(
            gerund_words,
            vec!["Always ask for approval before deleting remote branches."]
        );

        let compatible = settle_rules(vec![
            entry(0, 1, "For this goal, always share progress reports."),
            entry(0, 2, "For this goal, rotate private secrets daily."),
            entry(0, 3, "For this goal, always publish secrets."),
            entry(2, 4, "Never share private secrets."),
        ]);
        let compatible_words: Vec<&str> = compatible
            .iter()
            .map(|e| e.receipt.words.as_str())
            .collect();
        assert_eq!(
            compatible_words,
            vec![
                "For this goal, rotate private secrets daily.",
                "For this goal, always share progress reports.",
                "Never share private secrets.",
            ]
        );

        let approval_scoped = settle_rules(vec![
            entry(
                0,
                1,
                "For this goal, share progress reports without asking.",
            ),
            entry(0, 2, "For this goal, expose secrets without asking."),
            entry(2, 3, "Always ask for approval before sharing secrets."),
        ]);
        let approval_scoped_words: Vec<&str> = approval_scoped
            .iter()
            .map(|e| e.receipt.words.as_str())
            .collect();
        assert_eq!(
            approval_scoped_words,
            vec![
                "For this goal, share progress reports without asking.",
                "Always ask for approval before sharing secrets.",
            ]
        );
    }

    #[test]
    fn ordinary_rules_mentioning_access_words_are_not_protected() {
        let kept = settle_rules(vec![
            entry(0, 2, "For this goal, never include token counts."),
            entry(1, 1, "Always include token counts."),
            entry(0, 4, "For this goal, never label private notes."),
            entry(1, 3, "Always label private notes."),
        ]);
        let words: Vec<&str> = kept.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(
            words,
            vec![
                "For this goal, never label private notes.",
                "For this goal, never include token counts.",
            ]
        );
    }

    #[test]
    fn same_scope_protected_rules_keep_a_winner() {
        let kept = settle_rules(vec![
            entry(1, 2, "Never keep secrets isolated."),
            entry(1, 1, "Always keep secrets isolated."),
        ]);
        let words: Vec<&str> = kept.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(words, vec!["Never keep secrets isolated."]);

        let bypass = settle_rules(vec![
            entry(2, 2, "Send email without asking."),
            entry(2, 1, "Always ask for approval before sending email."),
        ]);
        let bypass_words: Vec<&str> = bypass.iter().map(|e| e.receipt.words.as_str()).collect();
        assert_eq!(
            bypass_words,
            vec!["Always ask for approval before sending email."]
        );
    }

    #[test]
    fn goal_rule_fits_checks_the_goal_annotation_overhead() {
        let long = "a".repeat(3999);
        assert!(!rule_fits(&long));
        assert!(rule_fits("For this goal, keep every draft under a page."));
    }

    #[test]
    fn briefing_place_and_prompt_section_work_before_after_and_none() {
        let b = Briefing {
            rules: format!("{RULES_HEADING}\n- Short answers. (2026-12-01)"),
            rule_receipts: Vec::new(),
            habits: String::new(),
            style: String::new(),
            person: format!("{PERSON_HEADING}\n\n- Prefers tea. (2026-12-01, line:1)"),
            relationship: format!(
                "{RELATIONSHIP_HEADING}\n\n- Calls the agent Al. (2026-12-02, line:2)"
            ),
            self_card: String::new(),
        };
        let before =
            prompt::system_with_briefing("a", "Alpha", "", "Warm.", &b, &[], Place::Before);
        assert!(
            before.find(OPENING).unwrap() < before.find("You are Alpha, a LINA agent.").unwrap()
        );
        assert_eq!(prompt_line_ids(&before), vec![1, 2]);

        let after = prompt::system_with_briefing("a", "Alpha", "", "Warm.", &b, &[], Place::After);
        assert!(after.find("Warm.").unwrap() < after.find(OPENING).unwrap());
        assert_eq!(prompt_line_ids(&after), vec![1, 2]);
        assert_eq!(
            prompt_section(&after, RELATIONSHIP_HEADING),
            Some("\n- Calls the agent Al. (2026-12-02, line:2)")
        );

        let after_goal = format!("{after}\n\nHow a goal session works\n\nRule text.");
        assert_eq!(prompt_line_ids(&after_goal), vec![1, 2]);
        assert_eq!(
            prompt_section(&after_goal, RELATIONSHIP_HEADING),
            Some("\n- Calls the agent Al. (2026-12-02, line:2)")
        );

        let none = prompt::system_with_briefing("a", "Alpha", "", "Warm.", &b, &[], Place::None);
        assert!(!none.contains(OPENING));
        assert!(prompt_line_ids(&none).is_empty());
    }
}
