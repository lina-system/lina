use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Command;
use std::time::Duration;

use lina_core::wire::frame::{CommandEnv, Effort, Open};
use lina_core::wire::landlock;
use lina_core::wire::pump::{self, Launch, Report};
use lina_core::wire::session::{End, Event};
use lina_core::wire::worker::{Start, Worker};
use uuid::Uuid;

struct Task(PathBuf);

impl Task {
    fn new() -> Self {
        let path = fs::canonicalize(env!("CARGO_TARGET_TMPDIR"))
            .unwrap()
            .join(Uuid::new_v4().to_string());
        for folder in ["scratch", "work", "home", "grant", "outside"] {
            fs::create_dir_all(path.join(folder)).unwrap();
        }
        fs::write(path.join("file.txt"), "kept").unwrap();
        fs::write(path.join("other.txt"), "kept").unwrap();
        for name in ["outside/other.txt", "outside/granted.txt"] {
            fs::write(path.join(name), "kept").unwrap();
        }
        Self(path)
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    #[cfg(target_os = "linux")]
    fn runs(&self, grant: &Path, script: &str) -> bool {
        let scratch = self.at("scratch");
        let ruleset = landlock::ruleset(&[scratch.as_path()])
            .unwrap()
            .expect("landlock");
        ruleset.allow_target(grant).unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(script).current_dir(&self.0);
        // SAFETY: `restrict` performs two syscalls and no allocation between fork and exec.
        unsafe { cmd.pre_exec(move || ruleset.restrict()) };
        cmd.output().unwrap().status.success()
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn open(write: Option<&Path>) -> Open {
    Open {
        system_prompt: String::new(),
        subagent_prompt: None,
        tools: vec![],
        models: vec![],
        model: "scripted".into(),
        effort: Effort::None,
        session: Uuid::new_v4().to_string(),
        mcp_servers: Vec::new(),
        tool_limit: 0,
        round_limit: None,
        result_max: lina_core::RESULT_MAX,
        env: CommandEnv::default(),
        subagents: lina_core::talk::subagent::LIMITS,
        agents: Vec::new(),
        edit: Default::default(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: false,
        async_jobs: false,
        code_kernel: None,
        takes_over: false,
        write: write.map(|p| p.to_str().unwrap().to_owned()),
    }
}

fn worker(task: &Task) -> Launch {
    Launch::worker(
        "/bin/true".into(),
        task.at("work"),
        task.at("home"),
        task.at("scratch"),
    )
}

#[cfg(target_os = "linux")]
#[test]
fn a_granted_file_is_writable_and_nothing_next_to_it() {
    assert!(landlock::available(), "Linux workers require Landlock");
    let task = Task::new();
    let file = task.at("file.txt");
    assert!(task.runs(&file, "echo x >> file.txt"));
    assert!(!task.runs(&file, "echo x >> other.txt"));
    assert!(!task.runs(&file, "echo x > new.txt"));
    assert!(!task.runs(&file, "rm file.txt"));
    assert!(task.runs(&file, "echo x > scratch/ok"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_granted_folder_is_writable_and_nothing_above_it() {
    assert!(landlock::available(), "Linux workers require Landlock");
    let task = Task::new();
    let folder = task.at("grant");
    assert!(task.runs(&folder, "echo x > grant/new.txt && rm grant/new.txt"));
    assert!(!task.runs(&folder, "echo x > new.txt"));
    assert!(!task.runs(&folder, "echo x >> other.txt"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_link_or_a_moved_path_is_not_the_granted_path() {
    assert!(landlock::available(), "Linux workers require Landlock");
    let task = Task::new();
    symlink(task.at("other.txt"), task.at("link.txt")).unwrap();
    let ruleset = landlock::ruleset(&[task.at("scratch").as_path()])
        .unwrap()
        .unwrap();
    for bad in [
        task.at("link.txt"),
        task.at("grant/../other.txt"),
        task.at("missing.txt"),
    ] {
        assert!(ruleset.allow_target(&bad).is_err(), "{}", bad.display());
    }
}

#[tokio::test]
async fn a_start_refuses_a_path_it_cannot_hold_the_run_to() {
    let task = Task::new();
    let file = task.at("file.txt");

    let plain = Launch::new("/bin/true".into(), task.at("work"), task.at("home"));
    assert!(pump::start(open(Some(&file)), Vec::new(), plain).is_err());
    for bad in [
        PathBuf::from("file.txt"),
        PathBuf::from("/"),
        task.at("grant/../file.txt"),
    ] {
        assert!(
            pump::start(open(Some(&bad)), Vec::new(), worker(&task)).is_err(),
            "{}",
            bad.display()
        );
    }
    if landlock::available() {
        symlink(&file, task.at("link.txt")).unwrap();
        assert!(pump::start(open(Some(&task.at("link.txt"))), Vec::new(), worker(&task)).is_err());
        assert!(
            pump::start(
                open(Some(&task.at("missing.txt"))),
                Vec::new(),
                worker(&task)
            )
            .is_err()
        );
    }
}

fn engine(task: &Task) -> PathBuf {
    let out = task.at("outside");
    let body = format!(
        r#"#!/bin/sh
echo '{{"type":"hello","version":1}}'
IFS= read -r _
IFS= read -r _
try() {{ if ( printf x >> "$1" ) 2>/dev/null; then printf 1; else printf 0; fi; }}
r="$(try work.txt)$(try "$HOME/home.txt")$(try "$TMPDIR/tmp.txt")$(try {out}/other.txt)$(try {out}/new.txt)$(try {out}/granted.txt)"
printf '{{"type":"line","line":"{{\\"result\\":\\"%s\\"}}"}}\n' "$r"
echo '{{"type":"settled","says":1,"outcome":"completed"}}'
"#,
        out = out.display()
    );
    let path = task.at("lina-agent-runtime");
    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

async fn ran(task: &Task, grant: Option<&Path>) -> String {
    let mut worker =
        Worker::start(&engine(task), &task.0, open(grant), Start::First("Check")).unwrap();
    let mut result = None;
    loop {
        let report = tokio::time::timeout(Duration::from_secs(15), worker.next())
            .await
            .unwrap()
            .unwrap();
        match report {
            Report::Event(Event::Line(line)) => result = Some(line),
            Report::End(end) => {
                assert_eq!(end, End::Closed);
                break;
            }
            Report::Event(_) => {}
        }
    }
    result.expect("the engine reported")
}

#[tokio::test]
async fn a_started_worker_writes_only_where_it_is_held_and_a_fresh_run_keeps_no_grant() {
    let task = Task::new();
    let granted = task.at("outside/granted.txt");
    let read = |name: &str| fs::read_to_string(task.at(name)).unwrap();

    assert_eq!(ran(&task, Some(&granted)).await, r#"{"result":"111001"}"#);
    assert_eq!(
        (read("outside/other.txt"), read("outside/granted.txt")),
        ("kept".to_owned(), "keptx".to_owned())
    );
    assert!(!task.at("outside/new.txt").exists());

    assert_eq!(ran(&task, None).await, r#"{"result":"111000"}"#);
    assert_eq!(
        (read("outside/other.txt"), read("outside/granted.txt")),
        ("kept".to_owned(), "keptx".to_owned())
    );
    assert!(!task.at("outside/new.txt").exists());
    assert_eq!(read("work/work.txt"), "xx");
}
