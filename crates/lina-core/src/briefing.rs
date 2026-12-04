//! The briefing a stored system prompt carries (docs/design/memory-briefing.md): the person's fixed rules, the person
//! card and the agent's card about the person. Each part is rendered whole, or is empty, and is read in the caller's
//! transaction scoped to the agent, so row security decides what the agent may see. Places and filter rules are not
//! rendered: the core has neither yet.

use crate::store::{AgentId, StoreError, Transaction};

/// The caps, in characters: of each part, and of the compiled text a card may give of its part.
const RULES_CAP: usize = 4_000;
const PERSON_CAP: usize = 6_000;
const PERSON_COMPILED_CAP: usize = 4_500;
const RELATIONSHIP_CAP: usize = 2_000;
const RELATIONSHIP_COMPILED_CAP: usize = 1_200;

/// The shortest a rendered line can be, so no read takes more lines than a card could hold.
const SHORTEST_LINE: usize = 20;

const RULES_HEADING: &str = "## The person's fixed rules";
const PERSON_HEADING: &str = "## The person card";
const RELATIONSHIP_HEADING: &str = "## Your card about the person";

/// The briefing's first line, before its parts when any is rendered. It counts against no part's cap.
const OPENING: &str = "The person's fixed rules and the cards below are as they were when this prompt was last written. \
What they say you may state without looking it up; newer lines are found with `search`.";

/// The active rules of conduct the agent may read, the ones for all agents first, each with its date in the time zone
/// of agent `$1`.
const RULES: &str = "SELECT statement,
        to_char(said_at AT TIME ZONE (SELECT timezone FROM memory.agents WHERE agent_id = $1), 'YYYY-MM-DD')
    FROM memory.standing_rules
    WHERE kind = 'conduct' AND status = 'active' AND scope IN ('all', 'agent')
    ORDER BY scope <> 'all', said_at, rule_id";

/// The page files the person marked as theirs, each with the date its text was written in the time zone of agent `$1`.
const MARKED: &str = "SELECT slug, compiled_truth,
        to_char(compiled_at AT TIME ZONE (SELECT timezone FROM memory.agents WHERE agent_id = $1), 'YYYY-MM-DD')
    FROM brain.pages
    WHERE type = 'person' AND marked_person = 'owner' AND path IS NOT NULL
    ORDER BY slug";

/// The agent's own page about the person: row security shows no other agent's private page.
const OWN_PAGE: &str =
    "SELECT slug, compiled_truth FROM brain.pages WHERE person = 'owner' AND agent_id <> '*'";

/// The newest `$3` lines of the pages `$1` that a card may show: no external one unless confirmed, and none that the
/// text `$2` the card already shows says.
const LINES: &str = "SELECT '[line:' || line_id || '] ' || at || ' ' || grade || ' ' || text
    FROM brain.lines
    WHERE page_slug = ANY ($1)
        AND (grade IN ('owner', 'agent') OR grade = 'external' AND confirmed_by IS NOT NULL)
        AND strpos(memory.fold($2), memory.fold(text)) = 0
    ORDER BY at DESC, line_id DESC
    LIMIT $3";

/// The page every agent reads about the person.
const SHARED_PAGE: &str = "person:owner";

/// The briefing's parts, each the section the prompt carries, or empty.
#[derive(Default)]
pub struct Briefing {
    rules: String,
    person: String,
    relationship: String,
}

impl Briefing {
    /// The opening line and the parts in the order the prompt carries them; nothing when no part is rendered.
    pub fn sections(&self) -> Vec<&str> {
        let parts = [&self.rules, &self.person, &self.relationship];
        if parts.iter().all(|part| part.is_empty()) {
            return Vec::new();
        }
        [OPENING]
            .into_iter()
            .chain(parts.map(String::as_str))
            .collect()
    }
}

/// What a card shows above its lines, and the page text in it, which no line repeats.
#[derive(Default)]
struct Top {
    shown: String,
    said: String,
}

pub async fn render(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Briefing, StoreError> {
    Ok(Briefing {
        rules: rules(transaction, agent).await?,
        person: person(transaction, agent).await?,
        relationship: relationship(transaction).await?,
    })
}

/// The fixed rules' section.
pub async fn rules(transaction: &Transaction<'_>, agent: &AgentId) -> Result<String, StoreError> {
    let rows = transaction.query(RULES, &[&agent.as_str()]).await?;
    let lines: Vec<String> = rows
        .iter()
        .map(|row| rule(row.get(0), row.get(1)))
        .collect();
    Ok(listed(&lines))
}

/// Whether the stored prompt holds the fixed rules' section as `rules` renders it now.
pub fn holds_rules(stored: &str, rules: &str) -> bool {
    if rules.is_empty() {
        !stored.contains(&format!("\n\n{RULES_HEADING}\n"))
    } else {
        stored.contains(&format!("\n\n{rules}\n\n"))
    }
}

/// One rule on one line, so the section never holds a blank line.
fn rule(statement: &str, date: &str) -> String {
    let words = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("- {words} ({date})")
}

/// The rules under their heading: all of them, or the first that fit whole and how many are left out.
fn listed(lines: &[String]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let all = format!("{RULES_HEADING}\n{}", lines.join("\n"));
    if all.chars().count() <= RULES_CAP {
        return all;
    }
    // Room is kept for the longest count the last line could give.
    let room = RULES_CAP - left_out(lines.len()).chars().count() - 1;
    let mut section = RULES_HEADING.to_owned();
    let mut size = section.chars().count();
    let mut kept = 0;
    for line in lines {
        size += 1 + line.chars().count();
        if size > room {
            break;
        }
        section = format!("{section}\n{line}");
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

/// The person card: the one file the person marked as theirs, or with several their names, then the newest lines of the
/// person's shared page and of those files.
async fn person(transaction: &Transaction<'_>, agent: &AgentId) -> Result<String, StoreError> {
    let marked = transaction.query(MARKED, &[&agent.as_str()]).await?;
    let top = match &marked[..] {
        [] => Top::default(),
        [file] => own_file(file.get(0), file.get(1), file.get(2)),
        files => Top {
            shown: several(files.iter().map(|file| file.get(0))),
            said: String::new(),
        },
    };
    let mut pages = vec![SHARED_PAGE.to_owned()];
    pages.extend(marked.iter().map(|file| file.get::<_, String>(0)));
    card(transaction, PERSON_HEADING, PERSON_CAP, top, &pages).await
}

/// The agent's own page about the person: its text, then its lines.
async fn relationship(transaction: &Transaction<'_>) -> Result<String, StoreError> {
    let Some(page) = transaction.query_opt(OWN_PAGE, &[]).await? else {
        return Ok(String::new());
    };
    let slug: String = page.get(0);
    let (shown, said) = compiled(page.get(1), &slug, RELATIONSHIP_COMPILED_CAP);
    let top = Top { shown, said };
    card(
        transaction,
        RELATIONSHIP_HEADING,
        RELATIONSHIP_CAP,
        top,
        &[slug],
    )
    .await
}

fn own_file(slug: &str, text: &str, date: &str) -> Top {
    let (shown, said) = compiled(text, slug, PERSON_COMPILED_CAP);
    if shown.is_empty() {
        return Top::default();
    }
    Top {
        shown: format!(
            "The person's own file, page:{slug}, as written on {date}. A dated line below that is newer than the file \
             wins over it.\n\n{shown}"
        ),
        said,
    }
}

fn several<'a>(slugs: impl Iterator<Item = &'a str>) -> String {
    let names = slugs
        .map(|slug| format!("page:{slug}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("More than one file is marked as the person's own, so none is shown here: {names}.")
}

/// A page's compiled text as a card shows it, and how much of that is the page's own words. A text over `cap`
/// characters keeps the whole lines that fit and ends with the page's ref.
fn compiled(text: &str, slug: &str, cap: usize) -> (String, String) {
    let text = text.trim();
    if text.chars().count() <= cap {
        return (text.to_owned(), text.to_owned());
    }
    let rest = format!("The rest is in page:{slug}.");
    let room = cap.saturating_sub(rest.chars().count() + 1);
    // One character more than the room, so a line that ends exactly at it is kept.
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

/// A card under `heading`: what is above the lines, then the newest lines of `pages` that fit in the rest of `cap`,
/// oldest first. Empty when it would hold neither.
async fn card(
    transaction: &Transaction<'_>,
    heading: &str,
    cap: usize,
    top: Top,
    pages: &[String],
) -> Result<String, StoreError> {
    let above = if top.shown.is_empty() {
        heading.to_owned()
    } else {
        format!("{heading}\n{}", top.shown)
    };
    // The blank line before the lines takes two characters.
    let room = cap.saturating_sub(above.chars().count() + 2);
    let limit = i64::try_from(room / SHORTEST_LINE).unwrap_or(i64::MAX);
    let newest = transaction
        .query(LINES, &[&pages, &top.said, &limit])
        .await?;
    let lines = fitting(newest.iter().map(|row| row.get(0)), room);
    Ok(match (lines.is_empty(), top.shown.is_empty()) {
        (true, true) => String::new(),
        (true, false) => above,
        (false, _) => format!("{above}\n\n{}", lines.join("\n")),
    })
}

/// The lines of `newest`, newest first, up to the first that does not fit in `room` characters, oldest first.
fn fitting<'a>(newest: impl Iterator<Item = &'a str>, room: usize) -> Vec<&'a str> {
    let mut size = 0;
    let mut lines: Vec<&str> = newest
        .take_while(|line| {
            // Each line after the first takes a line break too.
            size += line.chars().count() + usize::from(size > 0);
            size <= room
        })
        .collect();
    lines.reverse();
    lines
}
