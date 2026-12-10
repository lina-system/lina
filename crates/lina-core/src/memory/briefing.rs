//! Stored system prompt briefing (docs/design/memory-briefing.md): fixed rules, person card, and agent relationship card.
//! Rendered inside the caller's agent-scoped transaction so RLS controls visibility.

use crate::goals::session::one_line;
use crate::store::{AgentId, StoreError, Transaction};

const RULES_CAP: usize = 4_000;
const PERSON_CAP: usize = 6_000;
const PERSON_COMPILED_CAP: usize = 4_500;
const RELATIONSHIP_CAP: usize = 2_000;
const RELATIONSHIP_COMPILED_CAP: usize = 1_200;
/// Floor on rendered line length so a query never fetches more lines than a card can hold.
const SHORTEST_LINE: usize = 20;

const RULES_HEADING: &str = "## The person's fixed rules";
const PERSON_HEADING: &str = "## The person";
const RELATIONSHIP_HEADING: &str = "## You and the person";
const OPENING: &str = "What you know of the person, as it stood when this prompt was last written.";

const RULES: &str = "SELECT statement, to_char(said_at AT TIME ZONE (SELECT timezone FROM world.agents WHERE agent_id = $1), 'YYYY-MM-DD')
    FROM memory.standing_rules WHERE kind = 'conduct' AND status = 'active' AND scope IN ('all', 'agent') ORDER BY scope <> 'all', said_at, rule_id";
const MARKED: &str = "SELECT slug, compiled_truth, to_char(compiled_at AT TIME ZONE (SELECT timezone FROM world.agents WHERE agent_id = $1), 'YYYY-MM-DD')
    FROM memory.pages WHERE type = 'person' AND marked_person = 'owner' AND path IS NOT NULL ORDER BY slug";
const OWN_PAGE: &str =
    "SELECT slug, compiled_truth FROM memory.pages WHERE person = 'owner' AND agent_id <> '*'";
const LINES: &str = "SELECT '- ' || text || ' (' || at || CASE WHEN grade = 'external' THEN ', from someone else, line:' ELSE ', line:' END || line_id || ')'
    FROM memory.lines WHERE page_slug = ANY ($1) AND (grade IN ('owner', 'agent') OR grade = 'external' AND confirmed_by IS NOT NULL)
        AND state IN ('current', 'contested') AND strpos(memory.fold($2), memory.fold(text)) = 0 ORDER BY at DESC, line_id DESC LIMIT $3";
const SHARED_PAGE: &str = "person:owner";

#[derive(Default)]
pub struct Briefing {
    rules: String,
    person: String,
    relationship: String,
}

impl Briefing {
    pub fn sections(&self) -> Vec<&str> {
        let parts = [&self.rules, &self.person, &self.relationship];
        if parts.iter().all(|p| p.is_empty()) {
            return Vec::new();
        }
        [OPENING]
            .into_iter()
            .chain(parts.map(String::as_str))
            .collect()
    }
}

pub async fn render(tx: &Transaction<'_>, agent: &AgentId) -> Result<Briefing, StoreError> {
    Ok(Briefing {
        rules: rules(tx, agent).await?,
        person: person(tx, agent).await?,
        relationship: relationship(tx).await?,
    })
}

pub async fn rules(tx: &Transaction<'_>, agent: &AgentId) -> Result<String, StoreError> {
    let lines: Vec<String> = tx
        .query(RULES, &[&agent.as_str()])
        .await?
        .iter()
        .map(|r| format!("- {} ({})", one_line(r.get(0)), r.get::<_, &str>(1)))
        .collect();
    Ok(listed(&lines))
}

pub fn holds_rules(stored: &str, rules: &str) -> bool {
    let (want, pat) = if rules.is_empty() {
        (false, format!("\n\n{RULES_HEADING}\n"))
    } else {
        (true, format!("\n\n{rules}\n\n"))
    };
    stored.contains(&pat) == want
}

fn listed(lines: &[String]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let all = format!("{RULES_HEADING}\n{}", lines.join("\n"));
    if all.chars().count() <= RULES_CAP {
        return all;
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
    format!("{section}\n{}", left_out(lines.len() - kept))
}

fn left_out(count: usize) -> String {
    if count == 1 {
        "1 more fixed rule does not fit here and is not shown.".to_owned()
    } else {
        format!("{count} more fixed rules do not fit here and are not shown.")
    }
}

async fn person(tx: &Transaction<'_>, agent: &AgentId) -> Result<String, StoreError> {
    let marked = tx.query(MARKED, &[&agent.as_str()]).await?;
    let top = match &marked[..] {
        [] => Default::default(),
        [f] => own_file(f.get(0), f.get(1), f.get(2)),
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
    let mut pages = vec![SHARED_PAGE.to_owned()];
    pages.extend(marked.iter().map(|f| f.get::<_, String>(0)));
    card(tx, PERSON_HEADING, PERSON_CAP, top, &pages).await
}

async fn relationship(tx: &Transaction<'_>) -> Result<String, StoreError> {
    let Some(page) = tx.query_opt(OWN_PAGE, &[]).await? else {
        return Ok(String::new());
    };
    let slug: String = page.get(0);
    let top = compiled(page.get(1), &slug, RELATIONSHIP_COMPILED_CAP);
    card(tx, RELATIONSHIP_HEADING, RELATIONSHIP_CAP, top, &[slug]).await
}

fn own_file(slug: &str, text: &str, date: &str) -> (String, String) {
    let (shown, said) = compiled(text, slug, PERSON_COMPILED_CAP);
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
    let mut size = 0;
    let mut lines: Vec<&str> = newest
        .iter()
        .map(|r| r.get::<_, &str>(0))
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
