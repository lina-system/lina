//! Every numbered list an agent sends the person is kept as a notice of kind `list` (lina#7): its id, the conversation and
//! message it was sent in, and the to-do each number stands for. The person's numbered reply is written through that
//! record in one transaction, or nothing is written and the agent is told to ask which list was meant.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::numbered::{Mark, Numbered};
use crate::goals::{self, Answered, NewTodo, OpenTitle, OpenedBy, TodoId};
use crate::store::{AgentId, StoreError, Transaction};

const TITLE_CHARS: usize = 80;
/// Already read: the person has the list in the conversation, so the bell neither counts nor lists it.
const ADD: &str =
    "INSERT INTO talk.notices (notice_id, agent, kind, data, sentence, item_id, read_at)
    VALUES ($1, $2, 'list', $3, '', $4, now())";
/// Without the lists of a quiet routine, which the person never saw.
const KEPT: &str = "SELECT notice_id, data, at > coalesce((SELECT max(ts) FROM talk.messages
            WHERE conversation_id = $2 AND role = 'user' AND speaker = 'owner'), '-infinity')
    FROM talk.notices WHERE agent = $1 AND kind = 'list' AND data ->> 'conversation' = $2
        AND NOT EXISTS (SELECT FROM talk.turns AS t
            WHERE t.turn_id = (data ->> 'turn')::uuid AND talk.routine_hidden(t.turn_id, t.state))
    ORDER BY at DESC, notice_id";
const BUSY: &str = "SELECT EXISTS (SELECT FROM talk.turns WHERE conversation_id = $1 AND state IN ('queued', 'running'))";
const UPDATE: &str = "UPDATE talk.notices SET data = $2 WHERE notice_id = $1";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Line {
    n: u32,
    text: String,
    todo: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
struct Data {
    conversation: String,
    /// The uid of the bubble that shows the list, the id of its message in the history.
    message: String,
    turn: Uuid,
    title: String,
    items: Vec<Line>,
}

struct Kept {
    id: Uuid,
    data: Data,
    /// Sent after the person's last message, so they may not have answered it yet.
    fresh: bool,
}

impl Kept {
    fn called(&self, name: &str) -> bool {
        self.data.title.to_lowercase().contains(name)
    }

    fn holds(&self, marks: &[(u32, Mark)]) -> bool {
        marks
            .iter()
            .all(|(n, _)| self.data.items.iter().any(|line| line.n == *n))
    }
}

fn plain(text: &str) -> String {
    let text = text.replace("**", "").replace(['`', '\0'], "");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `1. text` or `1) text`, whatever its indent.
fn marker(line: &str) -> Option<(u32, &str)> {
    let line = line.trim_start();
    let end = line.find(|c: char| !c.is_ascii_digit())?;
    let text = line[end..].strip_prefix(['.', ')'])?;
    ((1..=9).contains(&end) && text.starts_with(char::is_whitespace))
        .then(|| Some((line[..end].parse().ok()?, text)))?
}

fn bullet(line: &str) -> bool {
    line.trim_start()
        .strip_prefix(['-', '*', '+'])
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn fence(line: &str) -> Option<&'static str> {
    let line = line.trim_start();
    ["```", "~~~"]
        .into_iter()
        .find(|mark| line.starts_with(mark))
}

enum Block {
    /// The number the next item shows.
    Numbers(u32),
    Bullets,
    Code(&'static str),
    Text,
}

type Items = Vec<(u32, String)>;

fn put(lists: &mut Vec<(String, Items)>, lead: &mut String, n: u32, text: &str) {
    let text = plain(text);
    let text = ["[ ] ", "[x] ", "[X] "]
        .iter()
        .find_map(|task| text.strip_prefix(task))
        .unwrap_or(&text);
    if text.is_empty() {
        return;
    }
    match lists.last_mut() {
        Some((_, items)) if lead.is_empty() && items.last().is_some_and(|(last, _)| *last < n) => {
            items.push((n, text.to_owned()));
        }
        _ => {
            let title = match std::mem::take(lead) {
                title if title.is_empty() => text.chars().take(TITLE_CHARS).collect(),
                title => title,
            };
            lists.push((title, vec![(n, text.to_owned())]));
        }
    }
}

/// The numbered lists of a message, each under the line before it, with the numbers the person sees: the app
/// (`app/src/markdown.tsx`) shows the first number of a block and counts on from it, over indented items too, whatever
/// numbers the agent wrote. A number that does not rise starts another list, and
/// so does a line of text in between. `lead` is the last line before the message, in the bubble above it.
fn read(message: &str, lead: &mut String) -> Vec<(String, Items)> {
    let mut lists = Vec::new();
    let (mut block, mut quoted) = (Block::Text, false);
    for line in message.lines() {
        let inner = line.trim_start().strip_prefix('>');
        if inner.is_some() != quoted && !matches!(block, Block::Code(_)) {
            (quoted, block) = (!quoted, Block::Text);
        }
        let line = inner
            .filter(|_| quoted)
            .map_or(line, |inner| inner.strip_prefix(' ').unwrap_or(inner));
        let indented = line.starts_with(char::is_whitespace);
        match &mut block {
            Block::Code(mark) => {
                if line.trim_start().starts_with(*mark) {
                    block = Block::Text;
                }
                continue;
            }
            Block::Numbers(next) => {
                let text = match marker(line) {
                    Some((_, text)) => Some(text),
                    None if indented && bullet(line) => Some(&line.trim_start()[1..]),
                    None => None,
                };
                if let Some(text) = text {
                    put(&mut lists, lead, *next, text);
                    *next += 1;
                    continue;
                }
                if indented && !line.trim().is_empty() {
                    continue;
                }
            }
            Block::Bullets => {
                if indented && !line.trim().is_empty() {
                    continue;
                }
            }
            Block::Text => {}
        }
        block = Block::Text;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(mark) = fence(line) {
            block = Block::Code(mark);
        } else if bullet(line) {
            block = Block::Bullets;
        } else if let Some((n, text)) = marker(line) {
            put(&mut lists, lead, n, text);
            block = Block::Numbers(n + 1);
        } else if line.starts_with("**")
            && let Some((n, text)) = marker(&line.replace("**", ""))
        {
            // Bold numbers are plain text to the app, so each shows as it is written.
            put(&mut lists, lead, n, text);
        } else {
            *lead = plain(line.trim_start_matches(['#', ' ']))
                .trim_end_matches(':')
                .chars()
                .take(TITLE_CHARS)
                .collect();
        }
    }
    lists
}

/// The open to-do a line names: the longest title the line starts with, with nothing but punctuation right after it, so
/// "Call the plumber" does not name a to-do "Call". Two to-dos of that title leave the line unbound
/// unless the agent keeps exactly one of them.
fn named(line: &str, open: &[OpenTitle]) -> Option<Uuid> {
    let line = line.to_lowercase();
    let found: Vec<(usize, &OpenTitle)> = open
        .iter()
        .filter_map(|title| {
            let what = plain(&title.what).to_lowercase();
            let rest = line.strip_prefix(&what).filter(|_| !what.is_empty())?;
            (!rest.trim_start().starts_with(char::is_alphanumeric)).then_some((what.len(), title))
        })
        .collect();
    let longest = found.iter().map(|(len, _)| *len).max()?;
    let same: Vec<&OpenTitle> = found
        .iter()
        .filter(|(len, _)| *len == longest)
        .map(|(_, title)| *title)
        .collect();
    let own: Vec<&OpenTitle> = same.iter().copied().filter(|t| t.own).collect();
    match (same.as_slice(), own.as_slice()) {
        ([one], _) | (_, [one]) => Some(one.todo.0),
        _ => None,
    }
}

/// Keeps the lists of an answer the agent just sent, given as its bubbles, each with its uid.
pub(crate) async fn sent(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn: Uuid,
    bubbles: Vec<(String, String)>,
) -> Result<(), StoreError> {
    let mut lead = String::new();
    let mut lists = Vec::new();
    for (message, text) in &bubbles {
        lists.extend(
            read(text, &mut lead)
                .into_iter()
                .map(|list| (message, list)),
        );
    }
    if lists.is_empty() {
        return Ok(());
    }
    let open = goals::todos_titled(tx, agent).await?;
    let place = goals::session::of_conversation(tx, conversation)
        .await?
        .map(|goal| goal.id.0);
    for (message, (title, items)) in lists {
        let data = json!(Data {
            conversation: conversation.to_string(),
            message: message.clone(),
            turn,
            title,
            items: items
                .into_iter()
                .map(|(n, text)| Line {
                    n,
                    todo: named(&text, &open),
                    text,
                })
                .collect(),
        });
        tx.execute(ADD, &[&Uuid::new_v4(), &agent.as_str(), &data, &place])
            .await?;
    }
    Ok(())
}

/// The answer a bubble is part of.
fn answer(message: &str) -> &str {
    message
        .rsplit_once(':')
        .map_or(message, |(answer, _)| answer)
}

/// Writes the person's numbered reply on the list it answers and returns what the turn is told of it, or `None` when the
/// conversation holds no list. Read before the reply's own row is stored.
pub(super) async fn heard(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    reply: &Numbered,
) -> Result<Option<String>, StoreError> {
    let mut lists: Vec<Kept> = Vec::new();
    for row in tx
        .query(KEPT, &[&agent.as_str(), &conversation.to_string()])
        .await?
    {
        lists.push(Kept {
            id: row.get(0),
            data: serde_json::from_value(row.get(1)).expect("a list notice holds its data"),
            fresh: row.get(2),
        });
    }
    if lists.is_empty() {
        return Ok(None);
    }
    if !reply.owner_device {
        return Ok(Some(
            "The person's numbers were not applied and nothing was changed: this message did not come from one of the \
             owner's devices. Say so in one line; they can check the items off on their list."
                .to_owned(),
        ));
    }
    let called = |list: &Kept| reply.named.as_deref().is_none_or(|name| list.called(name));
    let in_answer = |message: &str| -> Vec<usize> {
        (0..lists.len())
            .filter(|i| answer(&lists[*i].data.message) == answer(message) && called(&lists[*i]))
            .collect()
    };
    let mut could: Vec<usize> = match &reply.reply_to {
        Some(message) => (0..lists.len())
            .filter(|i| lists[*i].data.message == *message && called(&lists[*i]))
            .collect(),
        None => {
            let fresh: Vec<usize> = (0..lists.len())
                .filter(|i| lists[*i].fresh && called(&lists[*i]))
                .collect();
            match lists.iter().find(|list| called(list)) {
                Some(newest) if fresh.is_empty() => in_answer(&newest.data.message),
                _ => fresh,
            }
        }
    };
    // A turn still writing may have shown a list that is not kept yet, so a bare number is not matched to an older one.
    let unseen = reply.reply_to.is_none()
        && reply.named.is_none()
        && tx
            .query_one(BUSY, &[&conversation])
            .await?
            .get::<_, bool>(0);
    let fits: Vec<usize> = could
        .iter()
        .copied()
        .filter(|i| lists[*i].holds(&reply.marks))
        .collect();
    let ([one], false) = (fits.as_slice(), unseen) else {
        if !fits.is_empty() {
            could = fits;
        } else if could.is_empty() {
            could = in_answer(&lists[0].data.message);
        }
        let titles: Vec<String> = could
            .iter()
            .map(|i| format!("\"{}\"", lists[*i].data.title))
            .collect();
        return Ok(Some(format!(
            "The person's numbers do not point into exactly one list, so nothing was changed. Lists they may mean: {}. \
             Ask in one line which list they mean, and change nothing for these numbers yourself. They can answer with \
             the list's name before the numbers, as in \"{}: 1 done\".",
            if titles.is_empty() {
                "none by that name".to_owned()
            } else {
                titles.join(", ")
            },
            could.first().map_or("Morning", |i| &lists[*i].data.title),
        )));
    };
    let list = lists.swap_remove(*one);
    write(tx, agent, list, &reply.marks).await.map(Some)
}

async fn write(
    tx: &Transaction<'_>,
    agent: &AgentId,
    mut list: Kept,
    marks: &[(u32, Mark)],
) -> Result<String, StoreError> {
    let tomorrow = goals::tomorrow(tx, agent).await?;
    let mut told = format!(
        "The core applied the person's numbers to your list \"{}\":",
        list.data.title
    );
    for (n, mark) in marks {
        let line = list
            .data
            .items
            .iter_mut()
            .find(|line| line.n == *n)
            .expect("the list holds every number of the reply");
        let what = match line.todo {
            Some(todo) => kept(tx, TodoId(todo), *mark, tomorrow).await?,
            None => match mark {
                Mark::Add | Mark::Tomorrow => {
                    let due = (*mark == Mark::Tomorrow).then_some(tomorrow);
                    line.todo = open(tx, agent, &line.text, due).await?.map(|todo| todo.0);
                    if due.is_some() {
                        "added, due tomorrow"
                    } else {
                        "added"
                    }
                }
                Mark::Done | Mark::Drop | Mark::NotMine => {
                    "no open to-do has this text, so nothing was added or closed"
                }
            },
        };
        told.push_str(&format!("\n- {n} \"{}\": {what}", line.text));
    }
    let data: Value = json!(list.data);
    tx.execute(UPDATE, &[&list.id, &data]).await?;
    told.push_str(&format!(
        "\nAnswer with one line in the person's language, \"list {}: \" and what changed, and change nothing more for \
         these numbers.",
        list.data.title
    ));
    Ok(told)
}

async fn kept(
    tx: &Transaction<'_>,
    todo: TodoId,
    mark: Mark,
    tomorrow: NaiveDate,
) -> Result<&'static str, StoreError> {
    let (words, said) = match mark {
        Mark::Done => ("", "done"),
        Mark::Drop => ("dropped", "dropped"),
        Mark::NotMine => ("not mine", "closed, not theirs"),
        Mark::Add => return Ok("already on their list, so nothing was added"),
        Mark::Tomorrow => {
            return Ok(match goals::todo_defer(tx, todo, tomorrow).await? {
                true => "due tomorrow",
                false => "not an open to-do that can be moved, so nothing was changed",
            });
        }
    };
    Ok(match goals::todo_check_off(tx, todo, words).await? {
        Answered::Ended(_) => said,
        Answered::NotOpen => "already ended, so nothing was changed",
        _ => "it ends only on its own card, so nothing was changed",
    })
}

async fn open(
    tx: &Transaction<'_>,
    agent: &AgentId,
    what: &str,
    due: Option<NaiveDate>,
) -> Result<Option<TodoId>, StoreError> {
    let new = NewTodo {
        goal: None,
        task: None,
        what,
        why: "",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Person,
    };
    goals::todo_open(tx, agent, new).await
}

#[cfg(test)]
mod tests {
    use super::{OpenTitle, TodoId, Uuid, named, read};

    #[test]
    fn a_list_keeps_the_numbers_the_person_sees() {
        let list = |title: &str, items: &[(u32, &str)]| {
            let items = items.iter().map(|(n, t)| (*n, (*t).to_owned()));
            (title.to_owned(), items.collect::<Vec<_>>())
        };
        for (message, expected) in [
            (
                "## **Morning**:\n1. **Call** the plumber (Friday)\n   by phone\n\n2) Pay\n\n```\n1. code\n```\n\
                 Evening\n1. Water\n\nIn 2026. we moved",
                vec![
                    list("Morning", &[(1, "Call the plumber (Friday)"), (2, "Pay")]),
                    list("Evening", &[(1, "Water")]),
                ],
            ),
            (
                "Morning:\n1. Call\n\n2. Pay\n\nEvening:\n3. Water",
                vec![
                    list("Morning", &[(1, "Call"), (2, "Pay")]),
                    list("Evening", &[(3, "Water")]),
                ],
            ),
            (
                "Today:\n1. Call\n> 1. Pay\n> 1. Water",
                vec![
                    list("Today", &[(1, "Call")]),
                    list("Pay", &[(1, "Pay"), (2, "Water")]),
                ],
            ),
            (
                "Today:\n1. Call\n3. Pay\n4. Water",
                vec![list("Today", &[(1, "Call"), (2, "Pay"), (3, "Water")])],
            ),
            (
                "Today:\n1. Call\n1. Pay\n   - by card\n1. Water",
                vec![list(
                    "Today",
                    &[(1, "Call"), (2, "Pay"), (3, "by card"), (4, "Water")],
                )],
            ),
            (
                "Today:\n- Call\n  1. first\n**4.** Pay\n**6. Water**",
                vec![list("Today", &[(4, "Pay"), (6, "Water")])],
            ),
        ] {
            assert_eq!(read(message, &mut String::new()), expected, "{message}");
        }
    }

    #[test]
    fn a_line_names_one_to_do_or_none() {
        let title = |what: &str, own| OpenTitle {
            todo: TodoId(Uuid::new_v4()),
            what: what.to_owned(),
            own,
        };
        let open = [
            title("Call", true),
            title("Call the plumber", false),
            title("Pay", false),
            title("Pay", false),
        ];
        assert_eq!(
            named("Call the plumber (Friday)", &open),
            Some(open[1].todo.0)
        );
        assert_eq!(named("Callers list", &open), None);
        assert_eq!(named("Call the bank", &open), None);
        assert_eq!(named("Pay", &open), None);
    }
}
