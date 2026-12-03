use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use lina_core::work::Permissions;
use serde_json::Value;
use tokio::process::Command;
use tokio::time::timeout;

const DRIVER: &str = "/Applications/LINA Helper.app/Contents/Helpers/cua-driver";

const ASK: Duration = Duration::from_secs(10);

const NO_REEXEC: &str = "CUA_DRIVER_CLI_TELEMETRY_CHILD";

pub async fn read() -> Permissions {
    if !cfg!(target_os = "macos") {
        return Permissions::default();
    }
    let driver = Path::new(DRIVER);
    if !driver.is_file() {
        return Permissions::default();
    }
    ask(Command::new(driver), ASK).await
}

async fn ask(mut command: Command, limit: Duration) -> Permissions {
    command
        .args(["permissions", "status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    driver_env(&mut command);
    let Ok(child) = command.spawn() else {
        return Permissions::default();
    };
    match timeout(limit, child.wait_with_output()).await {
        Ok(Ok(output)) => from_status(&output.stdout),
        _ => Permissions::default(),
    }
}

fn driver_env(command: &mut Command) {
    command.env_clear();
    if let Some(home) = env::var_os("HOME") {
        command.env("HOME", home);
    }
    if let Some(user) = env::var_os("USER") {
        command.env("USER", user);
    }
    command.env("PATH", "/usr/bin:/bin");
    let tmp = env::var_os("TMPDIR").unwrap_or_else(|| OsString::from("/tmp"));
    command.env("TMPDIR", tmp);
    command.env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "0");
    command.env(NO_REEXEC, "1");
    command.env("CUA_DRIVER_HOST_BUNDLE_ID", "app.lina-os.helper");
}

fn from_status(stdout: &[u8]) -> Permissions {
    let Ok(value) = serde_json::from_slice::<Value>(stdout) else {
        return Permissions::default();
    };
    let Some(object) = value.as_object() else {
        return Permissions::default();
    };
    let holds = |name| object.get(name).and_then(Value::as_bool) == Some(true);
    Permissions::new(holds("screen_recording"), holds("accessibility"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    /// A stand-in driver, run by `/bin/sh` and never executed itself: a test thread that forks while the script is
    /// still open for writing would make its exec fail with "Text file busy".
    struct StandIn(PathBuf);

    impl StandIn {
        fn new(name: &str, body: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "lina-runner-permissions-{name}-{}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("driver");
            fs::write(&path, body).unwrap();
            Self(path)
        }

        fn command(&self) -> Command {
            let mut command = Command::new("/bin/sh");
            command.arg(&self.0);
            command
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    fn reported(permissions: &Permissions) -> serde_json::Value {
        serde_json::to_value(permissions).unwrap()
    }

    #[tokio::test]
    async fn a_grant_is_reported_only_when_the_driver_says_it_holds() {
        let one = StandIn::new(
            "one",
            "printf '%s' '{\"accessibility\": true, \"screen_recording\": false, \"screen_recording_capturable\": true}'\n",
        );
        let report = ask(one.command(), Duration::from_secs(2)).await;
        assert_eq!(reported(&report), json!(["accessibility"]));

        let both = StandIn::new(
            "both",
            "printf '%s' '{\"accessibility\": true, \"screen_recording\": true}'\nexit 1\n",
        );
        let report = ask(both.command(), Duration::from_secs(2)).await;
        assert_eq!(
            reported(&report),
            json!(["screen_recording", "accessibility"])
        );

        let neither = StandIn::new("neither", "printf '%s' '{\"accessibility\": false}'\n");
        let report = ask(neither.command(), Duration::from_secs(2)).await;
        assert_eq!(reported(&report), json!([]));
    }

    #[tokio::test]
    async fn a_driver_that_does_not_answer_reports_neither_grant() {
        let garbage = StandIn::new("garbage", "printf '%s' 'nope'\n");
        let report = ask(garbage.command(), Duration::from_secs(2)).await;
        assert_eq!(reported(&report), json!([]));

        let asleep = StandIn::new("asleep", "exec sleep 30\n");
        let report = ask(asleep.command(), Duration::from_millis(200)).await;
        assert_eq!(reported(&report), json!([]));

        let missing = std::env::temp_dir().join(format!(
            "lina-runner-permissions-missing-{}",
            std::process::id()
        ));
        let report = ask(Command::new(missing), Duration::from_secs(2)).await;
        assert_eq!(reported(&report), json!([]));
    }

    #[tokio::test]
    async fn this_host_reports_no_grant_unless_it_is_macos() {
        if cfg!(target_os = "macos") {
            return;
        }
        assert_eq!(read().await, Permissions::default());
    }
}
