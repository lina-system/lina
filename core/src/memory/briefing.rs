//! Stored system prompt briefing (docs/core/pages.md): fixed rules, owner card, and agent relationship card.
//! Rendered inside the caller's agent-scoped transaction so RLS controls visibility.

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::memory::trust;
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

const RULES: &str = "SELECT rule_id, version, statement, to_char(said_at AT TIME ZONE coalesce((SELECT timezone FROM world.agents WHERE agent_id = $1), 'UTC'), 'YYYY-MM-DD')
    FROM memory.standing_rules WHERE kind = 'conduct' AND status = ANY($2) AND scope IN ('all', 'agent')
      AND ('replaced' = ANY($2) OR outcome NOT IN ('encoded', 'harmful'))
    ORDER BY (status = 'active') DESC, scope <> 'all', said_at, rule_id, version DESC";
const MARKED: &str = "SELECT slug, compiled_truth, to_char(compiled_at AT TIME ZONE (SELECT timezone FROM world.agents WHERE agent_id = $1), 'YYYY-MM-DD')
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

pub async fn render(tx: &Transaction<'_>, agent: &AgentId) -> Result<Briefing, StoreError> {
    render_with(tx, agent, CardCaps::DEFAULT).await
}

pub async fn render_with(
    tx: &Transaction<'_>,
    agent: &AgentId,
    caps: CardCaps,
) -> Result<Briefing, StoreError> {
    let (rules, rule_receipts) = rules_with_receipts(tx, agent).await?;
    Ok(Briefing {
        rules,
        rule_receipts,
        style: String::new(),
        person: person(tx, agent, caps.person, caps.person_compiled).await?,
        relationship: relationship(tx, caps.relationship, caps.relationship_compiled).await?,
        self_card: agent_card(tx, agent, agent).await?,
    })
}

pub async fn rules(tx: &Transaction<'_>, agent: &AgentId) -> Result<String, StoreError> {
    Ok(rules_with_receipts(tx, agent).await?.0)
}

fn rule_line(statement: &str, date: &str) -> String {
    format!("- {} ({date})", one_line(statement))
}

pub(crate) fn rule_fits(statement: &str) -> bool {
    listed(&[rule_line(statement, "YYYY-MM-DD")]).1 == 1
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

async fn query_rules(
    tx: &Transaction<'_>,
    agent: &AgentId,
    statuses: &[&str],
) -> Result<Vec<(String, RuleReceipt)>, StoreError> {
    Ok(tx
        .query(RULES, &[&agent.as_str(), &statuses])
        .await?
        .iter()
        .map(rule_item)
        .collect())
}

pub async fn rules_with_receipts(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<(String, Vec<RuleReceipt>), StoreError> {
    let items = query_rules(tx, agent, &["active"]).await?;
    let lines: Vec<String> = items.iter().map(|(line, _)| line.clone()).collect();
    let (text, kept) = listed(&lines);
    Ok((text, items.into_iter().take(kept).map(|(_, r)| r).collect()))
}

pub(crate) async fn prompt_rule_receipts(
    tx: &Transaction<'_>,
    agent: &AgentId,
    stored: &str,
) -> Result<Vec<RuleReceipt>, StoreError> {
    let Some(section) = prompt_section(stored, RULES_HEADING) else {
        return Ok(Vec::new());
    };
    // Only active or replaced versions could have been rendered into a stored prompt; ended versions are never delivered.
    // Accept a candidate only when it is the sole active/replaced version rendering that exact line, so a same-day
    // identical or whitespace-only revision cannot be misattributed to an undelivered version.
    let candidates = query_rules(tx, agent, &["active", "replaced"]).await?;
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
    Ok(matched)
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
    stored: &str,
) -> Result<bool, StoreError> {
    fresh_with(tx, agent, stored, Options::default()).await
}

pub async fn fresh_with(
    tx: &Transaction<'_>,
    agent: &AgentId,
    stored: &str,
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
    let ((person_top, _), _) = person_compiled(tx, agent, options.caps.person_compiled).await?;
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
        let present = query_rules(tx, agent, &["active", "replaced", "ended"]).await?;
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
            RULES_HEADING | PERSON_HEADING | RELATIONSHIP_HEADING | SELF_HEADING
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

fn listed(lines: &[String]) -> (String, usize) {
    if lines.is_empty() {
        return (String::new(), 0);
    }
    let all = format!("{RULES_HEADING}\n{}", lines.join("\n"));
    if all.chars().count() <= RULES_CAP {
        return (all, lines.len());
    }
    // Reserve space for the longest possible count line.
    let room = RULES_CAP - left_out(lines.len()).chars().count() - 1;
    let mut section = RULES_HEADING.to_owned();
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
    (format!("{section}\n{}", left_out(lines.len() - kept)), kept)
}

fn left_out(count: usize) -> String {
    if count == 1 {
        "1 more fixed rule does not fit here and is not shown.".to_owned()
    } else {
        format!("{count} more fixed rules do not fit here and are not shown.")
    }
}

async fn person_compiled(
    tx: &Transaction<'_>,
    agent: &AgentId,
    compiled_cap: usize,
) -> Result<((String, String), Vec<String>), StoreError> {
    let marked = tx.query(MARKED, &[&agent.as_str()]).await?;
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
    agent: &AgentId,
    cap: usize,
    compiled_cap: usize,
) -> Result<String, StoreError> {
    let (top, pages) = person_compiled(tx, agent, compiled_cap).await?;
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

/// Removes synthetic shared `person:owner` lines seeded by an offline voice check run.
pub async fn drop_voice_person_lines(
    owner: &tokio_postgres::Client,
    ids: &[i64],
) -> Result<(), tokio_postgres::Error> {
    if !ids.is_empty() {
        owner
            .execute(
                "DELETE FROM memory.lines WHERE line_id = ANY($1) AND page_slug = 'person:owner' AND agent_id = '*'",
                &[&ids],
            )
            .await?;
    }
    Ok(())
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

    #[test]
    fn briefing_place_and_prompt_section_work_before_after_and_none() {
        let b = Briefing {
            rules: format!("{RULES_HEADING}\n- Short answers. (2026-12-01)"),
            rule_receipts: Vec::new(),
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
