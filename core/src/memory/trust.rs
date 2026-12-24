// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Database adapters for trust ranking of contested memory lines (lina#152).
//! The deterministic ranking rules live in `lina_cognition::trust`.

use std::collections::{HashMap, HashSet};

pub use lina_cognition::trust::{Evidence, Verdict, rank, rank_group};

use crate::store::{StoreError, Transaction};

const EVIDENCE: &str =
    "SELECT line_id, grade, at::text, standing, published_on::text, independent_sources
    FROM memory.line_trust_evidence($1)
    WHERE memory.line_readable(line_id)";

/// Whether the reading agent may read `line`, and so be told its number.
pub(crate) async fn readable(tx: &Transaction<'_>, line: i64) -> Result<bool, StoreError> {
    let row = tx
        .query_one("SELECT memory.line_readable($1)", &[&line])
        .await?;
    Ok(row.get(0))
}

/// Joins to a contested line `l` the `rival` it is shown against: the line it points to, or else another line of its
/// page with the same subject and date. Only a line the reading agent may read is a rival, as in `ask`. The row's own
/// `contested_with` can name another agent's private line, so no reader may show it. The `CASE` keeps both lookups from
/// running for a line that is not contested: the second reads every line of the page with the same date. A `WHERE`
/// would only drop their result.
pub(crate) const RIVAL: &str = "LEFT JOIN LATERAL (
        SELECT CASE WHEN l.state = 'contested' THEN coalesce(
            (SELECT o.line_id FROM memory.lines AS o
             WHERE o.line_id = l.contested_with AND memory.line_readable(o.line_id)),
            (SELECT o.line_id FROM memory.lines AS o
             WHERE o.page_slug = l.page_slug AND o.subject_key IS NOT NULL
                 AND memory.fold(o.subject_key) = memory.fold(l.subject_key) AND o.at = l.at
                 AND o.state = 'contested' AND o.line_id <> l.line_id AND memory.line_readable(o.line_id)
             ORDER BY o.line_id LIMIT 1)) END AS line_id
    ) AS rival ON true";

/// The state of `l` beside its [`RIVAL`]: with none to show, the line reads as `current`.
pub(crate) const SHOWN_STATE: &str =
    "CASE WHEN l.state = 'contested' AND rival.line_id IS NULL THEN 'current' ELSE l.state END";

const PEERS: &str = "WITH seed AS (
        SELECT line_id, page_slug, memory.fold(subject_key) AS skey, at
        FROM memory.lines
        WHERE line_id = ANY($1) AND state = 'contested'
    )
    SELECT l.line_id, l.contested_with, l.page_slug, memory.fold(l.subject_key), l.at::text
    FROM memory.lines AS l
    WHERE l.state = 'contested'
        AND (
            l.line_id = ANY($1)
            OR l.contested_with = ANY($1)
            OR EXISTS (
                SELECT 1 FROM seed AS s
                WHERE s.page_slug IS NOT NULL AND s.skey IS NOT NULL
                    AND l.page_slug = s.page_slug
                    AND memory.fold(l.subject_key) = s.skey
                    AND l.at = s.at
            )
        )";

const ELIGIBLE_PEERS: &str =
    "SELECT l.line_id, l.contested_with, l.page_slug, memory.fold(l.subject_key), l.at::text
    FROM memory.lines AS l
    WHERE l.line_id = ANY($1)
        AND l.state = 'contested'
        AND (l.grade <> 'external' OR l.confirmed)";

/// Loads trust verdicts for every contested `(line_id, partner_id)` pair in `pairs`,
/// expanding same-date subject-key groups of 3 or more lines so every member receives
/// one consistent verdict. Returns a map keyed by each requested `line_id`.
pub async fn verdicts(
    tx: &Transaction<'_>,
    pairs: &[(i64, i64)],
) -> Result<HashMap<i64, Verdict>, StoreError> {
    if pairs.is_empty() {
        return Ok(HashMap::new());
    }
    let mut seed_ids = HashSet::with_capacity(pairs.len() * 2);
    let mut requested = HashSet::with_capacity(pairs.len());
    let mut adj: HashMap<i64, Vec<i64>> = HashMap::new();
    for &(line, partner) in pairs {
        requested.insert(line);
        seed_ids.insert(line);
        seed_ids.insert(partner);
        adj.entry(line).or_default().push(partner);
        adj.entry(partner).or_default().push(line);
    }

    let seed_vec: Vec<i64> = seed_ids.iter().copied().collect();
    let peer_rows = tx.query(PEERS, &[&seed_vec]).await?;
    let mut by_group: HashMap<(String, String, String), Vec<i64>> = HashMap::new();
    let mut all_ids = seed_ids;
    for row in &peer_rows {
        let id: i64 = row.get(0);
        let partner: Option<i64> = row.get(1);
        let page: Option<String> = row.get(2);
        let skey: Option<String> = row.get(3);
        let at: String = row.get(4);
        all_ids.insert(id);
        if let Some(other) = partner {
            all_ids.insert(other);
            adj.entry(id).or_default().push(other);
            adj.entry(other).or_default().push(id);
        }
        if let (Some(page), Some(skey)) = (page, skey) {
            by_group.entry((page, skey, at)).or_default().push(id);
        }
    }
    for group in by_group.values() {
        if let Some(&first) = group.first() {
            for &id in &group[1..] {
                adj.entry(first).or_default().push(id);
                adj.entry(id).or_default().push(first);
            }
        }
    }

    let ids: Vec<i64> = all_ids.into_iter().collect();
    let evidence: HashMap<i64, Evidence> = tx
        .query(EVIDENCE, &[&ids])
        .await?
        .iter()
        .map(|row| {
            let id: i64 = row.get(0);
            (
                id,
                Evidence {
                    line_id: id,
                    grade: row.get(1),
                    at: row.get(2),
                    standing: row.get(3),
                    published_on: row.get(4),
                    independent_sources: row.get(5),
                },
            )
        })
        .collect();

    let mut out = HashMap::with_capacity(requested.len());
    let mut visited = HashSet::new();
    for &(line, _) in pairs {
        if !visited.insert(line) {
            continue;
        }
        let mut comp = vec![line];
        let mut stack = vec![line];
        while let Some(cur) = stack.pop() {
            if let Some(neighbors) = adj.get(&cur) {
                for &next in neighbors {
                    if visited.insert(next) {
                        comp.push(next);
                        stack.push(next);
                    }
                }
            }
        }
        let members: Vec<&Evidence> = comp.iter().filter_map(|id| evidence.get(id)).collect();
        if let Some(verdict) = rank_group(&members) {
            for id in comp {
                if requested.contains(&id) {
                    out.insert(id, verdict.clone());
                }
            }
        }
    }
    Ok(out)
}

/// Loads trust verdicts strictly among the given eligible/shown contested `line_ids`
/// (ignoring unconfirmed external lines or any partner absent from `eligible_ids`).
/// Returns `(visible_partner_id, Verdict)` for each line that has at least one eligible
/// contested peer in `eligible_ids`.
pub async fn verdicts_among(
    tx: &Transaction<'_>,
    eligible_ids: &[i64],
) -> Result<HashMap<i64, (i64, Verdict)>, StoreError> {
    if eligible_ids.len() < 2 {
        return Ok(HashMap::new());
    }
    let rows = tx.query(ELIGIBLE_PEERS, &[&eligible_ids]).await?;
    if rows.len() < 2 {
        return Ok(HashMap::new());
    }
    let allowed: HashSet<i64> = rows.iter().map(|r| r.get(0)).collect();
    let mut preferred_partner: HashMap<i64, i64> = HashMap::new();
    let mut adj: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut by_group: HashMap<(String, String, String), Vec<i64>> = HashMap::new();
    for row in &rows {
        let id: i64 = row.get(0);
        let partner: Option<i64> = row.get(1);
        let page: Option<String> = row.get(2);
        let skey: Option<String> = row.get(3);
        let at: String = row.get(4);
        if let Some(other) = partner
            && allowed.contains(&other)
        {
            preferred_partner.insert(id, other);
            adj.entry(id).or_default().push(other);
            adj.entry(other).or_default().push(id);
        }
        if let (Some(page), Some(skey)) = (page, skey) {
            by_group.entry((page, skey, at)).or_default().push(id);
        }
    }
    for group in by_group.values() {
        if let Some(&first) = group.first() {
            for &id in &group[1..] {
                adj.entry(first).or_default().push(id);
                adj.entry(id).or_default().push(first);
            }
        }
    }

    let ids: Vec<i64> = allowed.iter().copied().collect();
    let evidence: HashMap<i64, Evidence> = tx
        .query(EVIDENCE, &[&ids])
        .await?
        .iter()
        .map(|row| {
            let id: i64 = row.get(0);
            (
                id,
                Evidence {
                    line_id: id,
                    grade: row.get(1),
                    at: row.get(2),
                    standing: row.get(3),
                    published_on: row.get(4),
                    independent_sources: row.get(5),
                },
            )
        })
        .collect();

    let mut out = HashMap::new();
    let mut visited = HashSet::new();
    for &id in &ids {
        if !visited.insert(id) {
            continue;
        }
        let mut comp = vec![id];
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if let Some(neighbors) = adj.get(&cur) {
                for &next in neighbors {
                    if visited.insert(next) {
                        comp.push(next);
                        stack.push(next);
                    }
                }
            }
        }
        comp.sort_unstable();
        if comp.len() < 2 {
            continue;
        }
        let members: Vec<&Evidence> = comp.iter().filter_map(|m| evidence.get(m)).collect();
        if let Some(verdict) = rank_group(&members) {
            for &member in &comp {
                let partner = preferred_partner
                    .get(&member)
                    .copied()
                    .filter(|p| comp.contains(p))
                    .or_else(|| comp.iter().copied().find(|&o| o != member));
                if let Some(partner) = partner {
                    out.insert(member, (partner, verdict.clone()));
                }
            }
        }
    }
    Ok(out)
}
