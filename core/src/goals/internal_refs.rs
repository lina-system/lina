//! Detects internal core references in agent-written goal titles, to-dos, and reasons (lina#1768).
//!
//! Cards should read on their own in the person's terms. References the person already used in their
//! own messages are excused, and person-authored writes and approval targets bypass this check.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    CoreId,
    RunOrTaskNumber,
    WorkPath,
    Branch,
}

impl RefKind {
    fn label(self) -> &'static str {
        match self {
            Self::CoreId => "an internal id",
            Self::RunOrTaskNumber => "a run or task number",
            Self::WorkPath => "a work folder path",
            Self::Branch => "a branch name",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundRef {
    pub kind: RefKind,
    pub text: String,
}

static ADDRESS_SPAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?-u:\b)(?:https?|mailto):[^\s<>"'\)\]}]+|(?-u:\b)[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}(?-u:\b)"#,
    )
    .unwrap()
});

static CORE_ID: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r"(?-u:\b)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?-u:\b)",
        r"(?-u:\b)rep_[0-9a-f]{12}(?-u:\b)",
        r#"(?-u:\b)file:[0-9a-f-]{8,}(?:/[^\s,;:!?\)\]"'`]+)?"#,
        r"(?-u:\b)agent:[a-z0-9_-]+:[0-9a-f]{16,}(?-u:\b)",
        r"(?-u:\b)decision:\d+(?-u:\b)",
        r"(?-u:\b)(?:goal|task|run|todo|turn|claim|conversation)_id\s*[:=#]?\s*[a-z0-9][a-z0-9-]*(?-u:\b)",
        r"/forge/pulls/[0-9a-f-]{8,}",
    ];
    Regex::new(&format!("(?i){}", patterns.join("|"))).unwrap()
});

static EN_BOOKKEEPING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?-u:\b)(?P<kind>task|run|attempt|retry)\s*(?P<hash>#)?\s*(?P<num>\d+)(?-u:\b)",
    )
    .unwrap()
});

static KO_BOOKKEEPING: LazyLock<Regex> = LazyLock::new(|| {
    const N: &str = r"(?:\d+|한|두|세|네|다섯|여섯|일곱|여덟|아홉|열)";
    const TRIED: &str = "(?:실행|시도|재시도)";
    let patterns = [
        r"\d+\s*번\s*(?:작업|실행|태스크)".to_owned(),
        r"(?:작업|실행|태스크)\s*#?\s*\d+(?:\s*번)?".to_owned(),
        format!(r"{TRIED}\s*{N}\s*(?:회|번|차례)"),
        format!(r"{N}\s*(?:번째|회차|번|회|차례)\s*{TRIED}"),
        format!(r"{N}\s*(?:번|회|차례)\s*(?:다시\s*)?돌[려리린렸]"),
    ];
    Regex::new(&patterns.join("|")).unwrap()
});

static WORK_PATH: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r#"(?-u:\b)file://[^\s<>"'\)\]}]+"#,
        r#"/(?:Users|home|tmp|var|private|opt|srv|etc|mnt|media|workspace|workspaces|work|repo|repos|root|Volumes|runs|worktrees)/[^\s,;:!?\)\]"'`]+"#,
        r#"(?:~|\.{1,2})/[^\s,;:!?\)\]"'`]+"#,
        r#"[A-Za-z]:\\[^\s,;:!?\)\]"'`]+"#,
        r#"(?:\.worktrees|\.lina|\.git|worktrees|worktree|sandbox|scratch|core|crates|agent-runtime|services|storage|apps|target|node_modules)/[^\s,;:!?\)\]"'`]+"#,
    ];
    Regex::new(&format!("(?i){}", patterns.join("|"))).unwrap()
});

static BRANCH: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r"(?-u:\b)refs/heads/[A-Za-z0-9._/-]+",
        r"(?-u:\b)origin/[A-Za-z0-9._/-]+",
        r"(?-u:\b)(?:feat|fix|chore|refactor|hotfix|bugfix|swarm)/[A-Za-z0-9._/-]+",
    ];
    Regex::new(&patterns.join("|")).unwrap()
});

/// Nouns/units after `run <n>` (without `#`) that indicate a verb + count rather than a run number.
const RUN_COUNT_FOLLOWERS: &[&str] = &[
    "ad",
    "ads",
    "audit",
    "audits",
    "backup",
    "backups",
    "batch",
    "batches",
    "branch",
    "branches",
    "build",
    "builds",
    "call",
    "calls",
    "campaign",
    "campaigns",
    "check",
    "checks",
    "class",
    "classes",
    "day",
    "days",
    "deliveries",
    "delivery",
    "demo",
    "demos",
    "deploy",
    "deploys",
    "email",
    "emails",
    "errand",
    "errands",
    "event",
    "events",
    "export",
    "exports",
    "feet",
    "ft",
    "hour",
    "hours",
    "hr",
    "hrs",
    "import",
    "imports",
    "instance",
    "instances",
    "interview",
    "interviews",
    "job",
    "jobs",
    "km",
    "lap",
    "laps",
    "marathon",
    "marathons",
    "meeting",
    "meetings",
    "meter",
    "meters",
    "mile",
    "miles",
    "min",
    "mins",
    "minute",
    "minutes",
    "month",
    "months",
    "node",
    "nodes",
    "payroll",
    "payrolls",
    "percent",
    "pilot",
    "pilots",
    "poll",
    "polls",
    "queries",
    "query",
    "race",
    "races",
    "report",
    "reports",
    "route",
    "routes",
    "sample",
    "samples",
    "scan",
    "scans",
    "sec",
    "secs",
    "second",
    "seconds",
    "seminar",
    "seminars",
    "server",
    "servers",
    "session",
    "sessions",
    "shop",
    "shops",
    "sprint",
    "sprints",
    "store",
    "stores",
    "survey",
    "surveys",
    "test",
    "tests",
    "time",
    "times",
    "trial",
    "trials",
    "webinar",
    "webinars",
    "week",
    "weeks",
    "workshop",
    "workshops",
    "yard",
    "yards",
    "year",
    "years",
];

const KO_QUANTITY_SUFFIXES: &[&str] = &[
    "개월", "시간", "건", "개", "명", "곳", "종", "분", "일", "주", "달", "년",
];

/// Replaces web/email address spans with spaces of equal byte length so offsets stay aligned.
fn mask_addresses(text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    for m in ADDRESS_SPAN.find_iter(text) {
        bytes[m.start()..m.end()].fill(b' ');
    }
    String::from_utf8(bytes).expect("masking ASCII-bounded spans preserves UTF-8")
}

fn leading_clear(text: &str, start: usize, disallow_dash: bool) -> bool {
    match text[..start].chars().next_back() {
        None => true,
        Some(ch) => {
            !ch.is_alphanumeric() && ch != '_' && ch != '/' && (!disallow_dash || ch != '-')
        }
    }
}

fn trailing_word(text: &str, end: usize) -> Option<&str> {
    let rest = text[end..].strip_prefix(|c: char| c.is_ascii_whitespace())?;
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let len = rest
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(rest.len());
    (len > 0).then_some(&rest[..len])
}

fn kind_priority(kind: RefKind) -> u8 {
    match kind {
        RefKind::CoreId => 0,
        RefKind::WorkPath => 1,
        RefKind::Branch => 2,
        RefKind::RunOrTaskNumber => 3,
    }
}

/// Returns internal core references found in `text` (core ids, run/task numbers, work folder paths, branch names),
/// preferring the longest enclosing match when candidate spans overlap.
pub fn find_internal_refs(text: &str) -> Vec<FoundRef> {
    let masked = mask_addresses(text);
    let mut candidates: Vec<(usize, usize, RefKind)> = Vec::new();

    for m in CORE_ID.find_iter(&masked) {
        let end = if m.as_str().len() >= 5 && m.as_str()[..5].eq_ignore_ascii_case("file:") {
            trim_path_end(&masked, m.start(), m.end())
        } else {
            trim_end_dot(&masked, m.start(), m.end())
        };
        if m.start() < end {
            candidates.push((m.start(), end, RefKind::CoreId));
        }
    }

    for m in WORK_PATH.find_iter(&masked) {
        let raw = m.as_str();
        let file_uri = raw
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("file://"));
        let windows = raw.as_bytes().get(1) == Some(&b':');
        let disallow_dash = !file_uri && !windows && !raw.starts_with(['/', '~', '.']);
        if !file_uri && !leading_clear(&masked, m.start(), disallow_dash) {
            continue;
        }
        let end = trim_path_end(&masked, m.start(), m.end());
        if m.start() < end {
            candidates.push((m.start(), end, RefKind::WorkPath));
        }
    }

    for m in BRANCH.find_iter(&masked) {
        if !leading_clear(&masked, m.start(), true) {
            continue;
        }
        let end = trim_end_dot(&masked, m.start(), m.end());
        if m.start() < end {
            candidates.push((m.start(), end, RefKind::Branch));
        }
    }

    for cap in EN_BOOKKEEPING.captures_iter(&masked) {
        let m = cap.get(0).unwrap();
        let is_run = cap["kind"].eq_ignore_ascii_case("run");
        if is_run
            && cap.name("hash").is_none()
            && let Some(next) = trailing_word(&masked, m.end())
            && RUN_COUNT_FOLLOWERS.contains(&next.to_ascii_lowercase().as_str())
        {
            continue;
        }
        candidates.push((m.start(), m.end(), RefKind::RunOrTaskNumber));
    }

    for m in KO_BOOKKEEPING.find_iter(&masked) {
        let after = &masked[m.end()..];
        let is_quantity = !m.as_str().ends_with('번')
            && KO_QUANTITY_SUFFIXES
                .iter()
                .any(|suffix| after.starts_with(suffix));
        if is_quantity {
            continue;
        }
        candidates.push((m.start(), m.end(), RefKind::RunOrTaskNumber));
    }

    candidates.sort_by_key(|&(start, end, kind)| {
        (std::cmp::Reverse(end - start), kind_priority(kind), start)
    });
    let mut kept: Vec<(usize, usize, RefKind)> = Vec::new();
    for (start, end, kind) in candidates {
        if kept.iter().any(|&(a, b, _)| start < b && end > a) {
            continue;
        }
        kept.push((start, end, kind));
    }
    kept.sort_by_key(|&(start, _, _)| start);

    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for (start, end, kind) in kept {
        let slice = &masked[start..end];
        let key = if case_sensitive(kind) {
            slice.to_owned()
        } else {
            slice.to_lowercase()
        };
        if seen.insert(key) {
            found.push(FoundRef {
                kind,
                text: slice.to_owned(),
            });
        }
    }
    found
}

const KO_PARTICLES: &[&str] = &[
    "에서부터",
    "으로부터",
    "으로서",
    "에서",
    "으로",
    "로서",
    "까지",
    "부터",
    "이랑",
    "이나",
    "은",
    "는",
    "이",
    "가",
    "을",
    "를",
    "의",
    "에",
    "로",
    "과",
    "와",
    "도",
    "만",
    "나",
    "랑",
    "께",
];

fn case_sensitive(kind: RefKind) -> bool {
    matches!(kind, RefKind::WorkPath | RefKind::Branch)
}

fn trim_end_dot(text: &str, start: usize, mut end: usize) -> usize {
    while end > start && text.as_bytes()[end - 1] == b'.' {
        end -= 1;
    }
    end
}

/// Trims trailing sentence dots and Korean grammatical particles attached directly to ASCII path endings
/// (e.g. `/srv/app/config.toml을` -> `/srv/app/config.toml`) while keeping Hangul path names intact.
fn trim_path_end(text: &str, start: usize, end: usize) -> usize {
    let end = trim_end_dot(text, start, end);
    let slice = &text[start..end];
    for particle in KO_PARTICLES {
        if let Some(stem) = slice.strip_suffix(particle)
            && stem
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            return start + stem.len();
        }
    }
    end
}

/// Checks whether `owner_text` contains the complete reference token `needle` (not a prefix of a
/// longer path, branch, id, or number token; trailing sentence punctuation and Korean particles pass).
/// Paths and branches match case-sensitively.
fn owner_used_ref(owner_text: &str, needle: &FoundRef) -> bool {
    let masked = mask_addresses(owner_text);
    let (hay, pat) = if case_sensitive(needle.kind) {
        (masked, needle.text.clone())
    } else {
        (masked.to_lowercase(), needle.text.to_lowercase())
    };
    let mut from = 0;
    while let Some(offset) = hay[from..].find(&pat) {
        let start = from + offset;
        let end = start + pat.len();
        let before_ok = hay[..start].chars().next_back().is_none_or(|c| {
            !matches!(c, '_' | '/' | '-' | '.' | '\\') && !c.is_ascii_alphanumeric()
        });
        let mut after = hay[end..].chars();
        let after_ok = match after.next() {
            None => true,
            Some('.') => after
                .next()
                .is_none_or(|c| !matches!(c, '_' | '/' | '-' | '\\') && !c.is_ascii_alphanumeric()),
            Some(c) => !matches!(c, '_' | '/' | '-' | '\\') && !c.is_ascii_alphanumeric(),
        };
        if before_ok && after_ok {
            return true;
        }
        from = start + hay[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Returns internal references in `text` that do not appear in any of `owner_texts`.
pub fn unspoken_internal_refs(text: &str, owner_texts: &[&str]) -> Vec<FoundRef> {
    let found = find_internal_refs(text);
    if found.is_empty() {
        return found;
    }
    found
        .into_iter()
        .filter(|r| !owner_texts.iter().any(|words| owner_used_ref(words, r)))
        .collect()
}

/// Formats one tool refusal telling the agent what internal references to rewrite.
pub fn format_refusal(issues: &[(&str, Vec<FoundRef>)]) -> String {
    let parts: Vec<String> = issues
        .iter()
        .filter(|(_, refs)| !refs.is_empty())
        .map(|(field, refs)| {
            if refs.len() == 1 {
                let r = &refs[0];
                format!(
                    "{field} contains {} '{}' that the person did not use",
                    r.kind.label(),
                    r.text
                )
            } else {
                let list: Vec<String> = refs
                    .iter()
                    .map(|r| format!("{} '{}'", r.kind.label(), r.text))
                    .collect();
                format!(
                    "{field} contains internal references that the person did not use ({})",
                    list.join(", ")
                )
            }
        })
        .collect();
    format!(
        "{}: rewrite in plain words the person knows (remove each reference above) and call again",
        parts.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_core_ids_run_and_task_numbers_work_paths_and_branches() {
        let cases = [
            (
                "Check 550e8400-e29b-41d4-a716-446655440000 status",
                RefKind::CoreId,
                "550e8400-e29b-41d4-a716-446655440000",
            ),
            (
                "550e8400-e29b-41d4-a716-446655440000을 확인",
                RefKind::CoreId,
                "550e8400-e29b-41d4-a716-446655440000",
            ),
            (
                "rep_0123456789ab의 결과",
                RefKind::CoreId,
                "rep_0123456789ab",
            ),
            ("decision:14에 따라", RefKind::CoreId, "decision:14"),
            ("run_id=abc123을 확인", RefKind::CoreId, "run_id=abc123"),
            ("run #2의 결과 확인", RefKind::RunOrTaskNumber, "run #2"),
            ("task 3을 확인", RefKind::RunOrTaskNumber, "task 3"),
            (
                "Send report rep_0123456789ab",
                RefKind::CoreId,
                "rep_0123456789ab",
            ),
            (
                "Review file:550e8400-e29b-41d4-a716-446655440000/notes.md",
                RefKind::CoreId,
                "file:550e8400-e29b-41d4-a716-446655440000/notes.md",
            ),
            (
                "From agent:alpha:0123456789abcdef0123456789abcdef",
                RefKind::CoreId,
                "agent:alpha:0123456789abcdef0123456789abcdef",
            ),
            ("Matches decision:14", RefKind::CoreId, "decision:14"),
            ("Waiting on run_id=abc123", RefKind::CoreId, "run_id=abc123"),
            ("Blocked on task 3", RefKind::RunOrTaskNumber, "task 3"),
            (
                "Retry after run #2 failed",
                RefKind::RunOrTaskNumber,
                "run #2",
            ),
            ("Fix run 2 failure", RefKind::RunOrTaskNumber, "run 2"),
            ("Confirm attempt 2", RefKind::RunOrTaskNumber, "attempt 2"),
            ("3번 작업 결과 확인", RefKind::RunOrTaskNumber, "3번 작업"),
            ("실행 2번 오류", RefKind::RunOrTaskNumber, "실행 2번"),
            (
                "두 번째 시도 확인",
                RefKind::RunOrTaskNumber,
                "두 번째 시도",
            ),
            (
                "Read /Users/jun/work/acme/draft.md.",
                RefKind::WorkPath,
                "/Users/jun/work/acme/draft.md",
            ),
            (
                "Open /tmp/lina-run-99/out.txt",
                RefKind::WorkPath,
                "/tmp/lina-run-99/out.txt",
            ),
            (
                "Inspect file:///Users/jun/work/notes.md",
                RefKind::WorkPath,
                "file:///Users/jun/work/notes.md",
            ),
            (
                "Update ~/work/site/index.html",
                RefKind::WorkPath,
                "~/work/site/index.html",
            ),
            (
                "Check ./target/debug/lina-core",
                RefKind::WorkPath,
                "./target/debug/lina-core",
            ),
            (
                "Fix ../other-repo/README.md",
                RefKind::WorkPath,
                "../other-repo/README.md",
            ),
            (
                r"Edit C:\Users\jun\work\report.docx",
                RefKind::WorkPath,
                r"C:\Users\jun\work\report.docx",
            ),
            (
                "Fix core/src/goals/goal.rs",
                RefKind::WorkPath,
                "core/src/goals/goal.rs",
            ),
            (
                "Review feat/1768-no-internal-refs",
                RefKind::Branch,
                "feat/1768-no-internal-refs",
            ),
            ("Review feat/login", RefKind::Branch, "feat/login"),
            ("Review fix/checkout", RefKind::Branch, "fix/checkout"),
            (
                "Compare against origin/main",
                RefKind::Branch,
                "origin/main",
            ),
            (
                "Push refs/heads/release-1",
                RefKind::Branch,
                "refs/heads/release-1",
            ),
        ];
        for (input, kind, text) in cases {
            let found = find_internal_refs(input);
            assert!(
                found.iter().any(|r| r.kind == kind && r.text == text),
                "{input:?} -> {found:?}"
            );
        }
    }

    #[test]
    fn allows_product_codes_isrc_upc_issue_numbers_and_addresses() {
        let allowed = [
            "Order SKU-2026-0412 for warehouse",
            "Register ISRC USRC17607839 for the single",
            "Verify ISRC US-RC1-76-07839 and KR-A12-26-00001",
            "Check UPC 036000291452 and 0-36000-29145-2",
            "Look up EAN 8809123456789 and ISBN 978-0-306-40615-7",
            "Follow up on issue #1768",
            "Merge PR 812 after review",
            "이슈 812 답장 정리",
            "Ship to 123 Main St, Apt 4B, Austin, TX 78701",
            "Deliver to 서울시 강남구 테헤란로 123, 5층",
            "Email billing@acme-corp.co.uk with the invoice",
            "billing@acme-corp.co.uk에 청구서 발송",
            "Review https://github.com/lina-system/lina/issues/1768",
            "Check https://example.com/feat/123-demo?ref=main",
            "Verify endpoint http://localhost:3000/api/v1/items",
            "Connect to 192.168.1.10:8080",
            "Run 10 miles every Saturday",
            "Run 3 workshops in May",
            "작업 3건 정리하기",
            "T4 카드 견적 확인",
        ];
        for text in allowed {
            assert_eq!(find_internal_refs(text), vec![], "{text:?}");
        }
    }

    #[test]
    fn excuses_only_exact_references_the_person_used() {
        let owner = [
            "Please fix /srv/app/config.toml. Check task 2 and /srv/app/config.toml.bak, feat/1768-backup, and https://example.com/feat/42-demo",
        ];
        assert!(unspoken_internal_refs("Update /srv/app/config.toml", &owner).is_empty());
        assert!(unspoken_internal_refs("Confirm task 2 details", &owner).is_empty());
        assert!(unspoken_internal_refs("Update /srv/app/config.toml.bak", &owner).is_empty());
        assert!(unspoken_internal_refs("Check feat/1768-backup", &owner).is_empty());
        assert_eq!(
            unspoken_internal_refs("Confirm task 20 details", &owner).len(),
            1
        );
        assert_eq!(
            unspoken_internal_refs("Update /srv/app/config.toml/extra", &owner).len(),
            1
        );
        assert_eq!(unspoken_internal_refs("Check feat/1768", &owner).len(), 1);
        assert_eq!(
            unspoken_internal_refs("Check feat/42-demo", &owner).len(),
            1
        );
        let bak_only = ["Restore /srv/app/config.toml.bak"];
        assert_eq!(
            unspoken_internal_refs("Update /srv/app/config.toml", &bak_only).len(),
            1
        );
        let ko_particle = ["/srv/app/config.toml를 확인해줘"];
        assert!(unspoken_internal_refs("Update /srv/app/config.toml", &ko_particle).is_empty());
        let ko_plain = ["/srv/app/config.toml 확인해줘"];
        assert!(unspoken_internal_refs("/srv/app/config.toml을 수정", &ko_plain).is_empty());
        assert_eq!(
            find_internal_refs("/srv/app/config.toml을 수정"),
            vec![FoundRef {
                kind: RefKind::WorkPath,
                text: "/srv/app/config.toml".to_owned(),
            }]
        );
        assert_eq!(
            find_internal_refs("Check /Users/준/문서/노을"),
            vec![FoundRef {
                kind: RefKind::WorkPath,
                text: "/Users/준/문서/노을".to_owned(),
            }]
        );
        let upper_path = ["Check /srv/app/Config.toml"];
        assert_eq!(
            unspoken_internal_refs("Update /srv/app/config.toml", &upper_path).len(),
            1
        );
        let upper_branch = ["Check refs/heads/Release"];
        assert_eq!(
            unspoken_internal_refs("Push refs/heads/release", &upper_branch).len(),
            1
        );
        assert_eq!(
            find_internal_refs("Compare /srv/app/Config.toml and /srv/app/config.toml").len(),
            2
        );
        assert_eq!(
            find_internal_refs("Compare refs/heads/Release and refs/heads/release").len(),
            2
        );
        let id_only = ["550e8400-e29b-41d4-a716-446655440000"];
        assert_eq!(
            unspoken_internal_refs(
                "Check /tmp/550e8400-e29b-41d4-a716-446655440000/out.txt",
                &id_only
            ),
            vec![FoundRef {
                kind: RefKind::WorkPath,
                text: "/tmp/550e8400-e29b-41d4-a716-446655440000/out.txt".to_owned(),
            }]
        );
        assert_eq!(
            unspoken_internal_refs(
                "Review feat/550e8400-e29b-41d4-a716-446655440000-fix",
                &id_only
            ),
            vec![FoundRef {
                kind: RefKind::Branch,
                text: "feat/550e8400-e29b-41d4-a716-446655440000-fix".to_owned(),
            }]
        );
    }

    #[test]
    fn invented_titles_record_false_positive_rate() {
        let good_titles = [
            // Product, commerce, finance, operations
            "Order winter coats for the pop-up shop",
            "Compare three office chair vendors",
            "Renew the primary domain before expiry",
            "Reconcile March credit card statements",
            "Order SKU-2026-0412 replacement filters",
            "Audit UPC 036000291452 packaging artwork",
            "Check EAN 8809123456789 supplier pricing",
            "Prepare Q2 sales forecast deck",
            "Draft quarterly board summary",
            "Negotiate freight rates with Busan port",
            "Update annual budget spreadsheet",
            "Confirm deposit payment to the caterer",
            "Review commercial lease renewal terms",
            "Book booth space for the autumn trade show",
            "Approve payroll run for April",
            "Verify VAT filing for Germany",
            "Track shipment from Rotterdam warehouse",
            "Restock packaging tape and bubble mailers",
            "Schedule forklift safety inspection",
            "Archive signed vendor NDAs",
            // Music, media, publishing
            "Register ISRC US-S1Z-26-00042 with distributor",
            "Clear mechanical license for track four",
            "Upload album masters for Friday release",
            "Proofread liner notes for vinyl pressing",
            "Book mastering engineer for June session",
            "Pitch lead single to indie radio stations",
            "Design tour poster for Seoul and Tokyo",
            "Send ISBN 978-0-306-40615-7 galley to editor",
            "Schedule podcast recording with Maya",
            "Edit launch trailer captions",
            "Translate press kit into Japanese",
            "Confirm sync fee with film producer",
            "Check royalty split sheet for the EP",
            "Prepare YouTube premiere description",
            "Archive raw concert footage",
            // Engineering & product (without internal refs)
            "Fix login redirect loop on Safari",
            "Improve checkout page load speed",
            "Add dark mode toggle to settings",
            "Write onboarding guide for new engineers",
            "Benchmark PostgreSQL upgrade latency",
            "Follow up on issue #1768 with design",
            "Prepare release notes for version 2.4",
            "Review PR 812 security notes",
            "Migrate DNS records to the new provider",
            "Rotate staging webhook signing secret",
            "Run 3 load tests before launch",
            "Run 2 workshops for customer support",
            "Investigate webhook timeout spikes",
            "Plan mobile push notification rollout",
            "Draft API deprecation notice for v1",
            "Redesign billing plan comparison table",
            "Check https://status.example.com uptime log",
            "Email security@example.com about audit dates",
            "Verify http://192.168.1.50:8080 printer health",
            "Update CI/CD deployment checklist",
            // Personal, travel, health, errands
            "Book flights to Lisbon for October",
            "Renew passport before summer trip",
            "Schedule annual dental checkup",
            "Find a piano teacher near Mapo",
            "Plan birthday dinner for twelve guests",
            "Run 10 miles every Saturday morning",
            "Run 5K charity race in Hangang Park",
            "Buy new running shoes before marathon",
            "Fix leaking kitchen sink faucet",
            "Deliver parcel to 123 Main St, Austin, TX 78701",
            "Send wedding gift to 221B Baker Street, London",
            "Pick up prescription at central pharmacy",
            "Cancel unused streaming subscription",
            "Organize garage shelves this weekend",
            "Compare pet insurance policies",
            "Volunteer at neighborhood library drive",
            "Prepare tax receipts for accountant",
            "Update emergency contact list",
            "Water balcony herbs twice a week",
            "Replace air filter in the hallway",
            // Korean titles
            "의자 공급업체 다섯 곳 비교",
            "12월 발매 일정표 정리",
            "계약금 320만원 송금 확인",
            "강남구 테헤란로 123 미팅 장소 예약",
            "이슈 812 답변 초안 작성",
            "작업 3건 우선순위 정리",
            "신규 고객 온보딩 자료 번역",
            "분기 매출 보고서 검토",
            "세금계산서 발행 내역 대조",
            "부산 워크숍 숙소 예약",
            "유튜브 영상 자막 검수",
            "화요일 저녁 가족 식사 예약",
            "T4 카드 견적서 확인",
            "웹사이트 요금제 페이지 문구 수정",
            "재고 1,250개 실사 계획",
            "신입 개발자 면접 일정 조율",
            "서버 보안 점검 결과 공유",
            "디자인 시안 두 가지 비교",
            "출판사 계약서 검토 요청",
            "봄맞이 베란다 정리",
            // Edge cases with slashes, numbers, abbreviations
            "Draft Q1/Q2 hiring plan",
            "Compare A/B headline variants",
            "Order 24/7 monitoring coverage",
            "Prepare R&D grant application",
            "Update FAQ/help center articles",
            "Review iOS/Android notification copy",
            "Check model M1A-2B3C warranty terms",
            "Confirm invoice 20261212001 payment",
            "Verify shipping label 1Z999AA10123456784",
            "Schedule check-in with team on 2026-12-18",
            "First run of the weekly newsletter",
            "Retry 2 failed bank transfers",
            "Track product recall batch 4401",
            "Review SLA response under 15 minutes",
            "Prepare 2027 marketing calendar",
            "Call vendor about lead times",
            "Find catering for thirty people",
            "Inspect warehouse roof after storm",
            "Draft remote work policy update",
            "Plan summer internship projects",
        ];
        let total = good_titles.len();
        let flagged: Vec<(&str, Vec<FoundRef>)> = good_titles
            .iter()
            .filter_map(|t| {
                let refs = find_internal_refs(t);
                (!refs.is_empty()).then_some((*t, refs))
            })
            .collect();
        let fp = flagged.len();
        let rate = (fp as f64 / total as f64) * 100.0;
        eprintln!("invented-titles false-positive check: {fp}/{total} ({rate:.2}%) flagged");
        for (title, refs) in &flagged {
            eprintln!("  FP: {title:?} -> {refs:?}");
        }
        assert!(
            rate <= 2.0,
            "false-positive rate too high: {fp}/{total} ({rate:.2}%): {flagged:?}"
        );
    }
}
