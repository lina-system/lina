enum Claim<'a> {
    Only(&'a str, &'a str),
    Require(&'a str),
    Forbid(&'a str),
    Replace { from: &'a str, scope: &'a str },
}

fn single(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_alphanumeric() || c == '-')
}

fn claim(s: &str) -> Option<Claim<'_>> {
    let s = s.strip_suffix('.').unwrap_or(s);
    let conditional = "if when unless except until while prefer preferred should may might maybe probably currently now usually often says said or";
    let qualifiers = [
        "경우",
        "때",
        "면 ",
        "선호",
        "권장",
        "아마",
        "현재",
        "당분간",
        "까지",
        "라고",
        "수도",
    ];
    if s.contains(|c: char| ".;!?,:\n\"`“”‘’「」()".contains(c))
        || s.split_whitespace()
            .any(|w| conditional.split_whitespace().any(|h| w == h))
        || qualifiers.iter().any(|h| s.contains(h))
    {
        return None;
    }
    if let Some(rest) = s.strip_prefix("the only ") {
        let (subject, value) = rest.split_once(" is ")?;
        return (!subject.is_empty() && single(value)).then_some(Claim::Only(subject, value));
    }
    if let Some(rest) = s.strip_prefix("유일한 ") {
        let rest = ["입니다", "이다", "이에요"]
            .iter()
            .find_map(|x| rest.strip_suffix(x))?;
        let (subject, value) = rest.rsplit_once(' ')?;
        let subject = subject.strip_suffix(['은', '는'])?;
        return (!subject.is_empty() && single(value)).then_some(Claim::Only(subject, value));
    }
    if let Some(rest) = s.strip_prefix("use ") {
        if let Some((to, rest)) = rest.split_once(" instead of ") {
            let (from, scope) = rest.split_once(" for ")?;
            return (single(to) && single(from) && to != from && !scope.is_empty())
                .then_some(Claim::Replace { from, scope });
        }
        return Some(Claim::Require(s));
    }
    for prefix in ["do not ", "don't ", "never "] {
        if let Some(action) = s.strip_prefix(prefix) {
            return Some(Claim::Forbid(action));
        }
    }
    for prefix in ["always ", "do "] {
        if let Some(action) = s.strip_prefix(prefix) {
            return Some(Claim::Require(action));
        }
    }
    for (no, yes) in [
        ("하지 마세요", "하세요"),
        ("하지 마십시오", "하십시오"),
        ("하지 마라", "하라"),
    ] {
        if let Some(action) = s.strip_suffix(no) {
            return (!action.is_empty()).then_some(Claim::Forbid(action));
        }
        if let Some(action) = s.strip_suffix(yes) {
            return (!action.is_empty()).then_some(Claim::Require(action));
        }
    }
    None
}

pub(super) fn contradicts(owner: &str, decision: &str) -> bool {
    use Claim::*;
    let owner = owner.trim().to_ascii_lowercase();
    let decision = decision.trim().to_ascii_lowercase();
    match (claim(&owner), claim(&decision)) {
        (Some(Only(a, x)), Some(Only(b, y))) => a == b && x != y,
        (Some(Require(a)), Some(Forbid(b))) | (Some(Forbid(a)), Some(Require(b))) => a == b,
        (Some(Replace { from, scope }), Some(Require(command))) => {
            command
                .strip_prefix("use ")
                .and_then(|rest| rest.split_once(" for "))
                == Some((from, scope))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::contradicts;

    #[test]
    fn flags_explicit_conflicts_in_both_languages() {
        for (owner, decision) in [
            (
                "The only output format is PDF.",
                "The only output format is PNG.",
            ),
            (
                "유일한 출력 형식은 PDF입니다.",
                "유일한 출력 형식은 PNG입니다.",
            ),
            (
                "Never deploy on release day.",
                "Always deploy on release day.",
            ),
            ("배포하지 마세요.", "배포하세요."),
            ("Do not use PDF for exports.", "Use PDF for exports."),
            (
                "Use PNG instead of PDF for exports.",
                "Always use PDF for exports.",
            ),
        ] {
            assert!(contradicts(owner, decision), "{owner} / {decision}");
        }
    }

    #[test]
    fn ignores_everything_that_is_not_an_explicit_conflict() {
        for (owner, decision) in [
            (
                "The only output format is PDF.",
                "The only input format is PNG.",
            ),
            (
                "유일한 출력 형식은 PDF입니다.",
                "유일한 입력 형식은 PNG입니다.",
            ),
            (
                "The only output format in 2025 is PDF.",
                "The only output format is PNG.",
            ),
            (
                "The only output format is PDF when files are large.",
                "The only output format is PNG.",
            ),
            (
                "파일이 크면 유일한 출력 형식은 PDF입니다.",
                "유일한 출력 형식은 PNG입니다.",
            ),
            ("The note says \"Never deploy\".", "Always deploy."),
            (
                "Prefer PNG as the output format.",
                "The only output format is PDF.",
            ),
            (
                "The only output format is probably PNG.",
                "The only output format is PDF.",
            ),
            (
                "아마 유일한 출력 형식은 PNG입니다.",
                "유일한 출력 형식은 PDF입니다.",
            ),
            (
                "The only output format is pdf.",
                "The only output format is PDF.",
            ),
            ("Reports are weekly.", "Reports are monthly."),
            ("Never deploy.", "Always deploy to staging."),
            (
                "Use PNG instead of PDF for exports.",
                "Use PDF for imports.",
            ),
            (
                "Use PNG instead of PDF for exports.",
                "Use PNG for exports.",
            ),
        ] {
            assert!(!contradicts(owner, decision), "{owner} / {decision}");
        }
    }
}
