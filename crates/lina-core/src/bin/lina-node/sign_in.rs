use std::io::ErrorKind;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use lina_core::nodes::{SignIn, SignInOutcome, SignInReport};
use tokio::io::{self, AsyncReadExt};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

use super::{Core, PAUSE};

pub(super) async fn run(
    core: Arc<Core>,
    request: SignIn,
    binary: Option<PathBuf>,
    checked_protocol: bool,
) {
    let outcome = match (request.device, binary) {
        (false, path) => login(&request.tool, path).await,
        (true, Some(path)) if request.tool == "codex" && checked_protocol => {
            let flow = super::device_sign_in::login(&core, request.ask, &path);
            match timeout(Duration::from_secs(540), flow).await {
                Ok(Some(())) => checked("codex", &path).await,
                _ => SignInOutcome::Failed,
            }
        }
        (true, _) => SignInOutcome::Failed,
    };
    let report = report(outcome, checked_protocol);
    let path = format!("sign-ins/{}", request.ask);
    for attempt in 1..=3 {
        if core.finish_request(&path, &report).await.is_ok() {
            return;
        }
        if attempt < 3 {
            sleep(PAUSE).await;
        }
    }
    eprintln!("lina-node: could not report sign-in {}", request.ask);
}

fn report(outcome: SignInOutcome, checked_protocol: bool) -> SignInReport {
    use SignInOutcome::{Cancelled, ClaudeVerified, CodexVerified, Failed, SignedIn};

    let outcome = match (checked_protocol, outcome) {
        (true, outcome) => outcome,
        (false, CodexVerified | ClaudeVerified) => SignedIn,
        (false, Cancelled) => Cancelled,
        (false, _) => Failed,
    };
    SignInReport { outcome }
}

pub(super) fn command(binary: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn login(tool: &str, binary: Option<PathBuf>) -> SignInOutcome {
    let Some(binary) = binary else {
        return SignInOutcome::Failed;
    };
    let args: &[&str] = match tool {
        "codex" => &["login"],
        "claude" => &["auth", "login"],
        _ => return SignInOutcome::Failed,
    };
    let mut login = command(&binary);
    match timeout(Duration::from_secs(540), login.args(args).status()).await {
        Ok(Ok(status)) if status.success() => checked(tool, &binary).await,
        Ok(Ok(status)) if status.code() == Some(130) || status.signal() == Some(2) => {
            SignInOutcome::Cancelled
        }
        _ => SignInOutcome::Failed,
    }
}

async fn checked(tool: &str, binary: &Path) -> SignInOutcome {
    timeout(Duration::from_secs(10), verify(tool, binary))
        .await
        .unwrap_or(SignInOutcome::CheckFailed)
}

async fn verify(tool: &str, binary: &Path) -> SignInOutcome {
    use SignInOutcome::{CheckFailed, ClaudeVerified, CodexVerified, SignedOut, Unverified};

    let mut check = command(binary);
    match tool {
        "codex" => check.args(["login", "status"]).stderr(Stdio::piped()),
        "claude" => check.args(["auth", "status"]),
        _ => return Unverified,
    };
    let mut child = match check.spawn() {
        Ok(child) => child,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) => {
            return Unverified;
        }
        Err(_) => return CheckFailed,
    };
    // Codex also exits 1 on errors. Compare only the exact signed-out diagnostic
    // and drain the rest so a full pipe cannot stall the command.
    let mut signed_out = false;
    if let Some(mut stderr) = child.stderr.take() {
        const MARKER: &[u8] = b"Not logged in\n";
        let mut prefix = [0; MARKER.len()];
        if stderr.read_exact(&mut prefix).await.is_ok() {
            let remaining = io::copy(&mut stderr, &mut io::sink()).await;
            signed_out = prefix.as_slice() == MARKER && matches!(remaining, Ok(0));
        }
    }
    match (tool, child.wait().await.ok().and_then(|s| s.code())) {
        ("codex", Some(0)) => CodexVerified,
        ("claude", Some(0)) => ClaudeVerified,
        ("claude", Some(1)) => SignedOut,
        ("codex", Some(1)) if signed_out => SignedOut,
        _ => CheckFailed,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::test_support::TempDir;

    async fn run_fake(tool: &str, login_action: &str, status_action: &str) -> SignInOutcome {
        let dir = TempDir::new("sign-in");
        let binary = dir.path().join(tool);
        let script = format!(
            r#"#!/bin/sh
case "${{0##*/}} $*" in
    'codex login'|'claude auth login') {login_action} ;;
    'codex login status'|'claude auth status') {status_action} ;;
    *) exit 99 ;;
esac
"#
        );
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        login(tool, Some(binary)).await
    }

    #[tokio::test]
    async fn successful_login_requires_independent_tool_status() {
        for (tool, action, expected) in [
            ("codex", "exit 0", "codex_verified"),
            ("codex", "echo 'Not logged in' >&2; exit 1", "signed_out"),
            (
                "codex",
                "echo 'Not logged in' >&2; echo error >&2; exit 1",
                "check_failed",
            ),
            ("codex", "exit 1", "check_failed"),
            ("claude", "exit 0", "claude_verified"),
            ("claude", "exit 1", "signed_out"),
            ("claude", "exit 2", "check_failed"),
        ] {
            let outcome = run_fake(tool, "echo 'Not logged in' >&2; exit 0", action).await;
            let body = serde_json::to_value(report(outcome, true)).unwrap();
            assert_eq!(body["outcome"], expected, "{tool} {action}");
        }
    }

    #[tokio::test]
    async fn older_cores_only_receive_success_after_verification() {
        for (tool, login, check, expected) in [
            ("codex", "exit 0", "exit 0", "signed_in"),
            ("claude", "exit 0", "exit 0", "signed_in"),
            ("claude", "exit 0", "exit 1", "failed"),
            ("codex", "exit 0", "exit 1", "failed"),
            ("codex", "exit 1", "exit 0", "failed"),
            ("claude", "exit 130", "exit 0", "cancelled"),
            ("codex", "rm \"$0\"", "exit 0", "failed"),
        ] {
            let outcome = run_fake(tool, login, check).await;
            let body = serde_json::to_value(report(outcome, false)).unwrap();
            assert_eq!(body["outcome"], expected, "{tool} {login} {check}");
        }
        assert!(matches!(
            run_fake("codex", "rm \"$0\"", "exit 0").await,
            SignInOutcome::Unverified
        ));
    }
}
