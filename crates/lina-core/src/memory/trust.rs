//! Trust ranking for contested memory lines (lina#152).
//! Default fallback order for the fast judge (lina#176):
//! 1. grade (owner > agent > external),
//! 2. kind of source (official > first_hand > secondary > anonymous > unclassified),
//! 3. recency (line date, then source publication date),
//! 4. number of independent sources.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::store::{StoreError, Transaction};

const EVIDENCE: &str =
    "SELECT line_id, grade, at::text, standing, published_on::text, independent_sources
    FROM memory.line_trust_evidence($1)";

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub line_id: i64,
    pub grade: String,
    pub at: String,
    pub standing: Option<String>,
    pub published_on: Option<String>,
    pub independent_sources: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// Trusted line id, or None when both sides tie on every criterion.
    pub trusted: Option<i64>,
    /// Plain-language reason explaining why the trusted side wins (or that both sides tie).
    pub reason: String,
}

impl Verdict {
    pub fn trusted_ref(&self) -> Option<String> {
        self.trusted.map(|id| format!("line:{id}"))
    }
}

fn grade_rank(grade: &str) -> u8 {
    match grade {
        "owner" => 3,
        "agent" => 2,
        "external" => 1,
        _ => 0,
    }
}

fn grade_label(grade: &str) -> &'static str {
    match grade {
        "owner" => "the person's own word",
        "agent" => "an agent line",
        "external" => "an outside source",
        _ => "an unknown grade",
    }
}

fn standing_rank(standing: Option<&str>) -> u8 {
    match standing {
        Some("official") => 4,
        Some("first_hand") => 3,
        Some("secondary") => 2,
        Some("anonymous") => 1,
        _ => 0,
    }
}

fn standing_label(standing: Option<&str>) -> &'static str {
    match standing {
        Some("official") => "an official filing or record",
        Some("first_hand") => "a first-hand source",
        Some("secondary") => "secondary reporting",
        Some("anonymous") => "an anonymous source",
        _ => "an unclassified source",
    }
}

/// Computes which side of a contested pair is trusted and why.
pub fn rank(a: &Evidence, b: &Evidence) -> Verdict {
    match grade_rank(&a.grade).cmp(&grade_rank(&b.grade)) {
        Ordering::Greater => {
            return Verdict {
                trusted: Some(a.line_id),
                reason: format!("{} over {}", grade_label(&a.grade), grade_label(&b.grade)),
            };
        }
        Ordering::Less => {
            return Verdict {
                trusted: Some(b.line_id),
                reason: format!("{} over {}", grade_label(&b.grade), grade_label(&a.grade)),
            };
        }
        Ordering::Equal => {}
    }

    match standing_rank(a.standing.as_deref()).cmp(&standing_rank(b.standing.as_deref())) {
        Ordering::Greater => {
            return Verdict {
                trusted: Some(a.line_id),
                reason: format!(
                    "{} over {}",
                    standing_label(a.standing.as_deref()),
                    standing_label(b.standing.as_deref())
                ),
            };
        }
        Ordering::Less => {
            return Verdict {
                trusted: Some(b.line_id),
                reason: format!(
                    "{} over {}",
                    standing_label(b.standing.as_deref()),
                    standing_label(a.standing.as_deref())
                ),
            };
        }
        Ordering::Equal => {}
    }

    match a.at.cmp(&b.at) {
        Ordering::Greater => {
            return Verdict {
                trusted: Some(a.line_id),
                reason: format!("more recent date ({} over {})", a.at, b.at),
            };
        }
        Ordering::Less => {
            return Verdict {
                trusted: Some(b.line_id),
                reason: format!("more recent date ({} over {})", b.at, a.at),
            };
        }
        Ordering::Equal => {}
    }

    match a.published_on.cmp(&b.published_on) {
        Ordering::Greater => {
            let reason = match (&a.published_on, &b.published_on) {
                (Some(newer), Some(older)) => {
                    format!("more recent publication date ({newer} over {older})")
                }
                (Some(newer), None) => format!("known publication date ({newer})"),
                _ => "more recent publication date".to_owned(),
            };
            return Verdict {
                trusted: Some(a.line_id),
                reason,
            };
        }
        Ordering::Less => {
            let reason = match (&b.published_on, &a.published_on) {
                (Some(newer), Some(older)) => {
                    format!("more recent publication date ({newer} over {older})")
                }
                (Some(newer), None) => format!("known publication date ({newer})"),
                _ => "more recent publication date".to_owned(),
            };
            return Verdict {
                trusted: Some(b.line_id),
                reason,
            };
        }
        Ordering::Equal => {}
    }

    match a.independent_sources.cmp(&b.independent_sources) {
        Ordering::Greater => Verdict {
            trusted: Some(a.line_id),
            reason: format!(
                "more independent sources ({} over {})",
                a.independent_sources, b.independent_sources
            ),
        },
        Ordering::Less => Verdict {
            trusted: Some(b.line_id),
            reason: format!(
                "more independent sources ({} over {})",
                b.independent_sources, a.independent_sources
            ),
        },
        Ordering::Equal => Verdict {
            trusted: None,
            reason: "tied on grade, source kind, recency, and independent sources".to_owned(),
        },
    }
}

fn compare_evidence(a: &Evidence, b: &Evidence) -> Ordering {
    grade_rank(&a.grade)
        .cmp(&grade_rank(&b.grade))
        .then_with(|| {
            standing_rank(a.standing.as_deref()).cmp(&standing_rank(b.standing.as_deref()))
        })
        .then_with(|| a.at.cmp(&b.at))
        .then_with(|| a.published_on.cmp(&b.published_on))
        .then_with(|| a.independent_sources.cmp(&b.independent_sources))
}

/// Computes which member of a contested group (2 or more lines) is trusted and why.
pub fn rank_group(members: &[&Evidence]) -> Option<Verdict> {
    if members.len() < 2 {
        return None;
    }
    let mut ordered: Vec<&Evidence> = members.to_vec();
    ordered.sort_by(|a, b| compare_evidence(b, a).then_with(|| a.line_id.cmp(&b.line_id)));
    Some(rank(ordered[0], ordered[1]))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(
        line_id: i64,
        grade: &str,
        at: &str,
        standing: Option<&str>,
        published_on: Option<&str>,
        independent_sources: i64,
    ) -> Evidence {
        Evidence {
            line_id,
            grade: grade.to_owned(),
            at: at.to_owned(),
            standing: standing.map(str::to_owned),
            published_on: published_on.map(str::to_owned),
            independent_sources,
        }
    }

    #[test]
    fn grade_outranks_source_kind_recency_and_count() {
        let owner = ev(1, "owner", "2026-01-01", None, None, 1);
        let official = ev(
            2,
            "external",
            "2026-04-15",
            Some("official"),
            Some("2026-04-15"),
            5,
        );
        let verdict = rank(&owner, &official);
        assert_eq!(verdict.trusted, Some(1));
        assert!(verdict.reason.contains("the person's own word"));
        assert_eq!(rank(&official, &owner), verdict);
    }

    #[test]
    fn source_kind_trusts_filing_over_secondary_reporting() {
        let filing = ev(
            10,
            "external",
            "2026-04-15",
            Some("official"),
            Some("2026-04-10"),
            1,
        );
        let article = ev(
            11,
            "external",
            "2026-04-15",
            Some("secondary"),
            Some("2026-04-15"),
            4,
        );
        let verdict = rank(&filing, &article);
        assert_eq!(verdict.trusted, Some(10));
        assert_eq!(
            verdict.reason,
            "an official filing or record over secondary reporting"
        );
        assert_eq!(rank(&article, &filing), verdict);
    }

    #[test]
    fn recency_breaks_tie_when_grade_and_source_kind_match() {
        let newer = ev(
            20,
            "external",
            "2026-04-15",
            Some("secondary"),
            Some("2026-04-15"),
            1,
        );
        let older = ev(
            21,
            "external",
            "2026-04-15",
            Some("secondary"),
            Some("2026-04-12"),
            3,
        );
        let verdict = rank(&newer, &older);
        assert_eq!(verdict.trusted, Some(20));
        assert!(verdict.reason.contains("2026-04-15 over 2026-04-12"));
    }

    #[test]
    fn independent_sources_break_tie_when_other_factors_match() {
        let corroborated = ev(
            30,
            "external",
            "2026-04-15",
            Some("secondary"),
            Some("2026-04-15"),
            3,
        );
        let single = ev(
            31,
            "external",
            "2026-04-15",
            Some("secondary"),
            Some("2026-04-15"),
            1,
        );
        let verdict = rank(&corroborated, &single);
        assert_eq!(verdict.trusted, Some(30));
        assert_eq!(verdict.reason, "more independent sources (3 over 1)");
    }

    #[test]
    fn complete_tie_reports_no_preferred_side() {
        let a = ev(40, "agent", "2026-04-15", None, None, 1);
        let b = ev(41, "agent", "2026-04-15", None, None, 1);
        let verdict = rank(&a, &b);
        assert_eq!(verdict.trusted, None);
        assert!(verdict.reason.contains("tied"));
    }

    #[test]
    fn three_way_group_ranks_top_against_runner_up_and_detects_top_ties() {
        let filing = ev(
            50,
            "external",
            "2026-04-15",
            Some("official"),
            Some("2026-04-15"),
            1,
        );
        let article = ev(
            51,
            "external",
            "2026-04-15",
            Some("secondary"),
            Some("2026-04-15"),
            1,
        );
        let rumor = ev(
            52,
            "external",
            "2026-04-15",
            Some("anonymous"),
            Some("2026-04-15"),
            1,
        );
        let verdict = rank_group(&[&rumor, &article, &filing]).unwrap();
        assert_eq!(verdict.trusted, Some(50));
        assert_eq!(
            verdict.reason,
            "an official filing or record over secondary reporting"
        );

        let filing_two = ev(
            53,
            "external",
            "2026-04-15",
            Some("official"),
            Some("2026-04-15"),
            1,
        );
        let tied = rank_group(&[&article, &filing, &filing_two]).unwrap();
        assert_eq!(tied.trusted, None);
        assert!(tied.reason.contains("tied"));
    }
}
