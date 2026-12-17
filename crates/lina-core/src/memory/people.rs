//! Linking proposals (lina#1845): propose, answer, and split channel account links.

use deadpool_postgres::ClientWrapper;

use super::keep::channels::LOCK;
use crate::goals::{self, EndedBy, NewTodo, OpenedBy, Revision};
use crate::permissions::redact;
use crate::store::{AgentId, StoreError, Transaction};

#[derive(Debug, thiserror::Error)]
pub enum PeopleError {
    #[error("no open linking to-do holds the pair {0}")]
    NoPair(i32),
    #[error(
        "the pair {0} would put two accounts answered as different people under one person; answer it different or later"
    )]
    Apart(i32),
    #[error("the account {account} of channel {channel} is linked to no person")]
    NoLink { channel: String, account: String },
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
}

const ONCE_KEY: &str = "linking";
const WHAT: &str = "Which of these accounts are the same person?";
const CLEAR: &str = "DELETE FROM memory.link_proposals";
/// Window ends at newest stored message (not now()) so late exports propose what they would have on the day.
const PROPOSE: &str = "WITH since AS (SELECT max(ts) - interval '90 days' AS ts FROM memory.channel_messages),
     talked AS (
         SELECT m.sender AS account_id, count(*) AS n, max(m.ts) AS last
         FROM memory.channel_messages AS m
         JOIN memory.channel_rooms AS r ON r.room_id = m.room_id
         WHERE m.ts >= (SELECT ts FROM since)
             AND EXISTS (SELECT FROM memory.channel_messages AS own WHERE own.room_id = m.room_id
                         AND own.sender = r.account_id AND own.ts >= (SELECT ts FROM since))
         GROUP BY m.sender
     ),
     pairs AS (
         SELECT DISTINCT least(a.account_id, b.account_id) AS account_a,
             greatest(a.account_id, b.account_id) AS account_b
         FROM talked AS t
         JOIN memory.channel_accounts AS a ON a.account_id = t.account_id
         JOIN memory.channel_accounts AS b ON b.account_id <> a.account_id
             AND (nullif(a.phone, '') = nullif(b.phone, '') OR nullif(a.mail, '') = nullif(b.mail, '')
                  OR nullif(a.name, '') = nullif(b.name, ''))
         WHERE a.read_since IS NULL AND b.read_since IS NULL
     )
     INSERT INTO memory.link_proposals (n, account_a, account_b, evidence)
     SELECT row_number() OVER (ORDER BY answer.at NULLS FIRST, coalesce(ta.n, 0) + coalesce(tb.n, 0) DESC,
                                   greatest(ta.last, tb.last) DESC, p.account_a, p.account_b),
         p.account_a, p.account_b,
         jsonb_strip_nulls(jsonb_build_object(
             'phone', CASE WHEN nullif(a.phone, '') = b.phone THEN a.phone END,
             'mail', CASE WHEN nullif(a.mail, '') = b.mail THEN a.mail END,
             'name', CASE WHEN nullif(a.name, '') = b.name THEN a.name END))
     FROM pairs AS p
     JOIN memory.channel_accounts AS a ON a.account_id = p.account_a
     JOIN memory.channel_accounts AS b ON b.account_id = p.account_b
     LEFT JOIN talked AS ta ON ta.account_id = p.account_a
     LEFT JOIN talked AS tb ON tb.account_id = p.account_b
     LEFT JOIN memory.link_answers AS answer ON answer.account_a = p.account_a AND answer.account_b = p.account_b
     WHERE answer.answer IS DISTINCT FROM 'different'
         AND NOT (EXISTS (SELECT FROM memory.person_links AS l WHERE l.account_id = p.account_a)
                  AND EXISTS (SELECT FROM memory.person_links AS l WHERE l.account_id = p.account_b))
     ORDER BY 1
     LIMIT 20";
const MATERIAL: &str =
    "SELECT string_agg(p.n || '. ' || coalesce(nullif(a.name, ''), a.key) || ' (' || a.channel
         || ') / ' || coalesce(nullif(b.name, ''), b.key) || ' (' || b.channel || '): '
         || concat_ws(', ', 'phone ' || (p.evidence->>'phone'), 'mail ' || (p.evidence->>'mail'),
                      'name ' || (p.evidence->>'name')),
         E'\\n' ORDER BY p.n)
     FROM memory.link_proposals AS p
     JOIN memory.channel_accounts AS a ON a.account_id = p.account_a
     JOIN memory.channel_accounts AS b ON b.account_id = p.account_b";
const TAKE: &str = "DELETE FROM memory.link_proposals WHERE n = $1 RETURNING account_a, account_b";
const ANSWER: &str =
    "INSERT INTO memory.link_answers (account_a, account_b, answer) VALUES ($1, $2, $3)
     ON CONFLICT (account_a, account_b) DO UPDATE SET answer = EXCLUDED.answer, at = EXCLUDED.at";
const FORGET_ANSWER: &str =
    "DELETE FROM memory.link_answers WHERE account_a = $1 AND account_b = $2";
const APART_ALREADY: &str = "WITH side_a AS (
         SELECT $1::bigint AS account_id
         UNION SELECT l.account_id FROM memory.person_links AS l JOIN memory.person_links AS mine USING (person_id)
               WHERE mine.account_id = $1),
     side_b AS (
         SELECT $2::bigint AS account_id
         UNION SELECT l.account_id FROM memory.person_links AS l JOIN memory.person_links AS mine USING (person_id)
               WHERE mine.account_id = $2)
     SELECT EXISTS (
         SELECT FROM memory.link_answers AS r, side_a AS x, side_b AS y
         WHERE r.answer = 'different' AND r.account_a = least(x.account_id, y.account_id)
             AND r.account_b = greatest(x.account_id, y.account_id))";
const SETTLED: &str = "DELETE FROM memory.link_proposals AS p USING memory.person_links AS la, memory.person_links AS lb
     WHERE la.account_id = p.account_a AND lb.account_id = p.account_b AND la.person_id = lb.person_id";
const PERSON: &str = "SELECT person_id FROM memory.person_links WHERE account_id = $1";
const NEW_PERSON: &str = "INSERT INTO memory.people (name)
     SELECT coalesce(nullif(name, ''), key) FROM memory.channel_accounts WHERE account_id = $1
     RETURNING person_id";
const LINK: &str = "INSERT INTO memory.person_links (account_id, person_id) VALUES ($1, $2)";
const MOVE: &str = "UPDATE memory.person_links SET person_id = $1 WHERE person_id = $2";
const JOIN: &str = "INSERT INTO memory.people_joined (person_id, kept) VALUES ($2, $1)";
const JOINED_BEFORE: &str = "UPDATE memory.people_joined SET kept = $1 WHERE kept = $2";
const PAGES: &str = "UPDATE memory.pages SET roster_person = $1 WHERE roster_person = $2";
const DROP_PERSON: &str = "DELETE FROM memory.people WHERE person_id = $1";
const LINKED: &str = "SELECT l.account_id, l.person_id FROM memory.person_links AS l
     JOIN memory.channel_accounts AS a ON a.account_id = l.account_id
     WHERE a.channel = $1 AND a.key = $2";
/// Drops any conclusion that cited both the split account and another account of the same person,
/// and stales the compiled truth of any page that held one.
const DROP_CROSS_LINES: &str = "WITH other AS (
         SELECT account_id FROM memory.person_links WHERE person_id = $2 AND account_id <> $1
     ), cited AS (
         SELECT s.line_id, m.sender
         FROM memory.line_channel_sources AS s
         JOIN memory.channel_messages AS m USING (message_id)
         UNION ALL
         SELECT l.line_id, m.sender
         FROM memory.lines AS l
         JOIN memory.channel_messages AS m ON m.message_id = l.confirmed_by_channel
         WHERE l.confirmed_by_channel IS NOT NULL
     ), doomed AS (
         SELECT c1.line_id
         FROM cited AS c1
         WHERE c1.sender = $1
             AND EXISTS (SELECT 1 FROM cited AS c2 JOIN other ON other.account_id = c2.sender
                         WHERE c2.line_id = c1.line_id)
     ), gone AS (
         DELETE FROM memory.lines WHERE line_id IN (SELECT line_id FROM doomed)
         RETURNING page_slug
     )
     SELECT memory.stale_compiled(page_slug)
     FROM (SELECT DISTINCT page_slug FROM gone WHERE page_slug IS NOT NULL) AS pages";
const APART: &str = "INSERT INTO memory.link_answers (account_a, account_b, answer)
     SELECT least($1, l.account_id), greatest($1, l.account_id), 'different' FROM memory.person_links AS l
     WHERE l.person_id = $2 AND l.account_id <> $1
     ON CONFLICT (account_a, account_b) DO UPDATE SET answer = EXCLUDED.answer, at = EXCLUDED.at";
const UNLINK: &str = "DELETE FROM memory.person_links WHERE account_id = $1";
/// A person with <2 links is no longer a merged person; cascade drops its remaining link.
const DROP_LONE: &str = "DELETE FROM memory.people
     WHERE person_id = $1 AND (SELECT count(*) FROM memory.person_links WHERE person_id = $1) < 2";
const RENAME: &str = "UPDATE memory.people SET name = (
         SELECT coalesce(nullif(a.name, ''), a.key) FROM memory.person_links AS l
         JOIN memory.channel_accounts AS a ON a.account_id = l.account_id
         WHERE l.person_id = $1 ORDER BY l.confirmed_at, l.account_id LIMIT 1)
     WHERE person_id = $1";

#[derive(Clone, Copy)]
pub enum Answer {
    Same,
    Different,
    Later,
}

impl Answer {
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "same" => Some(Self::Same),
            "different" => Some(Self::Different),
            "later" => Some(Self::Later),
            _ => None,
        }
    }
}

async fn locked(owner: &mut ClientWrapper) -> Result<Transaction<'_>, PeopleError> {
    let tx = owner.transaction().await?;
    tx.execute(LOCK, &[]).await?;
    Ok(tx)
}

pub async fn propose(owner: &mut ClientWrapper) -> Result<(), PeopleError> {
    let tx = locked(owner).await?;
    let Some(keeper) = goals::person(&tx).await?.lina_agent else {
        return Ok(());
    };
    if !goals::todos_raised(&tx, ONCE_KEY).await?.is_empty() {
        return Ok(());
    }
    tx.execute(CLEAR, &[]).await?;
    tx.execute(PROPOSE, &[]).await?;
    if let Some(material) = material(&tx).await? {
        let new = NewTodo {
            goal: None,
            task: None,
            what: WHAT,
            why: "",
            recommend: "",
            material: &material,
            once_key: Some(ONCE_KEY),
            options: &[],
            due: None,
            judgement: false,
            held: true,
            opened_by: OpenedBy::Agent,
        };
        goals::todo_open(&tx, &AgentId::new(keeper), new).await?;
    }
    Ok(tx.commit().await?)
}

pub async fn answer(
    owner: &mut ClientWrapper,
    pair: i32,
    answer: Answer,
) -> Result<(), PeopleError> {
    let tx = locked(owner).await?;
    let Some(row) = tx.query_opt(TAKE, &[&pair]).await? else {
        return Err(PeopleError::NoPair(pair));
    };
    let (a, b): (i64, i64) = (row.get(0), row.get(1));
    let said = match answer {
        Answer::Same => {
            if tx.query_one(APART_ALREADY, &[&a, &b]).await?.get(0) {
                return Err(PeopleError::Apart(pair));
            }
            same(&tx, a, b).await?;
            tx.execute(SETTLED, &[]).await?;
            "the same person"
        }
        Answer::Different => {
            tx.execute(ANSWER, &[&a, &b, &"different"]).await?;
            "different people"
        }
        Answer::Later => {
            tx.execute(ANSWER, &[&a, &b, &"later"]).await?;
            "not now"
        }
    };
    if let Some(&todo) = goals::todos_raised(&tx, ONCE_KEY).await?.first() {
        match material(&tx).await? {
            Some(material) => {
                let rev = Revision {
                    what: WHAT,
                    why: "",
                    recommend: "",
                    material: &material,
                    options: &[],
                };
                goals::todo_revise(&tx, todo, rev).await?;
            }
            None => {
                goals::todo_close(&tx, todo, None, EndedBy::Person, None).await?;
            }
        }
    }
    tx.commit().await?;
    println!("lina-core: pair {pair}: {said}");
    Ok(())
}

pub async fn split(
    owner: &mut ClientWrapper,
    channel: &str,
    account: &str,
) -> Result<(), PeopleError> {
    let [channel, account] = [channel, account].map(redact::stored);
    let tx = locked(owner).await?;
    let Some(row) = tx.query_opt(LINKED, &[&channel, &account]).await? else {
        return Err(PeopleError::NoLink { channel, account });
    };
    let (id, person): (i64, i64) = (row.get(0), row.get(1));
    tx.query(DROP_CROSS_LINES, &[&id, &person]).await?;
    tx.execute(APART, &[&id, &person]).await?;
    tx.execute(UNLINK, &[&id]).await?;
    if tx.execute(DROP_LONE, &[&person]).await? == 0 {
        tx.execute(RENAME, &[&person]).await?;
    }
    tx.commit().await?;
    println!("lina-core: split the account from its person");
    Ok(())
}

async fn material(tx: &Transaction<'_>) -> Result<Option<String>, PeopleError> {
    Ok(tx.query_one(MATERIAL, &[]).await?.get(0))
}

async fn same(tx: &Transaction<'_>, a: i64, b: i64) -> Result<(), PeopleError> {
    let person_of = async |account: i64| {
        let row = tx.query_opt(PERSON, &[&account]).await?;
        Ok::<_, PeopleError>(row.map(|r| r.get::<_, i64>(0)))
    };
    match (person_of(a).await?, person_of(b).await?) {
        (None, None) => {
            let person: i64 = tx.query_one(NEW_PERSON, &[&a]).await?.get(0);
            tx.execute(LINK, &[&a, &person]).await?;
            tx.execute(LINK, &[&b, &person]).await?;
        }
        (Some(person), None) => {
            tx.execute(LINK, &[&b, &person]).await?;
        }
        (None, Some(person)) => {
            tx.execute(LINK, &[&a, &person]).await?;
        }
        (Some(p), Some(q)) if p != q => {
            let (kept, joined) = (p.min(q), p.max(q));
            for stmt in [JOIN, JOINED_BEFORE, MOVE, PAGES] {
                tx.execute(stmt, &[&kept, &joined]).await?;
            }
            tx.execute(DROP_PERSON, &[&joined]).await?;
        }
        (Some(_), Some(_)) => {}
    }
    tx.execute(FORGET_ANSWER, &[&a, &b]).await?;
    Ok(())
}
