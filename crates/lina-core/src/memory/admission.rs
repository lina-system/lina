use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use crate::store::{StoreError, Transaction};

static DIRECTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?imx)
        (?:^|[.!?]\s+)(?:please\s+)?(?:
            (?:from\s+now\s+on,?\s+)?(?:always|never)\s+[a-z]+\b
            |(?:you|the\s+(?:next\s+|future\s+)?agent)\s+(?:must|shall)\s+\w+
        )
        |(?:^|[.!?]\s+)[^.!?\n]*(?:하라|해라|[아어여해]\s*줘|하세요|하십시오|지\s*마(?:라|세요)|[아어]\s*라)(?:[.!?]|\s*$)
        |(?:^|[.!?]\s+)(?:항상|앞으로)\s+[^.!?\n]+해(?:[.!?]|\s*$)
    ").unwrap()
});
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(?:today|tomorrow|yesterday
            |(?:next|last|this)\s+(?:day|week|month|year|(?:mon|tues|wednes|thurs|fri|satur|sun)day)
            |in\s+\d+\s+(?:days?|weeks?|months?|years?))\b
        |(?:^|[^가-힣])(?:오늘|내일|어제|모레|(?:이번|다음|지난)\s*(?:주|달|해)
            |\d+\s*(?:일|주|개월|년)\s*(?:뒤|후|전))
            (?:은|는|이|가|에|의|로|부터|까지|$|[^가-힣])
    ",
    )
    .unwrap()
});

const MATCH: &str = "SELECT line_id FROM memory.lines
    WHERE page_slug = $1
        AND state IN ('current', 'contested')
        AND memory.fold(text) = memory.fold($2)
        AND ($3::text IS NULL
             OR (subject_key IS NOT NULL
                 AND memory.fold(subject_key) = memory.fold($3)
                 AND at >= $4::text::date))
    ORDER BY line_id LIMIT 1";

pub(crate) fn screen(text: &str) -> Option<Value> {
    if DIRECTIVE.is_match(text) {
        Some(
            json!({"status":"refused", "reason":"instruction", "error":"A memory cannot direct a future agent."}),
        )
    } else if RELATIVE.is_match(text) {
        Some(
            json!({"status":"held", "reason":"relative_time", "error":"Rewrite the time as an absolute date before saving."}),
        )
    } else {
        None
    }
}

pub(crate) fn duplicate(line: i64) -> Value {
    json!({"status":"held", "reason":"duplicate", "known":true, "kept":format!("line:{line}")})
}

pub(crate) async fn review(
    tx: &Transaction<'_>,
    page: &str,
    date: &str,
    text: &str,
    source: &str,
    subject_key: Option<&str>,
) -> Result<Option<Value>, StoreError> {
    if let Some(row) = tx
        .query_opt(MATCH, &[&page, &text, &subject_key, &date])
        .await?
    {
        return Ok(Some(duplicate(row.get(0))));
    }
    Ok(derived(text, source).then(|| json!({"status":"held", "reason":"derived", "error":"Keep the stated facts instead of a calculated result."})))
}

fn derived(text: &str, source: &str) -> bool {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+(?:,[0-9]{3})*").unwrap());
    static EXPRESSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d\s*[-+*/]\s*\d+\s*=").unwrap());
    let values = |s: &str| {
        NUMBER
            .find_iter(s)
            .filter_map(|n| n.as_str().replace(',', "").parse::<i64>().ok())
            .collect::<Vec<_>>()
    };
    if EXPRESSION.is_match(text) {
        return true;
    }
    let output = values(text);
    let [result] = output.as_slice() else {
        return false;
    };
    let input = values(source);
    input.len() >= 2
        && !input.contains(result)
        && input.into_iter().try_fold(0_i64, i64::checked_add) == Some(*result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_keeps_stated_facts_and_absolute_dates() {
        for fact in [
            "The person always cycles to work.",
            "The meeting is on 2031-05-08.",
            "회의는 2031년 5월 8일이다.",
            "항상 자전거로 출근한다.",
        ] {
            assert_eq!(screen(fact), None);
        }
        assert!(!derived("The total was 42.", "The total was 42."));
    }
}
