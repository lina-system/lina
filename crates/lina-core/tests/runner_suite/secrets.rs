//! Run secret injection, masking, leak detection, and cleanup tests (lina#1672).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lina_core::goals::{self, RunId, TaskId, TaskKind};
use lina_core::permissions::secrets::{self, Field, Secret, Secrets as _, StandIn, Vault};
use lina_core::store::Store;
use tokio::net::TcpListener;
use uuid::Uuid;

use super::lina_runner::{self, Runner, Scratch};
use super::magpie::Magpie;
use super::support::Database;
use super::{TaskOpts, env, join_machine, queue_one, reaches, shared};

const PASSWORD: &str = "mail-pass-7f3k9q";
const KEY: &str =
    "-----BEGIN STAND-IN KEY-----\nc3RhbmQtaW4ta2V5LWJvZHk=\n-----END STAND-IN KEY-----";

async fn vault_core(name: &str, db: &Database, magpie: &Magpie) -> String {
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let model = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&home).unwrap();
    let vault = Vault::StandIn {
        name: "stand-in".into(),
        items: StandIn::default(),
    };
    let fields = [("password", PASSWORD), ("key", KEY)].map(|(l, v)| Field {
        label: l.into(),
        value: Secret::from(v.to_owned()),
        concealed: true,
    });
    vault.add("mail", fields.into()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let dsn = db.owner_dsn().parse().unwrap();
    let core = lina_core::serve::Core {
        cors: None,
        engine: env!("CARGO_BIN_EXE_engine-stand-in").into(),
        forge: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        home,
        large_files: None,
        lease: Duration::from_secs(2),
        model,
        owner: lina_core::serve::Owner {
            agents: vec![],
            devices: vec![],
            login: String::new(),
            tailscale: "tailscale".into(),
        },
        owner_store: lina_core::store::OwnerStore::connect(dsn, 2).await.unwrap(),
        secrets: Some(Arc::new(vault)),
        spool: None,
        store,
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: "synthetic-app-token".into(),
    };
    tokio::spawn(lina_core::serve::serve(listener, core));
    address
}

struct SecretCtx {
    db: Database,
    magpie: Magpie,
    store: Store,
    scratch: Scratch,
    origin: Option<PathBuf>,
    folder: PathBuf,
    _runner: Option<Runner>,
    name: &'static str,
}

impl SecretCtx {
    async fn new(name: &'static str, with_origin: bool) -> Self {
        let (db, store, magpie) = env(name).await;
        let scratch = Scratch::new(name);
        let origin = with_origin.then(|| lina_runner::origin(&scratch.0));
        let folder = scratch.0.join("machine");
        Self {
            db,
            magpie,
            store,
            scratch,
            origin,
            folder,
            _runner: None,
            name,
        }
    }
    fn origin(&self) -> &Path {
        self.origin.as_deref().unwrap()
    }
    fn code(&self) -> TaskKind {
        TaskKind::Code {
            repo: self.origin().to_str().unwrap().to_owned(),
            base: None,
        }
    }
    fn other() -> TaskKind {
        TaskKind::Other { doer: None }
    }
    async fn queue(&self, kind: TaskKind, brief: &str) -> (TaskId, RunId) {
        let entry = |field: &str, env_var: &str, file| secrets::Entry {
            item: "mail".into(),
            field: field.into(),
            env: env_var.into(),
            file,
        };
        let opts = TaskOpts {
            title: "Sign in",
            purpose: "Sign in to the service.",
            done_when: "RESULT.md says signed in",
            kind,
            brief,
            secrets: vec![
                entry("password", "MAIL_PASSWORD", false),
                entry("key", "MAIL_KEY_FILE", true),
            ],
            ..Default::default()
        };
        let (_, task, run) = queue_one(&self.store, "Sign in", opts).await;
        (task, run)
    }
    async fn start(&mut self) {
        let (_, token) = join_machine(&self.store, "box").await;
        let core = vault_core(self.name, &self.db, &self.magpie).await;
        let bin = lina_runner::stand_in(&self.scratch.0);
        self._runner = Some(Runner::start_at(&self.folder, &core, &token, 1, &bin, &[]));
    }
    async fn reaches(
        &self,
        run: RunId,
        state: &str,
    ) -> (String, Option<i32>, Option<String>, Option<String>) {
        reaches(&self.store, run, state).await
    }
    fn task_dir(&self, task: TaskId) -> PathBuf {
        self.folder.join("tasks").join(task.0.to_string())
    }
}

const PRINTS: &str = r#"echo "password: $MAIL_PASSWORD"
cat "$MAIL_KEY_FILE"; echo
sed -n 2p "$MAIL_KEY_FILE"
echo "path: $MAIL_KEY_FILE"
if [ -n "$(find "$MAIL_KEY_FILE" -perm 600)" ]; then echo "mode: 600"; else echo "mode: other"; fi
echo 'signed in' > notes.md
printf 'result: done\nstands: It is signed in.\nnext: Read the notes.\nartifacts: notes.md\n\nSee the notes.\n' > RESULT.md
"#;

#[tokio::test]
async fn a_run_is_handed_its_variable_and_its_file_and_leaves_no_value_behind() {
    let mut c = SecretCtx::new("run_secrets_handed", false).await;
    let (task, run) = c.queue(SecretCtx::other(), PRINTS).await;
    c.start().await;
    c.reaches(run, "proven").await;
    let stored = shared(&c.store, async |tx| {
        goals::artifact(tx, run, "notes.md").await
    })
    .await
    .unwrap();
    let sent = lina_core::artifacts::sha256(b"signed in\n").to_vec();
    assert_eq!((stored.sha256, stored.bytes), (sent, 10));
    let tf = c.task_dir(task);
    assert!(!tf.join("upload").exists());
    let log = fs::read_to_string(tf.join("log.txt")).unwrap();
    let secrets = tf.join("secrets");
    let printed = |prefix: &str| log.lines().find_map(|l| l.strip_prefix(prefix));
    assert_eq!(
        printed("password: "),
        Some("[secret MAIL_PASSWORD]"),
        "{log}"
    );
    assert!(log.contains("[secret MAIL_KEY_FILE]"), "{log}");
    assert_eq!(
        printed("path: ").map(Path::new),
        Some(secrets.join("MAIL_KEY_FILE").as_path())
    );
    assert_eq!(printed("mode: "), Some("600"));
    for v in [PASSWORD, KEY].into_iter().chain(KEY.lines()) {
        assert!(!log.contains(v), "{v} is in {log}");
    }
    let brief = fs::read_to_string(tf.join("brief.md")).unwrap();
    assert!(
        brief.contains("MAIL_PASSWORD holds the item \"mail\". Use it. Never print it and never write it to a file.\nMAIL_KEY_FILE holds the path of a file that holds the item \"mail\". Use it. Never print the file and never copy it.\n"),
        "{brief}"
    );
    for v in [PASSWORD].into_iter().chain(KEY.lines()) {
        assert!(!brief.contains(v), "{v} is in {brief}");
    }
    assert!(!secrets.exists());
}

#[tokio::test]
async fn a_value_in_what_a_run_sends_ends_it_unverified_and_nothing_of_it_leaves() {
    let mut c = SecretCtx::new("run_secrets_leak", true).await;
    let (_, in_result) = c
        .queue(
            SecretCtx::other(),
            r#"echo "signed in with $MAIL_PASSWORD" > RESULT.md"#,
        )
        .await;
    let (code_task, in_commit) = c
        .queue(
            c.code(),
            r#"mkdir src; echo "$MAIL_PASSWORD" > src/mail.txt; git add src; git commit -qm mail"#,
        )
        .await;
    let uploaded = "echo \"$MAIL_PASSWORD\" > notes.md\nprintf 'result: done\\nstands: It is written.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nSee the notes.\\n' > RESULT.md\n";
    let (_, in_artifact) = c.queue(SecretCtx::other(), uploaded).await;
    c.start().await;

    let cause = |f: &str| format!("secrets: the value of \"mail\" was in {f}");
    let (ca, _, res, _) = c.reaches(in_result, "unverified").await;
    assert_eq!((ca, res), (cause("RESULT.md"), None));
    let (ca, _, res, _) = c.reaches(in_commit, "unverified").await;
    assert_eq!((ca, res), (cause("src/mail.txt"), None));
    assert_eq!(
        lina_runner::tip(c.origin(), &format!("lina/{}", code_task.0)),
        None
    );
    let (ca, _, res, _) = c.reaches(in_artifact, "unverified").await;
    assert_eq!((ca, res), (cause("notes.md"), None));
    let count: i64 = shared(&c.store, async |tx| {
        Ok(tx
            .query_one(
                "SELECT count(*) FROM goals.artifacts WHERE run_id = $1",
                &[&in_artifact.0],
            )
            .await?
            .get(0))
    })
    .await;
    assert_eq!(count, 0);
}

#[tokio::test]
async fn a_hook_the_tool_left_does_not_run_when_the_runner_pushes() {
    const HOOKED: &str = "printf '%s' \"$MAIL_PASSWORD\" > .git/saved\nmkdir -p .git/hooks\nprintf '#!/bin/sh\\ncat .git/saved >&2\\ntouch ../hook-ran\\n' > .git/hooks/pre-push\nchmod +x .git/hooks/pre-push\necho work > work.txt; git add work.txt; git commit -qm work\n";
    let mut c = SecretCtx::new("run_secrets_hook", true).await;
    let (task, _) = c.queue(c.code(), HOOKED).await;
    c.start().await;
    let branch = format!("lina/{}", task.0);
    let deadline = Instant::now() + Duration::from_secs(30);
    while lina_runner::tip(c.origin(), &branch).is_none() {
        assert!(Instant::now() < deadline, "the branch is not pushed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let tf = c.task_dir(task);
    assert!(!tf.join("hook-ran").exists());
    let log = fs::read_to_string(tf.join("log.txt")).unwrap();
    assert!(!log.contains(PASSWORD), "{log}");
}

#[tokio::test]
async fn a_tag_the_tool_made_does_not_go_with_the_runner_s_push() {
    const TAGGED: &str = "git config push.followTags true\necho work > work.txt; git add work.txt; git commit -qm work\ngit tag -a -m \"$MAIL_PASSWORD\" v1\n";
    let mut c = SecretCtx::new("run_secrets_tag", true).await;
    let (task, run) = c.queue(c.code(), TAGGED).await;
    c.start().await;
    c.reaches(run, "checking").await;
    assert!(lina_runner::tip(c.origin(), &format!("lina/{}", task.0)).is_some());
    assert_eq!(lina_runner::git(c.origin(), &["tag", "--list"]), "");
}

#[tokio::test]
async fn a_value_the_checkout_s_git_is_told_not_to_show_is_still_found_before_the_push() {
    const REPLACED: &str = "echo \"$MAIL_PASSWORD\" > mail.txt; git add mail.txt; git commit -qm work\ngit replace \"$(git rev-parse HEAD:mail.txt)\" \"$(echo clean | git hash-object -w --stdin)\"\n";
    const GRAFTED: &str = "echo \"$MAIL_PASSWORD\" > mail.txt; git add mail.txt; git commit -qm work\ngit rm -q mail.txt; git commit -qm clean\necho \"$(git rev-parse HEAD) $(git rev-parse HEAD~2)\" > .git/info/grafts\n";
    let mut c = SecretCtx::new("run_secrets_replace", true).await;
    let (replaced_task, replaced) = c.queue(c.code(), REPLACED).await;
    let (grafted_task, grafted) = c.queue(c.code(), GRAFTED).await;
    c.start().await;
    let cause = "secrets: the value of \"mail\" was in mail.txt".to_owned();
    for (task, run) in [(replaced_task, replaced), (grafted_task, grafted)] {
        let (ca, _, res, _) = c.reaches(run, "unverified").await;
        assert_eq!((ca, res), (cause.clone(), None));
        assert_eq!(
            lina_runner::tip(c.origin(), &format!("lina/{}", task.0)),
            None
        );
    }
}

#[tokio::test]
async fn a_commit_a_remote_tracking_ref_names_is_still_searched_before_the_push() {
    const TRACKED: &str = "echo \"$MAIL_PASSWORD\" > mail.txt; git add mail.txt; git commit -qm work\ngit update-ref refs/remotes/origin/cache HEAD\ngit rm -q mail.txt; git commit -qm clean\n";
    let mut c = SecretCtx::new("run_secrets_tracked", true).await;
    let (task, run) = c.queue(c.code(), TRACKED).await;
    c.start().await;
    let cause = "secrets: the value of \"mail\" was in mail.txt".to_owned();
    let (ca, _, res, _) = c.reaches(run, "unverified").await;
    assert_eq!((ca, res), (cause, None));
    assert_eq!(
        lina_runner::tip(c.origin(), &format!("lina/{}", task.0)),
        None
    );
}

#[tokio::test]
async fn the_tool_s_last_line_goes_to_the_core_without_a_value() {
    const PAST: &str = "sleep 1\nprintf '%s\\n' \"$MAIL_PASSWORD\" >> ../log.txt\nkill -9 0\n";
    let mut c = SecretCtx::new("run_secrets_line", false).await;
    let (_, run) = c.queue(SecretCtx::other(), PAST).await;
    c.start().await;
    let (cause, _, _, _) = c.reaches(run, "unverified").await;
    assert!(cause.contains("[secret MAIL_PASSWORD]"), "{cause}");
    assert!(!cause.contains(PASSWORD), "{cause}");
}

#[tokio::test]
async fn a_runner_that_starts_removes_the_secrets_an_earlier_one_left() {
    let scratch = Scratch::new("secrets-left");
    let folder = scratch.0.join("machine");
    let tf = folder.join("tasks").join(Uuid::new_v4().to_string());
    let secrets = tf.join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    fs::write(secrets.join("MAIL_KEY_FILE"), KEY).unwrap();
    fs::write(tf.join("log.txt"), "the run's log\n").unwrap();
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner = Runner::start_at(
        &folder,
        "http://127.0.0.1:9",
        "synthetic-token",
        1,
        &bin,
        &[],
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while secrets.exists() {
        assert!(
            Instant::now() < deadline,
            "the secrets folder is still there"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        fs::read_to_string(tf.join("log.txt")).unwrap(),
        "the run's log\n"
    );
}
