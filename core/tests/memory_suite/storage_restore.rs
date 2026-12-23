//! `storage backup` of a whole installation and `storage restore` into a second, clean cluster and folder (lina#2225).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use lina_core::artifacts;
use lina_core::forge::{Author, BRAIN, Change, Forge as _, Git};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::keep::channels::{self, ChannelMessage};
use lina_core::memory::pages;
use lina_core::store::{AgentId, Store};
use sha2::{Digest as _, Sha256};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::forget::insert_turn_msg;
use crate::storage_check::run_in_films;
use crate::{
    cli_err, cli_ok, connect_pg, db_init, git_cfg, lina_cli, open_conv, owner, store, support,
    tmp_dir,
};

pub(super) const FILM: &[u8] = b"a film too large for git";

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// An installation with something in each place a backup reads, and the clean machine it is restored to.
pub(super) struct Rig {
    pub db: support::Database,
    pub c: Client,
    pub target: support::Unmigrated,
    pub conversation: Uuid,
    pub dir: PathBuf,
}

impl Rig {
    pub async fn new(name: &str) -> Self {
        let db = db_init(name, &["alpha"]);
        let c = owner(&db).await;
        let dir = tmp_dir(name);
        for repo in ["inbox", "films", "brain"] {
            let (bare, work) = (
                dir.join(format!("repos/{repo}.git")),
                dir.join(format!("work-{repo}")),
            );
            fs::create_dir_all(&work).unwrap();
            git_cfg(
                &dir,
                &[],
                &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
            );
            git_cfg(&work, &[], &["init", "-q", "-b", "main"]);
            fs::write(work.join("start.md"), repo).unwrap();
            git_cfg(&work, &[], &["add", "-A"]);
            git_cfg(&work, &[], &["commit", "-q", "-m", "start"]);
            git_cfg(&work, &[], &["push", "-q", bare.to_str().unwrap(), "main"]);
        }
        let home = dir.join("home");
        for (path, bytes, mode) in [
            (format!("large-files/files/{}", sha(FILM)), FILM, 0o600),
            ("env".to_owned(), b"LINA_APP_TOKEN=synthetic\n", 0o600),
            ("skills/standup/SKILL.md".to_owned(), b"stand up", 0o644),
            ("scratch/left.txt".to_owned(), b"scratch", 0o644),
        ] {
            let path = home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        symlink("standup", home.join("skills/daily")).unwrap();

        // A run's upload that no commit holds yet, and a message that names the film.
        let run = run_in_films(&db, &c).await;
        let staged = artifacts::blob(&home, run, &Sha256::digest(b"half a scene"));
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(staged, b"half a scene").unwrap();
        ex! { c, "INSERT INTO goals.artifacts (run_id, name, sha256, bytes, large) VALUES ($1, 'scene.md', $2, 12, false)", run.0, Sha256::digest(b"half a scene").to_vec() };
        let conversation = open_conv(&c, "alpha", "app").await;
        let turn = Uuid::new_v4();
        ex! { c, "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort) VALUES ($1, $2, 'alpha', 'complete', 'test-model', 'medium')", turn, conversation };
        let native = serde_json::json!({"input": {"client": "web", "parts": [
            {"type": "text", "text": "see the film"},
            {"type": "file", "name": "film.mp4", "media_type": "video/mp4", "size": FILM.len(), "sha256": sha(FILM)},
        ]}}).to_string();
        ex! { c, "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, scope, content, content_sha256, ts, native) VALUES ('alpha:film', 'agent', 'alpha', $1, 'user', 'owner', 'agent', 'see the film', 'x', now(), $2::text::jsonb)", turn, native };

        // A cluster nobody prepared: no database and no app role.
        let target = support::unmigrated();
        target.sh("dropdb lina && psql -d postgres -v ON_ERROR_STOP=1 -c 'DROP ROLE lina_app'");
        Self {
            db,
            c,
            target,
            conversation,
            dir,
        }
    }
    pub fn backups(&self) -> PathBuf {
        self.dir.join("backups")
    }
    pub fn set(&self) -> PathBuf {
        self.backups().join(today())
    }
    pub fn new_home(&self) -> PathBuf {
        self.dir.join("new-home")
    }
    pub fn storage(&self, args: &[&str]) -> Output {
        let home = self.dir.join("home");
        lina_cli(
            &[
                ("LINA_STORE_OWNER_DSN", &self.db.owner_dsn()),
                ("LINA_STORE_DSN", &self.db.app_dsn()),
                ("LINA_HOME", home.to_str().unwrap()),
            ],
            args,
        )
    }
    pub fn backup(&self) -> Output {
        let forge = format!("file://{}/repos/{{repo}}.git", self.dir.display());
        self.storage(&[
            "storage",
            "backup",
            self.backups().to_str().unwrap(),
            "--forge",
            &forge,
        ])
    }
    pub fn new_forge(&self) -> String {
        format!("file://{}/new-repos/{{repo}}.git", self.dir.display())
    }
    pub fn restore(&self) -> Output {
        lina_cli(
            &[
                ("LINA_STORE_OWNER_DSN", &self.target.owner_dsn("lina")),
                ("LINA_STORE_DSN", &self.target.app_dsn("lina")),
                ("LINA_HOME", self.new_home().to_str().unwrap()),
            ],
            &[
                "storage",
                "restore",
                self.backups().to_str().unwrap(),
                &today(),
                "--forge",
                &self.new_forge(),
            ],
        )
    }
    pub async fn restored(&self) -> Client {
        connect_pg(&self.target.owner_dsn("lina")).await
    }
    /// Whether a reader could open anything of the restore.
    pub async fn opened(&self) -> bool {
        let c = connect_pg(&self.target.owner_dsn("postgres")).await;
        let store: bool = q1!(
            c,
            "SELECT EXISTS (SELECT FROM pg_database WHERE datname = 'lina')"
        );
        store
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub(super) fn today() -> String {
    DateTime::<Utc>::from(SystemTime::now())
        .date_naive()
        .to_string()
}

async fn counts(c: &Client) -> BTreeMap<String, i64> {
    let tables: Vec<String> = rows!(
        c,
        "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema')"
    );
    let mut counts = BTreeMap::new();
    for table in tables {
        let n = cnt!(c, table);
        counts.insert(table, n);
    }
    counts
}

fn head(repos: &Path, repo: &str) -> String {
    git_cfg(
        &repos.join(format!("{repo}.git")),
        &[],
        &["rev-parse", "main"],
    )
}

#[tokio::test]
async fn a_restore_into_a_clean_cluster_brings_the_whole_installation_back() {
    let r = Rig::new("restore_whole").await;
    let inside = r.dir.join("home/skills/sets");
    let forge = r.new_forge();
    let args = [
        "storage",
        "backup",
        inside.to_str().unwrap(),
        "--forge",
        &forge,
    ];
    let said = cli_err(&r.storage(&args));
    ok! { said.contains("choose another folder"), "{said}" };
    fs::remove_dir(&inside).unwrap();
    cli_ok(&r.backup());
    let listed = cli_ok(&r.storage(&["storage", "list", r.backups().to_str().unwrap()]));
    ok! { listed.starts_with(&format!("{}\twhole: ", today())) && listed.lines().count() == 1, "{listed}" };
    let before = counts(&r.c).await;

    cli_ok(&r.restore());
    let c = r.restored().await;
    eq! { counts(&c).await, before };
    ok! { before["talk.messages"] == 1 && before["goals.artifacts"] == 1 };
    for repo in ["inbox", "films", "brain"] {
        eq! { head(&r.dir.join("new-repos"), repo), head(&r.dir.join("repos"), repo) };
    }
    let home = r.new_home();
    let mode = |p: &str| fs::metadata(home.join(p)).unwrap().permissions().mode() & 0o777;
    eq! { fs::read(home.join(format!("large-files/files/{}", sha(FILM)))).unwrap(), FILM };
    eq! { (mode("env"), mode("skills/standup/SKILL.md")), (0o600, 0o644) };
    eq! { fs::read_to_string(home.join("skills/daily/SKILL.md")).unwrap(), "stand up" };
    ok! { !home.join("scratch").exists() && !home.join(".restoring").exists() };

    // The app role was made again with its login, its grants and its row-level security.
    let store = Store::connect(&r.target.app_dsn("lina"), 1).await.unwrap();
    let read = "SELECT m.content FROM talk.messages m JOIN talk.turns t USING (turn_id) WHERE t.conversation_id = $1";
    eq! { srows! { &store, "alpha", read, r.conversation => |x| x.get::<_, String>(0) }, ["see the film"] };
    ok! { srows! { &store, "beta", read, r.conversation => |x| x.get::<_, String>(0) }.is_empty() };
    let check = lina_cli(
        &[
            ("LINA_STORE_DSN", &r.target.app_dsn("lina")),
            ("LINA_HOME", home.to_str().unwrap()),
        ],
        &["storage", "check", "--forge", &r.new_forge()],
    );
    cli_ok(&check);
}

#[tokio::test]
async fn a_set_with_a_missing_or_damaged_payload_opens_nothing() {
    let r = Rig::new("restore_payload").await;
    cli_ok(&r.backup());
    let film = r
        .set()
        .join(format!("files/large-files/files/{}", sha(FILM)));
    fs::remove_file(&film).unwrap();
    let said = cli_err(&r.restore());
    ok! { said.contains(&sha(FILM)) && said.contains("Nothing was restored"), "{said}" };
    ok! { !r.opened().await && !r.new_home().exists() };

    // The right size and other bytes: only reading it tells.
    fs::write(&film, vec![b'x'; FILM.len()]).unwrap();
    let said = cli_err(&r.restore());
    ok! { said.contains("is damaged"), "{said}" };
    ok! { !r.opened().await };

    fs::write(&film, FILM).unwrap();
    fs::set_permissions(&film, fs::Permissions::from_mode(0o600)).unwrap();
    cli_ok(&r.restore());
    ok! { r.opened().await };
}

#[tokio::test]
async fn a_reference_the_backup_could_not_find_is_named_and_does_not_hide_a_new_loss() {
    let r = Rig::new("restore_reference").await;
    fs::remove_file(r.dir.join("home/large-files/files").join(sha(FILM))).unwrap();
    let out = r.backup();
    cli_ok(&out);
    ok! { String::from_utf8_lossy(&out.stderr).contains(&format!("pointer\ttalk\t{}", sha(FILM))), "{out:?}" };
    let said = cli_ok(&r.restore());
    ok! { said.contains(&format!("already lost before the backup: pointer\ttalk\t{}", sha(FILM))), "{said}" };
}

#[tokio::test]
async fn what_was_withdrawn_after_the_backup_is_gone_when_the_restored_store_opens() {
    let mut r = Rig::new("restore_withdrawn").await;
    let s = store(&r.db, 2).await;
    let alpha = AgentId::new("alpha");
    let brain = Git::new(
        &format!("file://{}/repos/{{repo}}.git", r.dir.display()),
        &r.dir,
    );
    let page = |title: &str| {
        format!("---\ntype: person\ntitle: {title}\n---\n\nWhat {title} said.\n").into_bytes()
    };
    brain
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/ivy.md".into(), page("Ivy")),
                ("people/oak.md".into(), page("Oak")),
            ]),
            &Author::core(),
            "Two people",
        )
        .await
        .unwrap();
    pages::sync(&s, &brain).await.unwrap();
    for (uid, said) in [
        ("alpha:tea", "I hide the tea."),
        ("alpha:jam", "I like jam."),
    ] {
        let by = Some("person:owner");
        insert_turn_msg(&r.c, r.conversation, "alpha", "complete", uid, by, said).await;
    }
    let message = |room: &str| ChannelMessage {
        channel: "slack".into(),
        account: "account".into(),
        room: room.into(),
        room_name: None,
        id: "first".into(),
        sender: "ivy".into(),
        sender_name: None,
        sender_phone: None,
        sender_mail: None,
        ts: "2026-11-01T10:00:00Z".into(),
        text: format!("Hello from {room}."),
        attachments: Vec::new(),
    };
    channels::ingest(&mut r.c, &[message("left"), message("kept")])
        .await
        .unwrap();
    ex! { r.c, "INSERT INTO permissions.pairings (pairing_id, name, token_sha256, paired_at) VALUES (gen_random_uuid(), 'phone', '\\x01', now()), (gen_random_uuid(), 'tablet', '\\x02', now())" };
    cli_ok(&r.backup());

    for (target, reach, order) in [
        (
            TargetRef::Message("alpha:tea".into()),
            Scope::Item,
            "Forget msg:alpha:tea.",
        ),
        (
            TargetRef::Page("ivy".into()),
            Scope::PageAndHistory,
            "Delete page:ivy and all its history.",
        ),
    ] {
        let (turn, ..) = insert_turn_msg(
            &r.c,
            r.conversation,
            "alpha",
            "running",
            order,
            Some("person:owner"),
            order,
        )
        .await;
        let out = forget::run(&s, Some(&brain), &alpha, turn, &[target], reach).await;
        eq! { out.unwrap().forgotten.len(), 1 };
        ex! { r.c, "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1", turn };
    }
    channels::leave_out(&mut r.c, "slack", "account", "left")
        .await
        .unwrap();
    ex! { r.c, "UPDATE permissions.pairings SET removed_at = now(), token_sha256 = NULL WHERE name = 'phone'" };
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    // Without the list nobody could know what must not come back.
    let (list, aside) = (folder.join("withdrawals.json"), folder.join("aside"));
    ok! { !fs::read_to_string(&list).unwrap().contains("hide the tea") };
    fs::rename(&list, &aside).unwrap();
    let said = cli_err(&r.restore());
    ok! { said.contains("withdrawals.json is not beside the set") && !r.opened().await, "{said}" };
    fs::rename(&aside, &list).unwrap();

    let said = cli_ok(&r.restore());
    ok! { said.contains(" 1 rooms left out, 1 access revoked"), "{said}" };
    let c = r.restored().await;
    let messages: Vec<String> =
        rows! { c, "SELECT content FROM talk.messages WHERE forgotten_at IS NULL ORDER BY 1" };
    eq! { messages, ["I like jam.", "see the film"] };
    eq! { cnt!(c, "talk.messages WHERE content LIKE '%tea%'"), 0 };
    let slugs: Vec<String> =
        rows! { c, "SELECT slug FROM memory.pages WHERE slug IN ('ivy', 'oak')" };
    eq! { slugs, ["oak"] };
    let texts: Vec<String> = rows! { c, "SELECT text FROM memory.channel_messages" };
    eq! { texts, ["Hello from kept."] };
    let paired: Vec<String> = rows! { c, "SELECT name FROM permissions.pairings WHERE removed_at IS NULL AND token_sha256 IS NOT NULL" };
    eq! { paired, ["tablet"] };
    let history = |path: &str| {
        let bare = r.dir.join("new-repos/brain.git");
        git_cfg(&bare, &[], &["log", "--all", "--format=%H", "--", path])
    };
    ok! { history("people/ivy.md").is_empty() && !history("people/oak.md").is_empty() };
}

#[tokio::test]
async fn a_restore_over_a_store_at_work_is_refused_and_changes_nothing() {
    let r = Rig::new("restore_busy").await;
    cli_ok(&r.backup());
    r.target.sh("createdb lina");
    r.target.sh("psql -d lina -c 'CREATE ROLE lina_app LOGIN'");
    let c = r.restored().await;
    batch! { c, "CREATE SCHEMA talk; CREATE SCHEMA goals; CREATE TABLE public.schema_migrations (version text);
        CREATE TABLE talk.turns (state text); CREATE TABLE goals.runs (state text);
        INSERT INTO talk.turns VALUES ('running'), ('complete'); INSERT INTO goals.runs VALUES ('checking')" };
    let said = cli_err(&r.restore());
    ok! { said.contains("1 conversation turns and 1 runs in progress"), "{said}" };
    batch! { c, "UPDATE talk.turns SET state = 'complete'; UPDATE goals.runs SET state = 'proven'" };
    let said = cli_err(&r.restore());
    ok! { said.contains("already holds data"), "{said}" };

    let lock: bool = q1!(
        c,
        "SELECT pg_try_advisory_lock(hashtextextended('lina.core', 0))"
    );
    ok! { lock };
    let said = cli_err(&r.restore());
    ok! { said.contains("lina-core running"), "{said}" };
    eq! { (cnt!(c, "talk.turns"), r.new_home().exists()), (2, false) };
}
