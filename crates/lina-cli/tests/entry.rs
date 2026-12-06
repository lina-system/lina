//! The handoff exchange (design #1155, section 5.1), run through the built `lina` binary.
//!
//! Each case lays out an install as publication does: a copy of the entry at
//! `<case>/.hermes/bin/lina` and a stub `hermes` beside it that reports what it received.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Reports its process id, working directory, one variable and its arguments, or does what
/// `STUB` asks. A started stub leaves `started` beside itself.
const STUB: &str = r#"#!/bin/sh
: > "$(dirname "$0")/started"
case "$STUB" in
    stdin) exec cat ;;
    exit) exit 75 ;;
    term) kill -TERM $$ ;;
    pipe) kill -PIPE $$; echo survived; exit ;;
esac
printf '%s\n%s\n%s\n' "$$" "$(pwd -P)" "$PROBE"
printf '%s\0' "$@"
"#;

/// One case at a time: a process another test forks while this one writes an executable keeps
/// the file open for writing, and running it then fails with "Text file busy".
static ONE_CASE: Mutex<()> = Mutex::new(());

struct Case(PathBuf, #[allow(dead_code)] MutexGuard<'static, ()>);

impl Case {
    fn new(name: &str, stub: bool) -> Self {
        let guard = ONE_CASE.lock().unwrap_or_else(PoisonError::into_inner);
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("lina-entry-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let bin = base.join(".hermes/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(base.join("work")).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_lina"), bin.join("lina")).unwrap();
        let case = Self(base, guard);
        if stub {
            case.target(STUB);
        }
        case
    }

    fn bin(&self) -> PathBuf {
        self.0.join(".hermes/bin")
    }

    fn target(&self, text: &str) {
        let hermes = self.bin().join("hermes");
        fs::write(&hermes, text).unwrap();
        fs::set_permissions(&hermes, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn lina(&self, args: &[&OsStr], stub: &str) -> Command {
        self.start(self.bin().join("lina").as_os_str(), args, stub)
    }

    /// Starts `lina` from a shell that ignores SIGPIPE, as `trap '' PIPE` leaves its children.
    fn lina_with_sigpipe_ignored(&self, args: &[&OsStr], stub: &str) -> Command {
        let shell: [&OsStr; 2] = ["-c".as_ref(), "trap '' PIPE; exec \"$0\" \"$@\"".as_ref()];
        let mut command = self.start("/bin/sh".as_ref(), &shell, stub);
        command.arg(self.bin().join("lina")).args(args);
        command
    }

    fn start(&self, program: &OsStr, args: &[&OsStr], stub: &str) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.0)
            .env("STUB", stub)
            .current_dir(self.0.join("work"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&OsStr], stub: &str) -> Output {
        self.lina(args, stub).output().unwrap()
    }

    fn started(&self) -> bool {
        self.0.join(".hermes/bin/started").exists()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_target_replaces_the_entry_with_the_invocation_unchanged() {
    let case = Case::new("exchange", true);
    let not_utf8 = OsString::from_vec(b"w\xffrk".to_vec());
    let args: [&OsStr; 4] = ["-x".as_ref(), "has space".as_ref(), "".as_ref(), &not_utf8];
    let child = case
        .lina(&args, "report")
        .env("PROBE", "a value with spaces")
        .spawn()
        .unwrap();
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut lines = output.stdout.splitn(4, |&byte| byte == b'\n');
    let mut line = || OsStr::from_bytes(lines.next().unwrap()).to_owned();
    assert_eq!(line(), OsString::from(pid.to_string()), "process id");
    let work = fs::canonicalize(case.0.join("work")).unwrap();
    assert_eq!(line(), work.into_os_string(), "working directory");
    assert_eq!(line(), OsString::from("a value with spaces"), "environment");
    let rest = lines.next().unwrap();
    let received: Vec<&OsStr> = rest
        .strip_suffix(b"\0")
        .unwrap()
        .split(|&byte| byte == 0)
        .map(OsStr::from_bytes)
        .collect();
    assert_eq!(received, args, "arguments");
}

#[test]
fn standard_input_reaches_the_target() {
    let case = Case::new("stdin", true);
    let mut child = case
        .lina(&["chat".as_ref()], "stdin")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"one\ntwo\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.stdout, b"one\ntwo\n");
    assert!(output.status.success());
}

#[test]
fn the_exit_code_of_the_target_arrives_unchanged() {
    let output = Case::new("exit", true).run(&["status".as_ref()], "exit");
    assert_eq!(output.status.code(), Some(75));
}

#[test]
fn a_signal_that_ends_the_target_ends_the_invocation() {
    let output = Case::new("term", true).run(&["status".as_ref()], "term");
    assert_eq!(output.status.signal(), Some(15), "{:?}", output.status);
}

#[test]
fn a_missing_target_fails_in_one_line() {
    let case = Case::new("missing", false);
    let output = case.run(&["--version".as_ref()], "report");
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.ends_with('\n'), "{stderr}");
}

#[test]
fn a_target_that_is_not_a_program_fails_in_one_line() {
    // `execvp` would run such a file with /bin/sh on glibc and macOS, so an empty `hermes` would
    // make every command succeed in silence.
    let targets = [
        (
            "no interpreter line",
            STUB.strip_prefix("#!/bin/sh\n").unwrap(),
        ),
        ("empty", ""),
    ];
    for (name, text) in targets {
        let case = Case::new("not-a-program", false);
        case.target(text);
        let output = case.run(&["status".as_ref()], "report");
        assert_eq!(output.status.code(), Some(2), "{name}: {output:?}");
        assert_eq!(output.stdout, b"", "{name}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 1, "{name}: {stderr}");
        assert!(!case.started(), "{name}");
    }
}

#[test]
fn a_signal_the_caller_ignores_stays_ignored_in_the_target() {
    let output = Case::new("sigpipe", true)
        .lina_with_sigpipe_ignored(&["status".as_ref()], "pipe")
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"survived\n", "{output:?}");
    assert!(output.status.success(), "{output:?}");
}

/// The output of `child`, which must end within ten seconds.
fn finished(mut child: Child, what: &str) -> Output {
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("{what}: the entry did not end");
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn a_target_that_is_the_entry_fails_in_one_line() {
    type Lay = fn(&Case);
    let layouts: [(&str, Lay); 3] = [
        ("symlink", |case| {
            std::os::unix::fs::symlink("lina", case.bin().join("hermes")).unwrap();
        }),
        ("hard link", |case| {
            fs::hard_link(case.bin().join("lina"), case.bin().join("hermes")).unwrap();
        }),
        ("copy", |case| {
            fs::copy(case.bin().join("lina"), case.bin().join("hermes")).unwrap();
        }),
    ];
    for (name, lay) in layouts {
        let case = Case::new("self", false);
        lay(&case);
        let child = case
            .lina(&["--version".as_ref()], "report")
            .spawn()
            .unwrap();
        let output = finished(child, name);
        assert_eq!(output.status.code(), Some(2), "{name}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 1, "{name}: {stderr}");
    }
}

#[test]
fn an_unwritable_stream_ends_the_entry_without_a_panic() {
    // With SIGPIPE ignored, a write to a pipe nobody reads fails instead of ending the process.
    let unread = || {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        writer
    };
    let case = Case::new("unwritable", true);
    let status = case
        .lina_with_sigpipe_ignored(&["--print-entry".as_ref(), "status".as_ref()], "report")
        .stdout(unread())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1), "the record: {status:?}");
    drop(case);
    let case = Case::new("unwritable", false);
    let status = case
        .lina_with_sigpipe_ignored(&["--version".as_ref()], "report")
        .stderr(unread())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2), "a missing target: {status:?}");
}

#[test]
fn a_fifo_among_the_files_the_entry_reads_hands_off_at_once() {
    let rows = [
        (".lina/config.yaml", "config_unreadable"),
        ("managed/config.yaml", "config_unreadable"),
        (".lina/.env", "home_undecided"),
        (".lina/active_profile", "home_undecided"),
        (".env", "home_undecided"),
        (".git/HEAD", "build_mismatch"),
        (".git/hermes-update.lock", "install_busy"),
    ];
    for (fifo, cause) in rows {
        let case = Case::new("fifo", true);
        for dir in [".lina", "managed", ".git"] {
            fs::create_dir_all(case.0.join(dir)).unwrap();
        }
        let head = case.0.join(".git/HEAD");
        fs::write(&head, format!("{}\n", lina_cli::BUILD_SHA)).unwrap();
        if fifo == ".git/HEAD" {
            fs::remove_file(&head).unwrap();
        }
        let made = Command::new("mkfifo").arg(case.0.join(fifo)).status();
        assert!(made.unwrap().success(), "{fifo}");
        let child = case
            .lina(&["--print-entry".as_ref(), "status".as_ref()], "report")
            .env("HERMES_MANAGED_DIR", case.0.join("managed"))
            .spawn()
            .unwrap();
        let output = finished(child, fifo);
        assert!(output.status.success(), "{fifo}: {output:?}");
        let record = String::from_utf8(output.stdout).unwrap();
        let expected = format!("\"cause\":\"{cause}\"");
        assert!(record.contains(&expected), "{fifo}: {record}");
    }
}

#[test]
fn print_entry_answers_in_one_line_without_the_target() {
    let case = Case::new("print", true);
    let output = case.run(&["--print-entry".as_ref(), "status".as_ref()], "report");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.matches('\n').count(), 1, "{stdout}");
    assert!(stdout.starts_with("{\"entry\":\"rust\","), "{stdout}");
    assert!(stdout.ends_with("}\n"), "{stdout}");
    assert_eq!(output.stderr, b"");
    assert!(!case.started());
}
