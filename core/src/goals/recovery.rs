use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub const REPEATED_READ: &str = "repeated reads without new evidence";

str_enum!(pub enum Cause [Clone, Copy, Debug, Eq, PartialEq] {
    Authentication => "authentication",
    Limit => "limit",
    Permission => "permission",
    Stalled => "stalled",
    MissingBinary => "missing_binary",
    Lost => "lost",
    Other => "other",
});

impl Cause {
    pub(super) fn recorded(name: &str) -> Self {
        match name {
            "authentication" => Self::Authentication,
            "limit" => Self::Limit,
            "permission" => Self::Permission,
            "stalled" => Self::Stalled,
            "missing_binary" => Self::MissingBinary,
            "lost" => Self::Lost,
            _ => Self::Other,
        }
    }

    pub(super) fn line(self) -> &'static str {
        match self {
            Self::Authentication => "The worker needs authentication. Sign in before trying again.",
            Self::Limit => "The worker reached its usage limit.",
            Self::Permission => "The worker did not have the required permission.",
            Self::Stalled => "The worker stopped making progress.",
            Self::MissingBinary => "The worker could not find a required program.",
            Self::Lost => "The worker lost contact with its node.",
            Self::Other => "The worker's result could not be verified.",
        }
    }
}

static AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?im)^(?:401|403)\b|\b(?:http(?:/[\d.]+)?|status["']?)\s*[:= ]\s*(?:401|403)\b|"#,
        r"\b(?:unauthori[sz]ed|unauthenticated|forbidden|not (?:logged|signed) in|",
        r"(?:log|sign)[ -]?in (?:required|expired)|auth(?:entication)?[ _-](?:failed|failure|error|required|refused|denied)|",
        r"(?:invalid|expired|revoked|missing)[ _-](?:api[ _-]?key|(?:access[ _-])?token|credentials?)|",
        r"(?:token|credentials?|api[ _-]?key) (?:is |has )?(?:expired|invalid|revoked))\b",
    )).unwrap()
});
static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b429\b|usage[ _-]limit|rate[ _-]limit|too many requests|exceeded your current quota|quota exceeded").unwrap()
});

pub fn classify(status: Option<u16>, text: &str) -> Cause {
    if text == "authentication"
        || text.starts_with("authentication:")
        || matches!(status, Some(401 | 403))
        || AUTH.is_match(text)
    {
        return Cause::Authentication;
    }
    if status == Some(429) || LIMIT.is_match(text) {
        return Cause::Limit;
    }
    let text = text.to_ascii_lowercase();
    if text.contains("permission denied") || text.contains("operation not permitted") {
        Cause::Permission
    } else if text.contains("command not found") || text.contains("executable not found") {
        Cause::MissingBinary
    } else if text.starts_with("timeout") || text.contains("no progress") {
        Cause::Stalled
    } else if text == "lost" {
        Cause::Lost
    } else {
        Cause::Other
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReportCause {
    Exit,
    Timeout,
    Stopped,
    Authentication,
    Permission,
    MissingBinary,
    /// The run of a hand-back did not find the person's branch on origin at the commit they handed it back at (lina#600).
    NotHanded,
    RoundLimit,
}

impl ReportCause {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Exit => "exit",
            Self::Timeout => "timeout",
            Self::Stopped => "stopped",
            Self::Authentication => "authentication",
            Self::Permission => "permission denied",
            Self::MissingBinary => "executable not found",
            Self::NotHanded => "not_handed",
            Self::RoundLimit => "round_limit",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cause, classify};

    #[test]
    fn a_quota_wait_cannot_repair_refused_credentials() {
        for (status, text) in [
            (Some(401), "rate limit"),
            (Some(403), "429"),
            (Some(429), "invalid_api_key"),
            (None, "authentication failed, too many requests"),
            (None, "429: access token has expired"),
            (None, "HTTP 401 despite quota exceeded"),
        ] {
            assert_eq!(classify(status, text), Cause::Authentication, "{text}");
        }
        assert_eq!(classify(Some(429), ""), Cause::Limit);
        assert_eq!(classify(None, "quota exceeded"), Cause::Limit);
        assert_eq!(
            classify(None, "HTTP 429, retry in 401 seconds"),
            Cause::Limit
        );
        assert_eq!(classify(None, "permission denied"), Cause::Permission);
        assert_eq!(classify(None, "command not found"), Cause::MissingBinary);
        assert_eq!(classify(None, "timeout"), Cause::Stalled);
        assert_eq!(classify(None, "lost"), Cause::Lost);
        assert_eq!(classify(None, "exit 1"), Cause::Other);
    }
}
