use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use lina_core::nodes::{SignIn, SignInOutcome, SignInReport};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

use super::{Core, PAUSE};

pub(super) async fn run(core: Arc<Core>, request: SignIn, binary: Option<PathBuf>) {
    let report = SignInReport {
        outcome: login(&request.tool, binary).await,
    };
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

async fn login(tool: &str, binary: Option<PathBuf>) -> SignInOutcome {
    let Some(binary) = binary else {
        return SignInOutcome::Failed;
    };
    let args: &[&str] = match tool {
        "codex" => &["login"],
        "claude" => &["auth", "login"],
        _ => return SignInOutcome::Failed,
    };
    // Only the tool's own browser flow may handle login data.
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match timeout(Duration::from_secs(540), command.status()).await {
        Ok(Ok(status)) if status.success() => SignInOutcome::SignedIn,
        Ok(Ok(status)) if status.code() == Some(130) || status.signal() == Some(2) => {
            SignInOutcome::Cancelled
        }
        _ => SignInOutcome::Failed,
    }
}
