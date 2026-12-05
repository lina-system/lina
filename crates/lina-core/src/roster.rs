//! Linking proposals (lina#1845). After an intake, `lina-core keep channels` proposes up to twenty pairs of accounts
//! that share a phone, a mail or a name, on one held linking to-do of the person's; nothing is linked until the person
//! says so. `lina-core roster answer <pair> same|different|later` takes the answer to one pair of that to-do, and
//! `lina-core roster split <channel> <account>` takes an account out of its person, leaving nothing that says the
//! merge happened.

use deadpool_postgres::ClientWrapper;
use lina_core::store::{AgentId, Transaction};
use lina_core::work::{self, EndedBy, NewTodo, OpenedBy, Revision};

use crate::Error;
use crate::keep::channels::LOCK;
use crate::keep::mask;

/// The linking to-do's once_key, so the person has at most one open.
const ONCE_KEY: &str = "linking";
const WHAT: &str = "Which of these accounts are the same person?";

/// Pairs left by a to-do the person ended as a whole go as if answered not now.
const CLEAR: &str = "DELETE FROM roster.proposals";
/// The candidate pairs, numbered. The recent window ends at the newest stored message, not now(), so an export read
/// late proposes what it would have proposed on the day. An account talked when it wrote inside the window in a room
/// the person's own account wrote in inside the window too; at least one side of a pair talked, so the join starts
/// there and never compares every account with every other.
const PROPOSE: &str = "WITH since AS (SELECT max(ts) - interval '90 days' AS ts FROM channel.messages),
     talked AS (
         SELECT m.sender AS account_id, count(*) AS n, max(m.ts) AS last
         FROM channel.messages AS m
         JOIN channel.rooms AS r ON r.room_id = m.room_id
         WHERE m.ts >= (SELECT ts FROM since)
             AND EXISTS (SELECT FROM channel.messages AS own WHERE own.room_id = m.room_id
                         AND own.sender = r.account_id AND own.ts >= (SELECT ts FROM since))
         GROUP BY m.sender
     ),
     pairs AS (
         SELECT DISTINCT least(a.account_id, b.account_id) AS account_a,
             greatest(a.account_id, b.account_id) AS account_b
         FROM talked AS t
         JOIN channel.accounts AS a ON a.account_id = t.account_id
         JOIN channel.accounts AS b ON b.account_id <> a.account_id
             AND (nullif(a.phone, '') = nullif(b.phone, '') OR nullif(a.mail, '') = nullif(b.mail, '')
                  OR nullif(a.name, '') = nullif(b.name, ''))
         WHERE a.read_since IS NULL AND b.read_since IS NULL
     )
     INSERT INTO roster.proposals (n, account_a, account_b, evidence)
     SELECT row_number() OVER (ORDER BY answer.at NULLS FIRST, coalesce(ta.n, 0) + coalesce(tb.n, 0) DESC,
                                   greatest(ta.last, tb.last) DESC, p.account_a, p.account_b),
         p.account_a, p.account_b,
         jsonb_strip_nulls(jsonb_build_object(
             'phone', CASE WHEN nullif(a.phone, '') = b.phone THEN a.phone END,
             'mail', CASE WHEN nullif(a.mail, '') = b.mail THEN a.mail END,
             'name', CASE WHEN nullif(a.name, '') = b.name THEN a.name END))
     FROM pairs AS p
     JOIN channel.accounts AS a ON a.account_id = p.account_a
     JOIN channel.accounts AS b ON b.account_id = p.account_b
     LEFT JOIN talked AS ta ON ta.account_id = p.account_a
     LEFT JOIN talked AS tb ON tb.account_id = p.account_b
     LEFT JOIN roster.answers AS answer ON answer.account_a = p.account_a AND answer.account_b = p.account_b
     WHERE answer.answer IS DISTINCT FROM 'different'
         AND NOT (EXISTS (SELECT FROM roster.links AS l WHERE l.account_id = p.account_a)
                  AND EXISTS (SELECT FROM roster.links AS l WHERE l.account_id = p.account_b))
     ORDER BY 1
     LIMIT 20";
/// The to-do's material, one line a pair, or NULL with no pair left. It reaches a screen: data and short labels only.
const MATERIAL: &str =
    "SELECT string_agg(p.n || '. ' || coalesce(nullif(a.name, ''), a.key) || ' (' || a.channel
         || ') / ' || coalesce(nullif(b.name, ''), b.key) || ' (' || b.channel || '): '
         || concat_ws(', ', 'phone ' || (p.evidence->>'phone'), 'mail ' || (p.evidence->>'mail'),
                      'name ' || (p.evidence->>'name')),
         E'\\n' ORDER BY p.n)
     FROM roster.proposals AS p
     JOIN channel.accounts AS a ON a.account_id = p.account_a
     JOIN channel.accounts AS b ON b.account_id = p.account_b";
/// An answered pair leaves the to-do whatever the answer, so no row records a merge.
const TAKE: &str = "DELETE FROM roster.proposals WHERE n = $1 RETURNING account_a, account_b";
const ANSWER: &str = "INSERT INTO roster.answers (account_a, account_b, answer) VALUES ($1, $2, $3)
     ON CONFLICT (account_a, account_b) DO UPDATE SET answer = EXCLUDED.answer, at = EXCLUDED.at";
const FORGET_ANSWER: &str = "DELETE FROM roster.answers WHERE account_a = $1 AND account_b = $2";
/// Whether one person for accounts $1 and $2 would hold two accounts the person answered are different people: each
/// side is its account and every account already linked to that account's person.
const APART_ALREADY: &str = "WITH side_a AS (
         SELECT $1::bigint AS account_id
         UNION SELECT l.account_id FROM roster.links AS l JOIN roster.links AS mine USING (person_id)
               WHERE mine.account_id = $1),
     side_b AS (
         SELECT $2::bigint AS account_id
         UNION SELECT l.account_id FROM roster.links AS l JOIN roster.links AS mine USING (person_id)
               WHERE mine.account_id = $2)
     SELECT EXISTS (
         SELECT FROM roster.answers AS r, side_a AS x, side_b AS y
         WHERE r.answer = 'different' AND r.account_a = least(x.account_id, y.account_id)
             AND r.account_b = greatest(x.account_id, y.account_id))";
/// A pair whose two accounts an answer put under one person is answered, so it leaves the to-do too.
const SETTLED: &str = "DELETE FROM roster.proposals AS p USING roster.links AS la, roster.links AS lb
     WHERE la.account_id = p.account_a AND lb.account_id = p.account_b AND la.person_id = lb.person_id";
const PERSON: &str = "SELECT person_id FROM roster.links WHERE account_id = $1";
const NEW_PERSON: &str = "INSERT INTO roster.people (name)
     SELECT coalesce(nullif(name, ''), key) FROM channel.accounts WHERE account_id = $1
     RETURNING person_id";
const LINK: &str = "INSERT INTO roster.links (account_id, person_id) VALUES ($1, $2)";
const MOVE: &str = "UPDATE roster.links SET person_id = $1 WHERE person_id = $2";
/// The joined person's id, and every id joined into it earlier, now names the kept person $1.
const JOIN: &str = "INSERT INTO roster.joined (person_id, kept) VALUES ($2, $1)";
const JOINED_BEFORE: &str = "UPDATE roster.joined SET kept = $1 WHERE kept = $2";
/// A page's roster row is filled from its mark by the store's trigger, which now reads the mark as the kept person.
const PAGES: &str = "UPDATE brain.pages SET roster_person = $1 WHERE roster_person = $2";
const DROP_PERSON: &str = "DELETE FROM roster.people WHERE person_id = $1";
const LINKED: &str = "SELECT l.account_id, l.person_id FROM roster.links AS l
     JOIN channel.accounts AS a ON a.account_id = l.account_id
     WHERE a.channel = $1 AND a.key = $2";
/// The split account against every other account of its person, as the answer different people writes it, so the next
/// intake does not propose again what the person just split.
const APART: &str = "INSERT INTO roster.answers (account_a, account_b, answer)
     SELECT least($1, l.account_id), greatest($1, l.account_id), 'different' FROM roster.links AS l
     WHERE l.person_id = $2 AND l.account_id <> $1
     ON CONFLICT (account_a, account_b) DO UPDATE SET answer = EXCLUDED.answer, at = EXCLUDED.at";
const UNLINK: &str = "DELETE FROM roster.links WHERE account_id = $1";
/// A person of one link is no person: its last link goes with it by the cascade.
const DROP_LONE: &str = "DELETE FROM roster.people
     WHERE person_id = $1 AND (SELECT count(*) FROM roster.links WHERE person_id = $1) < 2";
/// No name taken from the split account stays.
const RENAME: &str = "UPDATE roster.people SET name = (
         SELECT coalesce(nullif(a.name, ''), a.key) FROM roster.links AS l
         JOIN channel.accounts AS a ON a.account_id = l.account_id
         WHERE l.person_id = $1 ORDER BY l.confirmed_at, l.account_id LIMIT 1)
     WHERE person_id = $1";

#[derive(Clone, Copy)]
pub enum Answer {
    Same,
    Different,
    Later,
}

impl Answer {
    pub fn parse(word: &str) -> Result<Self, Error> {
        match word {
            "same" => Ok(Answer::Same),
            "different" => Ok(Answer::Different),
            "later" => Ok(Answer::Later),
            _ => Err(Error::Usage),
        }
    }
}

/// Opens the linking to-do on the pairs the store holds evidence for, unless the person has no LINA agent to keep it
/// or a linking to-do is open. Runs after the intake committed, under its lock.
pub async fn propose(owner: &mut ClientWrapper) -> Result<(), Error> {
    let transaction = owner.transaction().await?;
    transaction.execute(LOCK, &[]).await?;
    let Some(keeper) = work::person(&transaction).await?.lina_agent else {
        return Ok(());
    };
    if !work::todos_raised(&transaction, ONCE_KEY).await?.is_empty() {
        return Ok(());
    }
    transaction.execute(CLEAR, &[]).await?;
    transaction.execute(PROPOSE, &[]).await?;
    if let Some(material) = material(&transaction).await? {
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
        work::todo_open(&transaction, &AgentId::new(keeper), new).await?;
    }
    Ok(transaction.commit().await?)
}

/// Takes the person's answer to pair `pair` of the linking to-do; the to-do then lists only the pairs still to answer,
/// each under its number, and ends with the last.
pub async fn answer(owner: &mut ClientWrapper, pair: i32, answer: Answer) -> Result<(), Error> {
    let transaction = owner.transaction().await?;
    transaction.execute(LOCK, &[]).await?;
    let Some(row) = transaction.query_opt(TAKE, &[&pair]).await? else {
        return Err(Error::NoPair(pair));
    };
    let (a, b): (i64, i64) = (row.get(0), row.get(1));
    let said = match answer {
        Answer::Same => {
            // The pair's row comes back with the rollback, so the person can still answer it another way.
            if transaction
                .query_one(APART_ALREADY, &[&a, &b])
                .await?
                .get(0)
            {
                return Err(Error::Apart(pair));
            }
            same(&transaction, a, b).await?;
            transaction.execute(SETTLED, &[]).await?;
            "the same person"
        }
        Answer::Different => {
            transaction.execute(ANSWER, &[&a, &b, &"different"]).await?;
            "different people"
        }
        Answer::Later => {
            transaction.execute(ANSWER, &[&a, &b, &"later"]).await?;
            "not now"
        }
    };
    // None open when the person ended the to-do as a whole.
    if let Some(&todo) = work::todos_raised(&transaction, ONCE_KEY).await?.first() {
        match material(&transaction).await? {
            Some(material) => {
                let revision = Revision {
                    what: WHAT,
                    why: "",
                    recommend: "",
                    material: &material,
                    options: &[],
                };
                work::todo_revise(&transaction, todo, revision).await?;
            }
            None => {
                work::todo_close(&transaction, todo, None, EndedBy::Person, None).await?;
            }
        }
    }
    transaction.commit().await?;
    println!("lina-core: pair {pair}: {said}");
    Ok(())
}

/// Takes the account out of its person. The keys are masked as intake masks them.
pub async fn split(owner: &mut ClientWrapper, channel: &str, account: &str) -> Result<(), Error> {
    let [channel, account] = [channel, account].map(mask);
    let transaction = owner.transaction().await?;
    transaction.execute(LOCK, &[]).await?;
    let Some(row) = transaction.query_opt(LINKED, &[&channel, &account]).await? else {
        return Err(Error::NoLink { channel, account });
    };
    let (id, person): (i64, i64) = (row.get(0), row.get(1));
    transaction.execute(APART, &[&id, &person]).await?;
    transaction.execute(UNLINK, &[&id]).await?;
    if transaction.execute(DROP_LONE, &[&person]).await? == 0 {
        transaction.execute(RENAME, &[&person]).await?;
    }
    transaction.commit().await?;
    println!("lina-core: split the account from its person");
    Ok(())
}

async fn material(transaction: &Transaction<'_>) -> Result<Option<String>, Error> {
    Ok(transaction.query_one(MATERIAL, &[]).await?.get(0))
}

/// Links accounts `a` and `b` to one person: a new one named after `a`, the one either is linked to, or, when they
/// are linked to two, the lower, which takes every link and every page of the higher.
async fn same(transaction: &Transaction<'_>, a: i64, b: i64) -> Result<(), Error> {
    let person_of = async |account: i64| {
        let row = transaction.query_opt(PERSON, &[&account]).await?;
        Ok::<_, Error>(row.map(|row| row.get::<_, i64>(0)))
    };
    match (person_of(a).await?, person_of(b).await?) {
        (None, None) => {
            let person: i64 = transaction.query_one(NEW_PERSON, &[&a]).await?.get(0);
            transaction.execute(LINK, &[&a, &person]).await?;
            transaction.execute(LINK, &[&b, &person]).await?;
        }
        (Some(person), None) => {
            transaction.execute(LINK, &[&b, &person]).await?;
        }
        (None, Some(person)) => {
            transaction.execute(LINK, &[&a, &person]).await?;
        }
        (Some(p), Some(q)) if p != q => {
            let (kept, joined) = (p.min(q), p.max(q));
            for statement in [JOIN, JOINED_BEFORE, MOVE, PAGES] {
                transaction.execute(statement, &[&kept, &joined]).await?;
            }
            transaction.execute(DROP_PERSON, &[&joined]).await?;
        }
        (Some(_), Some(_)) => {}
    }
    transaction.execute(FORGET_ANSWER, &[&a, &b]).await?;
    Ok(())
}
