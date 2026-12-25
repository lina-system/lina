//! The owner's words for an approval (lina#323): the one place that turns an approval's rule code, target and data
//! into what the push, the item detail, the glasses, the list of what waits on the owner and the chat show.

use serde::Serialize;
use serde_json::Value;

use crate::permissions::outward::shown;
use crate::permissions::policy::{AllowRule, BlockRule};
use crate::wire::recipients::{is_envelope, recipient_rank};

const SEP: &str = " · ";

/// Every code an approval in a chat names (`contracts/openapi/talk.yaml`), in words.
const RULES: [(&str, &str); 64] = [
    ("delete_in_root", "루트 경로 삭제"),
    ("recursive_delete", "폴더째 삭제"),
    ("world_writable", "모두에게 쓰기 권한"),
    ("chown_root", "소유자를 root로 변경"),
    ("format_filesystem", "디스크 포맷"),
    ("disk_copy", "디스크 복사"),
    ("block_device", "디스크에 직접 쓰기"),
    ("sql_drop", "테이블 삭제"),
    ("sql_delete", "데이터 전체 삭제"),
    ("sql_truncate", "테이블 비우기"),
    ("system_config", "시스템 설정 변경"),
    ("system_service", "서비스 중지"),
    ("kill_all", "모든 프로세스 종료"),
    ("force_kill", "프로세스 강제 종료"),
    ("kill_by_regex", "패턴으로 프로세스 종료"),
    ("fork_bomb", "포크 폭탄"),
    ("pipe_to_shell", "받은 스크립트 실행"),
    ("process_substitution", "받은 스크립트 실행"),
    ("command_substitution", "받은 명령 실행"),
    ("cloud_metadata", "클라우드 인증 정보 읽기"),
    ("obfuscated_shell", "숨긴 명령 실행"),
    ("secret_upload", "비밀 정보 업로드"),
    ("hidden_unicode", "숨은 문자"),
    ("overwrite_system_file", "시스템 파일 덮어쓰기"),
    ("overwrite_project_config", "프로젝트 설정 덮어쓰기"),
    ("xargs_rm", "여러 파일 삭제"),
    ("find_exec_rm", "찾은 파일 삭제"),
    ("find_dynamic", "찾기 명령의 변수 옵션"),
    ("find_delete", "찾은 파일 삭제"),
    ("dynamic_exec", "변수로 정한 프로그램 실행"),
    ("kill_expansion", "찾은 프로세스 종료"),
    ("copy_system_config", "시스템 설정에 파일 넣기"),
    ("sensitive_path", "인증 파일에 파일 넣기"),
    ("edit_sensitive", "인증 파일 수정"),
    ("edit_system_config", "시스템 설정 수정"),
    ("shell_heredoc", "셸 스크립트 실행"),
    ("git_reset_hard", "Git 변경 사항 버리기"),
    ("git_force_push", "Git 강제 푸시"),
    ("git_remote_delete", "원격 브랜치 삭제"),
    ("repo_delete", "저장소 삭제"),
    ("cloud_delete", "클라우드에서 삭제"),
    ("data_send", "이 기계의 내용을 주소로 보내기"),
    ("package_publish", "패키지 공개 배포"),
    ("remote_copy", "다른 기계로 복사"),
    ("git_clean", "Git 추적 안 된 파일 삭제"),
    ("git_branch_force", "Git 브랜치 강제 삭제"),
    ("chmod_execute", "실행 권한 주고 실행"),
    ("sudo_privilege", "관리자 권한"),
    ("package_uninstall", "패키지 제거"),
    ("mail_send", "메일 보내기"),
    ("secret_delete", "비밀 정보 삭제"),
    ("secret_share", "비밀 정보 공유"),
    ("message_send", "메시지 보내기"),
    ("post_publish", "글 게시"),
    ("comment_post", "댓글 달기"),
    ("order_place", "주문하기"),
    ("payment", "결제"),
    ("delete_for_good", "되돌릴 수 없게 삭제"),
    ("mcp_connect", "MCP 서버 연결"),
    ("mcp_write", "MCP 도구 실행"),
    ("unkept", "되돌릴 수 없는 명령"),
    ("write_unkept", "되돌릴 수 없는 파일 쓰기"),
    ("git_config_write", "Git 설정 파일 쓰기"),
    ("private_read", "내부 네트워크 주소 읽기"),
];

/// The fields that say where a draft goes, for its `about`.
const TO: [&str; 7] = [
    "to",
    "recipient",
    "target",
    "channel",
    "repo",
    "branch",
    "url",
];

/// The fields that say where a request held by the node's gate goes when it has no recipient, the first one here first.
/// The gate gives the request under `body`, where a `url` is part of the message.
const PLACES: [&str; 5] = [
    "body.email",
    "body.target",
    "body.channel",
    "body.repo",
    "body.branch",
];

/// The place among the recipients of a field the person reads (`body.message.to[0].email`), or `None` when it names none.
fn recipient(name: &str) -> Option<usize> {
    name.split(['.', '['])
        .find(|part| !part.ends_with(']') && !is_envelope(part))
        .and_then(recipient_rank)
}

/// Which of the fields the person reads say where the draft goes.
fn destination(fields: &[(String, String)]) -> Vec<usize> {
    let gated = fields.iter().any(|(name, _)| name == "request_sha256");
    if !gated {
        let to = fields
            .iter()
            .position(|(name, _)| TO.contains(&name.as_str()));
        return to.into_iter().collect();
    }
    let mut recipients: Vec<(usize, usize)> = fields
        .iter()
        .enumerate()
        .filter_map(|(at, (name, _))| Some((recipient(name)?, at)))
        .collect();
    if !recipients.is_empty() {
        recipients.sort_unstable();
        return recipients.into_iter().map(|(_, at)| at).collect();
    }
    PLACES
        .iter()
        .find_map(|place| {
            fields
                .iter()
                .position(|(name, _)| name.to_lowercase() == *place)
        })
        .into_iter()
        .collect()
}

/// An approval in the owner's words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Words {
    /// What is to be done (`비밀 정보 삭제`); the target itself when the rule has no words.
    pub action: String,
    /// What it is done to: the item's own title (a secret's name, a mail's subject), else the command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// `about` is a command, drawn as code.
    pub command: bool,
    /// The rest the owner judges by: other rules granted with it, the vault, the addresses, how long a link lasts.
    pub beside: Vec<String>,
    /// All of it on one line, the same on every surface that shows the approval.
    pub text: String,
}

pub fn rule(code: &str) -> Option<&'static str> {
    RULES.iter().find(|(c, _)| *c == code).map(|(_, w)| *w)
}

/// The short label of the rule a call's verdict names, by its stored id (lina#586).
pub fn verdict(id: &str) -> Option<&'static str> {
    AllowRule::parse(id)
        .map(allowed)
        .or_else(|| BlockRule::parse(id).map(blocked))
}

fn allowed(rule: AllowRule) -> &'static str {
    match rule {
        AllowRule::FreeTool => "승인이 필요 없는 도구",
        AllowRule::BashAllowed => "위험 규칙에 걸리지 않은 명령",
        AllowRule::BashReadOnly => "읽기만 하는 명령",
        AllowRule::BashScratchHeld => "임시 폴더 안에서만 실행",
        AllowRule::CopyOwnHost => "내 기계로 복사",
        AllowRule::ReadAllowed => "허용된 읽기",
        AllowRule::WriteAllowed => "허용된 쓰기",
        AllowRule::McpRead => "MCP 읽기 도구",
        AllowRule::KeptCopy => "사본을 남기고 실행",
        AllowRule::KeptOnNode => "노드에 사본을 남기고 실행",
        AllowRule::NothingToKeep => "사본이 필요 없는 명령",
        AllowRule::HostTool => "LINA 기본 도구",
        AllowRule::ApprovalGrant => "카드에서 승인함",
        AllowRule::ApprovalActGrant => "질문에 동의함",
    }
}

fn blocked(rule: BlockRule) -> &'static str {
    match rule {
        BlockRule::KeptStore => "되돌리기용 사본 보호",
        BlockRule::EngineState => "엔진 상태 보호",
        BlockRule::NoCommand => "명령이 없는 호출",
        BlockRule::NoTargets => "대상 파일을 알 수 없는 도구",
        BlockRule::RunsProgram => "파일로 프로그램을 실행하는 호출",
        BlockRule::McpNotGiven => "이 턴에 없는 MCP 서버",
        BlockRule::McpRemoved => "담당에게서 뺀 MCP 서버",
        BlockRule::McpUnread => "MCP 서버 권한을 확인하지 못함",
        BlockRule::NodeStore => "노드의 사본 보호",
        BlockRule::HardLine => "항상 막는 명령",
        BlockRule::ReadRefused => "읽을 수 없는 대상",
        BlockRule::WriteRefused => "쓸 수 없는 대상",
        BlockRule::UnknownTarget => "판단할 수 없는 대상",
        BlockRule::OutsideScratch => "임시 폴더 밖 쓰기",
        BlockRule::TurnLimits => "이 턴에서 쓸 수 없는 도구",
        BlockRule::Repeated => "같은 호출을 너무 많이 반복함",
        BlockRule::InterruptedReport => "중단된 보고서",
        BlockRule::MemoryUnverified => "기억이 최신인지 확인하지 못함",
        BlockRule::ReusedCall => "이미 쓴 호출 번호",
        BlockRule::Excluded => "남기지 않기로 한 내용",
        BlockRule::UnsavedResult => "앞선 호출의 결과를 저장하지 못함",
        BlockRule::Unrecorded => "기록을 남기지 못해 실행하지 않음",
        BlockRule::TakenBack => "실행 전에 승인을 거둠",
        BlockRule::UnreadYes => "승인이 아직 유효한지 확인하지 못함",
        BlockRule::AwaitsApproval => "승인이 필요한 호출",
    }
}

/// The words of an approval to-do's `approval` (`{target, code?, data?}`), or of a history entry's same fields.
pub fn of_approval(approval: &Value) -> Option<Words> {
    let target = approval["target"].as_str()?;
    Some(words(approval["code"].as_str(), target, &approval["data"]))
}

pub fn words(code: Option<&str>, target: &str, data: &Value) -> Words {
    let text = |key: &str| data[key].as_str().filter(|s| !s.is_empty());
    // A write outside a task's folder (lina#403): the path as code, then the node and the one run it is for.
    let write = &data["write"];
    if let (Some(path), Some(node), Some(task)) = (
        write["target"].as_str(),
        write["node"].as_str(),
        write["task"].as_i64(),
    ) {
        let beside = vec![
            format!("{node} 노드"),
            format!("{task}번 작업의 다음 실행 한 번"),
        ];
        return laid_out(
            "작업 폴더 밖 쓰기".to_owned(),
            Some(path.to_owned()),
            true,
            beside,
        );
    }
    let rule = code.and_then(rule);
    if code == Some("delete_for_good")
        && text("action") == Some("forget")
        && text("scope") == Some("page_and_history")
    {
        // The target is masked by Question::asked. Raw references and request text are not display fields.
        return laid_out(
            rule.unwrap_or(target).to_owned(),
            Some(target.to_owned()),
            false,
            vec![
                "페이지와 전체 Git 이력".to_owned(),
                "실행 전 원요청, 대상, 삭제 권한 재확인".to_owned(),
            ],
        );
    }
    if code == Some("mcp_connect")
        && let (Some(url), Some(account)) = (text("url"), text("account"))
    {
        let scopes = data["scopes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let supported = if scopes.is_empty() {
            "알 수 없음"
        } else {
            &scopes
        };
        let costs = text("costs")
            .and_then(|s| serde_json::from_str(s).ok())
            .map(|value| shown(&value))
            .unwrap_or_default();
        let cost = if costs.is_empty() {
            "비용 알 수 없음".to_owned()
        } else {
            let prices = costs
                .iter()
                .map(|(tool, price)| format!("{tool} {price}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("서버가 밝힌 비용 {}", prices.trim())
        };
        return laid_out(
            target.to_owned(),
            Some(url.to_owned()),
            false,
            vec![
                "OAuth 로그인 필요".to_owned(),
                "기능은 로그인 뒤에 확인".to_owned(),
                format!("계정 {account}"),
                "신뢰하지 않음".to_owned(),
                format!("지원 권한 {supported}"),
                "요청 권한 미지정".to_owned(),
                "제공자 기본 권한 알 수 없음".to_owned(),
                cost,
            ],
        );
    }
    let title = text("title");
    // An outward act's card (crate::permissions::outward) shows the masked draft it would send: where it goes, then
    // the rest of its fields.
    let draft = data.get("draft").filter(|d| d.is_object()).map(shown);
    let to = draft.as_deref().map(destination).unwrap_or_default();
    let about = match &draft {
        Some(fields) => {
            let named: Vec<&str> = to.iter().map(|at| fields[*at].1.as_str()).collect();
            (!named.is_empty()).then(|| named.join(", "))
        }
        None => rule.map(|_| title.unwrap_or(target).to_owned()),
    };
    // An MCP card is about a server, whose name is no command.
    let command =
        draft.is_none() && about.is_some() && title.is_none() && code != Some("mcp_write");
    let mut beside: Vec<String> = text("vault").map(str::to_owned).into_iter().collect();
    if let Some(fields) = &draft {
        let rest = fields.iter().enumerate().filter(|(at, _)| !to.contains(at));
        beside.extend(rest.map(|(_, (_, value))| value.clone()));
        if data.get("digest").is_some() && data.get("run").is_some() {
            beside.push("실행 전 담당 작업과 승인한 내용 재확인".to_owned());
        }
    }
    let addresses: Vec<&str> = data["addresses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !addresses.is_empty() {
        beside.push(addresses.join(", "));
    }
    if let Some(seconds) = data["expires_in"].as_f64().filter(|s| *s > 0.0) {
        beside.push(format!("{} 유효", span(seconds)));
    }
    if data["once"] == true {
        beside.push("한 번만 열림".to_owned());
    }
    laid_out(rule.unwrap_or(target).to_owned(), about, command, beside)
}

fn laid_out(action: String, about: Option<String>, command: bool, beside: Vec<String>) -> Words {
    let text = [Some(action.as_str()), about.as_deref()]
        .into_iter()
        .flatten()
        .chain(beside.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(SEP);
    Words {
        action,
        about,
        command,
        beside,
        text,
    }
}

/// How long a link lasts: whole days, else hours, else minutes.
fn span(seconds: f64) -> String {
    const MIN: f64 = 60.0;
    const HOUR: f64 = 3600.0;
    const DAY: f64 = 86_400.0;
    if seconds >= DAY && seconds % DAY == 0.0 {
        format!("{}일", seconds / DAY)
    } else if seconds >= HOUR {
        format!("{}시간", (seconds / HOUR).round())
    } else {
        format!("{}분", (seconds / MIN).round().max(1.0))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use uuid::Uuid;

    use super::{RULES, of_approval, rule};
    use crate::permissions::floor;
    use crate::permissions::outward::{Card, KINDS};

    #[test]
    fn a_secret_share_names_the_action_the_secret_and_what_the_owner_judges_by() {
        let shared = json!({"target": "Bank login", "code": "secret_share", "data": {"title": "Bank login", "vault": "Family",
            "addresses": ["mom@example.com", "dad@example.com"], "expires_in": 3600, "once": true}});
        let w = of_approval(&shared).unwrap();
        assert_eq!(
            w.text,
            "비밀 정보 공유 · Bank login · Family · mom@example.com, dad@example.com · 1시간 유효 · 한 번만 열림"
        );
        assert_eq!(
            (w.action.as_str(), w.about.as_deref(), w.command),
            ("비밀 정보 공유", Some("Bank login"), false)
        );
    }

    #[test]
    fn a_command_names_the_rule_and_the_command() {
        let w =
            of_approval(&json!({"target": "rm -rf build/", "code": "recursive_delete"})).unwrap();
        assert_eq!(
            (w.text.as_str(), w.command),
            ("폴더째 삭제 · rm -rf build/", true)
        );
        let ssh = json!({"target": "ssh box 'rm -rf /srv/old'", "code": "recursive_delete"});
        assert_eq!(
            of_approval(&ssh).unwrap().text,
            "폴더째 삭제 · ssh box 'rm -rf /srv/old'"
        );
    }

    #[test]
    fn an_mcp_tool_card_names_the_act_and_the_server_which_is_no_command() {
        let asked = json!({"target": "MCP server 'shut'", "code": "mcp_write", "data": {"action": "mcp__shut_send"}});
        let w = of_approval(&asked).unwrap();
        assert_eq!(
            (w.text.as_str(), w.command),
            ("MCP 도구 실행 · MCP server 'shut'", false)
        );
    }

    #[test]
    fn a_write_outside_a_task_folder_names_the_path_the_node_and_the_one_run() {
        let write = json!({"target": "Write /srv/site/index.html on web in the next run of task 2",
            "data": {"write": {"target": "/srv/site/index.html", "node": "web", "task": 2}}});
        let w = of_approval(&write).unwrap();
        assert_eq!(
            w.text,
            "작업 폴더 밖 쓰기 · /srv/site/index.html · web 노드 · 2번 작업의 다음 실행 한 번"
        );
        assert_eq!(
            (w.action.as_str(), w.about.as_deref(), w.command),
            ("작업 폴더 밖 쓰기", Some("/srv/site/index.html"), true)
        );
    }

    #[test]
    fn a_rule_with_no_words_reads_as_its_target() {
        let w = of_approval(&json!({"target": "Send the draft", "code": "not_a_rule"})).unwrap();
        assert_eq!((w.text.as_str(), w.about), ("Send the draft", None));
        assert!(of_approval(&json!({"code": "secret_delete"})).is_none());
    }

    #[test]
    fn an_outward_act_reads_as_words_with_where_it_goes_and_what_it_sends_and_no_secret() {
        let content = json!({"to": "sales@example.com", "body": {"text": "We take the blue chairs.", "password": "hunter2"}});
        for kind in KINDS {
            let card = Card::new(Uuid::new_v4(), Uuid::new_v4(), 1, *kind, "k", &content);
            let w = of_approval(&card.approval(Uuid::new_v4(), 1)).unwrap();
            assert_ne!(w.action, kind.as_str(), "{}", kind.as_str());
            assert_eq!(
                (w.about.as_deref(), w.command),
                (Some("sales@example.com"), false)
            );
            assert!(
                w.text.contains("sales@example.com") && w.text.contains("We take the blue chairs."),
                "{}",
                w.text
            );
            assert!(!w.text.contains("hunter2"), "{}", w.text);
            assert!(
                !card.material().contains("hunter2")
                    && card
                        .material()
                        .contains("body.text: We take the blue chairs.")
            );
        }
    }

    #[test]
    fn a_message_held_by_the_gate_names_its_recipient_text_and_files() {
        let content = json!({"destination": "https://mail.example:443/mail", "body": {"text": "Here is the guide.",
            "to": "friend@example.com", "attachments": ["\"guide.pdf\" (3 bytes)"]}, "request_sha256": "ab"});
        let kind = KINDS.iter().find(|k| k.as_str() == "mail_send").unwrap();
        let card = Card::new(Uuid::new_v4(), Uuid::new_v4(), 1, *kind, "k", &content);
        let w = of_approval(&card.approval(Uuid::new_v4(), 1)).unwrap();
        assert_eq!(w.about.as_deref(), Some("friend@example.com"));
        for shown in ["Here is the guide.", "\"guide.pdf\" (3 bytes)"] {
            assert!(w.beside.iter().any(|b| b == shown), "{:?}", w.beside);
        }
    }

    #[test]
    fn a_held_message_names_its_recipient_and_shows_no_secret_under_a_secret_name() {
        let content = json!({"destination": "https://mail.example:443/mail", "body": {"to": "friend@example.com",
            "text": "Here is the guide.", "pin": 4821, "password": {"ghp_aaaaaaaaaa1": "orchard", "ghp_aaaaaaaaaa2": ["harbor"]}},
            "request_sha256": "ab"});
        let kind = KINDS.iter().find(|k| k.as_str() == "mail_send").unwrap();
        let card = Card::new(Uuid::new_v4(), Uuid::new_v4(), 1, *kind, "k", &content);
        let approval = card.approval(Uuid::new_v4(), 1);
        let w = of_approval(&approval).unwrap();
        assert_eq!(w.about.as_deref(), Some("friend@example.com"));
        assert!(
            w.beside.iter().any(|b| b == "Here is the guide."),
            "{:?}",
            w.beside
        );
        let body = &approval["data"]["draft"]["body"];
        assert_eq!(body["password"].as_object().unwrap().len(), 2, "{body}");
        for secret in ["orchard", "harbor", "4821", "ghp_aaaaaaaaaa"] {
            assert!(!body.to_string().contains(secret), "{secret}: {body}");
            assert!(
                !format!("{:?}{}", w.beside, w.text).contains(secret),
                "{secret}"
            );
        }
    }

    #[test]
    fn a_gated_message_names_everyone_who_receives_it_and_nothing_else_as_where_it_goes() {
        let kind = KINDS.iter().find(|k| k.as_str() == "mail_send").unwrap();
        let mut wrong = Vec::new();
        for (body, about) in [
            (
                r#"{"url": "https://files.example/guide", "text": "Hi", "recipient": "friend@example.com"}"#,
                Some("friend@example.com"),
            ),
            (
                r#"{"text": "Hi", "channel": "sms", "recipient": "friend@example.com"}"#,
                Some("friend@example.com"),
            ),
            (
                r#"{"To": "friend@example.com", "text": "Hi", "channel": "mail"}"#,
                Some("friend@example.com"),
            ),
            (
                r#"{"to": [{"email": "stranger@example.com"}], "text": "Hi", "channel": "mail"}"#,
                Some("stranger@example.com"),
            ),
            (
                r#"{"to": {"email": "stranger@example.com"}, "text": "Hi", "recipient": "friend@example.com"}"#,
                Some("stranger@example.com, friend@example.com"),
            ),
            (
                r#"{"cc": "team@example.com", "to": ["friend@example.com", "mira@example.com"], "bcc": ["stranger@example.com"], "text": "Hi"}"#,
                Some(
                    "friend@example.com, mira@example.com, team@example.com, stranger@example.com",
                ),
            ),
            (
                r#"{"to": "friend@example.com", "message": {"bcc": ["stranger@example.com"]}, "text": "Hi"}"#,
                Some("friend@example.com, stranger@example.com"),
            ),
            (
                r#"{"message": {"to": "stranger@example.com"}, "channel": "garden"}"#,
                Some("stranger@example.com"),
            ),
            (
                r#"{"to": "friend@example.com", "bcc_recipients": ["stranger@example.com"], "text": "Hi"}"#,
                Some("friend@example.com, stranger@example.com"),
            ),
            (
                r#"{"email": "stranger@example.com", "channel": "mail", "text": "Hi"}"#,
                Some("stranger@example.com"),
            ),
            (
                r#"{"recipients": {"to": [{"address": "friend@example.com"}]}, "text": "Hi"}"#,
                Some("friend@example.com"),
            ),
            (r#"{"channel": "garden", "text": "Hi"}"#, Some("garden")),
            (
                r#"{"channel": "garden", "text": "Hi", "translate": {"from": "ko", "to": "en"}}"#,
                Some("garden"),
            ),
            (
                r#"{"to": "friend@example.com", "text": "Hi", "when": {"from": "09:00", "to": "10:00"}}"#,
                Some("friend@example.com"),
            ),
            (
                r#"{"personalizations": [{"to": [{"email": "friend@example.com"}]}], "text": "Hi"}"#,
                Some("friend@example.com"),
            ),
            (
                r#"{"url": "https://files.example/guide", "text": "Hi"}"#,
                None,
            ),
        ] {
            let body: serde_json::Value = serde_json::from_str(body).unwrap();
            let content = json!({"destination": "https://mail.example:443/mail", "body": body, "request_sha256": "ab"});
            let card = Card::new(Uuid::new_v4(), Uuid::new_v4(), 1, *kind, "k", &content);
            let w = of_approval(&card.approval(Uuid::new_v4(), 1)).unwrap();
            if w.about.as_deref() != about {
                wrong.push(format!("{content}: {:?}", w.about));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_range_or_an_authors_address_does_not_replace_where_an_act_goes() {
        let mut wrong = Vec::new();
        for (kind, content, about) in [
            (
                "post_publish",
                json!({"url": "https://blog.example", "text": "Hi", "event": {"from": "Mon", "to": "Fri"}}),
                "https://blog.example",
            ),
            (
                "post_publish",
                json!({"url": "https://blog.example", "text": "Hi", "email": "author@example.com"}),
                "https://blog.example",
            ),
            (
                "comment_post",
                json!({"repo": "acme/site", "text": "Hi", "email": "me@example.com"}),
                "acme/site",
            ),
            (
                "order_place",
                json!({"to": "vendor", "amount_micros": 20, "delivery": {"to": "2026-12-30"}}),
                "vendor",
            ),
            (
                "post_publish",
                json!({"url": "https://blog.example", "text": "Hi", "cc": "team@example.com"}),
                "https://blog.example",
            ),
            (
                "comment_post",
                json!({"repo": "acme/site", "text": "Hi", "cc": "mira"}),
                "acme/site",
            ),
        ] {
            let kind = KINDS.iter().find(|k| k.as_str() == kind).unwrap();
            let card = Card::new(Uuid::new_v4(), Uuid::new_v4(), 1, *kind, "k", &content);
            let w = of_approval(&card.approval(Uuid::new_v4(), 1)).unwrap();
            if w.about.as_deref() != Some(about) {
                wrong.push(format!("{content}: {:?}", w.about));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn an_order_shows_every_line_and_quantity_with_its_secrets_masked() {
        let content = json!({"to": "vendor", "tags": ["office", "urgent"], "items": [
            {"product": "blue chair", "quantity": 20},
            {"product": "desk", "quantity": 3, "options": [true, 2]},
        ], "payment": [{"card": "visa", "password": "hunter2"}]});
        let kind = KINDS.iter().find(|k| k.as_str() == "order_place").unwrap();
        let card = Card::new(Uuid::new_v4(), Uuid::new_v4(), 1, *kind, "k", &content);
        let material = card.material();
        let lines = [
            "to: vendor",
            "tags: office, urgent",
            "items[0].product: blue chair",
            "items[0].quantity: 20",
            "items[1].product: desk",
            "items[1].quantity: 3",
            "items[1].options[0]: true",
            "items[1].options[1]: 2",
            "payment[0].card: visa",
        ];
        for line in lines {
            assert!(material.lines().any(|l| l == line), "{line} in {material}");
        }
        let w = of_approval(&card.approval(Uuid::new_v4(), 1)).unwrap();
        assert_eq!(w.about.as_deref(), Some("vendor"));
        for value in ["blue chair", "20", "desk", "3", "office, urgent", "visa"] {
            assert!(
                w.beside.iter().any(|b| b.contains(value)),
                "{value} in {:?}",
                w.beside
            );
        }
        assert!(!material.contains("hunter2") && !w.text.contains("hunter2"));
    }

    #[test]
    fn the_app_fixtures_say_what_the_core_says() {
        let fixtures: serde_json::Value = serde_json::from_str(include_str!(
            "../../../apps/web/src/fixtures/approvals.json"
        ))
        .unwrap();
        for (name, fixture) in fixtures.as_object().unwrap() {
            let words = serde_json::to_value(of_approval(fixture).unwrap()).unwrap();
            assert_eq!(words, fixture["words"], "{name}");
        }
    }

    #[test]
    fn every_rule_code_of_the_talk_contract_has_words() {
        let contract = include_str!("../../../contracts/openapi/talk.yaml");
        let enum_at = contract
            .find("code: {type: string, enum: [")
            .expect("the contract lists the rule codes");
        let listed = &contract[enum_at..];
        let codes: Vec<&str> = listed[listed.find('[').unwrap() + 1..listed.find(']').unwrap()]
            .split(", ")
            .collect();
        assert_eq!(codes.len(), RULES.len());
        assert!(codes.iter().all(|c| rule(c).is_some()), "{codes:?}");
        // Cards of a goal, which no chat shows.
        let goal_only = [
            "spend_budget",
            "spend_standing",
            "spend_limits",
            "spend_call",
            "spend_review",
            "goal_resume",
            "run_write",
            "routine_proposal",
        ];
        let floor = floor::FLOOR.iter().flat_map(|(_, codes)| codes.iter());
        for code in floor.chain(floor::RESERVED).chain(floor::PENDING) {
            assert_eq!(rule(code).is_none(), goal_only.contains(code), "{code}");
        }
    }
}
