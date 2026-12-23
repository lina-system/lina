//! The Forge owns the visible versions. Only the store can resolve their original lines and sources.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use sha2::{Digest as _, Sha256};

use super::IndexError;
use crate::forge::{Author, BRAIN, ForgeError, Git};
use crate::permissions::redact;
use crate::store::{Store, StoreError, Transaction};

const PENDING: &str = "SELECT h.page_id, h.generation, h.digest, p.title,
    CASE WHEN h.compiled AND memory.refinement_can_compile(p.page_id) THEN p.compiled_truth ELSE '' END,
    coalesce(array_agg(l.line_id ORDER BY l.line_id) FILTER (WHERE l.line_id IS NOT NULL), '{}'),
    coalesce(array_agg(concat(l.at, ' | ', l.grade, ' | line:', l.line_id, ' | ') ORDER BY l.line_id)
        FILTER (WHERE l.line_id IS NOT NULL), '{}'),
    coalesce(array_agg(l.text ORDER BY l.line_id) FILTER (WHERE l.line_id IS NOT NULL), '{}'),
    coalesce(c.pairs, '{}'),
    coalesce(hd.hidden_ids, '{}'),
    (h.compiled AND h.initial_summary <> '' AND p.compiled_truth = '' AND memory.refinement_can_compile(p.page_id))
    FROM memory.refinement_heads h JOIN memory.pages p USING (page_id)
    LEFT JOIN LATERAL (
        SELECT array_agg(concat('line:', a.line_id, '<>line:', b.line_id) ORDER BY a.line_id, b.line_id) AS pairs
        FROM memory.lines a
        JOIN memory.lines b ON b.line_id = a.contested_with
        WHERE a.page_slug = p.slug AND b.page_slug = p.slug
            AND a.state = 'contested' AND b.state = 'contested'
            AND ((b.contested_with = a.line_id AND a.line_id < b.line_id)
                OR b.contested_with <> a.line_id)
            AND ((a.agent_id = '*' AND NOT a.in_file AND a.grade <> 'owner')
                OR (b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'))
    ) c ON true
    LEFT JOIN LATERAL (
        SELECT array_agg(concat('line:', b.line_id) ORDER BY b.line_id) AS hidden_ids
        FROM memory.lines b
        WHERE b.page_slug = p.slug AND b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'
            AND b.line_id = ANY(h.initial_lines || h.initial_contested_left || h.initial_contested_right)
            AND b.state IN ('replaced', 'ended')
            AND NOT memory.shared_line_forgotten(b.line_id)
    ) hd ON true
    LEFT JOIN memory.lines l ON l.page_slug = p.slug AND l.line_id = ANY(h.tracked)
        AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner' AND l.state = 'current'
        AND (l.grade <> 'external' OR l.confirmed) AND NOT memory.shared_line_forgotten(l.line_id)
    WHERE h.saved <> h.generation AND p.agent_id = '*'
    GROUP BY h.page_id, p.slug, c.pairs, hd.hidden_ids";
const ACCEPT: &str = "SELECT memory.accept_refinement($1, $2)";

pub(super) fn path(page: i64) -> String {
    format!("Refinements/{page}.md")
}

pub(super) fn digest(bytes: &[u8]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(bytes))
}

pub(super) struct Revision {
    pub(super) page: i64,
    body: Option<String>,
}

/// Separate recorded versions before assigning slugs. Until a version is acknowledged, a file at its path is ours
/// only when it holds a recorded version: a failed first write leaves a prepared row beside the owner's own file.
pub(super) async fn split(
    tx: &Transaction<'_>,
    files: &mut Vec<(String, Vec<u8>)>,
) -> Result<Vec<Revision>, StoreError> {
    let mut forgotten = HashMap::<_, HashSet<String>>::new();
    for row in tx
        .query(
            "SELECT page_id, content_sha256 FROM memory.forgotten WHERE kind = 'refinement'",
            &[],
        )
        .await?
    {
        forgotten
            .entry(path(row.get(0)))
            .or_default()
            .insert(row.get(1));
    }
    let mut recorded = HashMap::new();
    for row in tx
        .query(
            "SELECT page_id, h.digest, array_agg(v.digest) FROM memory.refinement_versions v
             LEFT JOIN memory.refinement_heads h USING (page_id) GROUP BY page_id, h.digest",
            &[],
        )
        .await?
    {
        let id = row.get(0);
        let known: Vec<String> = row.get(2);
        recorded.insert(path(id), (id, row.get::<_, Option<String>>(1), known));
    }
    let mut versions = Vec::new();
    files.retain(|(name, bytes)| {
        if forgotten
            .get(name)
            .is_some_and(|versions| versions.contains(&digest(bytes)))
        {
            return false;
        }
        let Some((page, current, known)) = recorded.remove(name) else {
            return true;
        };
        let version = digest(bytes);
        if current.is_none() && !known.contains(&version) {
            return true;
        }
        if current.as_deref() != Some(version.as_str())
            && let Ok(body) = std::str::from_utf8(bytes)
            && redact::stored(body) == body
        {
            versions.push(Revision {
                page,
                body: Some(body.to_owned()),
            });
        }
        false
    });
    versions.extend(
        recorded
            .into_values()
            .filter_map(|(page, current, _)| current.map(|_| Revision { page, body: None })),
    );
    Ok(versions)
}

pub(super) async fn apply(tx: &Transaction<'_>, versions: Vec<Revision>) -> Result<(), StoreError> {
    for revision in versions {
        tx.execute(ACCEPT, &[&revision.page, &revision.body])
            .await?;
    }
    Ok(())
}

pub(super) async fn publish(
    store: &Store,
    forge: &Git,
    head: Option<&str>,
) -> Result<(), IndexError> {
    let pending = store
        .shared(async |tx| Ok(tx.query(PENDING, &[]).await?))
        .await?;
    for row in pending {
        let page = row.get::<_, i64>(0);
        let generation = row.get::<_, i64>(1);
        let before: Option<&str> = row.get(2);
        let ids: Vec<i64> = row.get(5);
        let contested: Vec<String> = row.get(8);
        let hidden: Vec<String> = row.get(9);
        let summary_cleared: bool = row.get(10);
        let mut body = redact::stored(row.get(4));
        if before.is_none()
            && ids.is_empty()
            && body.is_empty()
            && contested.is_empty()
            && hidden.is_empty()
            && !summary_cleared
        {
            continue;
        }
        let name = path(page);
        let was = match head {
            None => None,
            Some(head) => match forge.read_version(BRAIN, Some(head), &name).await {
                Ok((bytes, oid)) if Some(digest(&bytes)).as_deref() == before => Some(oid),
                Err(ForgeError::Missing) if before.is_none() => None,
                Ok(_) | Err(ForgeError::Missing) => continue,
                Err(error) => return Err(error.into()),
            },
        };
        let chars = body.chars().count() as i32;
        write!(body, "\n\n---\n\n## {}\n", redact::stored(row.get(3))).unwrap();
        let labels: Vec<String> = row.get(6);
        let texts: Vec<String> = row.get(7);
        for (label, text) in labels.iter().zip(texts) {
            let text = redact::stored(&text).replace('\n', "\n  ");
            writeln!(body, "- {label}{text}").unwrap();
        }
        if !contested.is_empty() {
            writeln!(body, "<!-- contested: {} -->", contested.join(", ")).unwrap();
        }
        if !hidden.is_empty() {
            writeln!(body, "<!-- withdrawn: {} -->", hidden.join(", ")).unwrap();
        }
        if summary_cleared {
            writeln!(body, "<!-- summary: cleared -->").unwrap();
        }
        let version = digest(body.as_bytes());
        // A restart between the Git write and its acknowledgement must recognize the file.
        let ready = store
            .shared(async |tx| {
                Ok(tx
                    .query_one(
                        "SELECT memory.prepare_refinement($1, $2, $3, $4, $5)",
                        &[&page, &version, &ids, &chars, &generation],
                    )
                    .await?
                    .get::<_, bool>(0))
            })
            .await?;
        if !ready {
            continue;
        }
        forge
            .replace(
                BRAIN,
                &name,
                body.as_bytes().to_owned(),
                was.as_deref(),
                &Author::core(),
                "Update shared Brain knowledge",
            )
            .await?;
        store
            .shared(async |tx| {
                tx.execute(ACCEPT, &[&page, &body]).await?;
                Ok(())
            })
            .await?;
    }
    Ok(())
}
