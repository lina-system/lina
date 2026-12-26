//! `storage backup` of a whole installation and `storage restore` into a second, clean cluster and folder (lina#2225).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, Utc};
use lina_core::artifacts;
use lina_core::backup::{self, Disk};
use lina_core::channels::intake::{self, ChannelMessage};
use lina_core::forge::{Author, BRAIN, Change, Forge as _, Git};
use lina_core::memory::exclusion::Change as Exclusion;
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::habits;
use lina_core::memory::impact::{self, Input};
use lina_core::memory::milestones::MilestoneId;
use lina_core::memory::ontology::Consumer;
use lina_core::memory::pages;
use lina_core::memory::{Extract, Person, Refiner};
use lina_core::nodes::{self, INVITE_LIFE, NodeChange};
use lina_core::permissions::mcp_oauth::{GrantId, GrantKey, GrantRecord, GrantStore, TokenPair};
use lina_core::permissions::write_grant::{self, Write};
use lina_core::store::{AgentId, OwnerStore, Store};
use lina_core::talk::change_exclusion;
use lina_core::withdrawals;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::forget::insert_turn_msg;
use crate::magpie::{Magpie, Reply};
use crate::migrate::{move_ledger, number_of, store_below};
use crate::milestones::{MAKE, WRITE, line, project};
use crate::server::{self, Core, OWNER_ADDRESS, TOKEN};
use crate::storage_check::run_in_films;
use crate::storage_schedule::{calls, program, raised};
use crate::{
    cli_err, cli_ok, connect_pg, db_init, git_cfg, lina_cli, open_conv, owner, read_json, store,
    support, tmp_dir,
};

pub(super) const FILM: &[u8] = b"a film too large for git";

pub(super) fn sha(bytes: &[u8]) -> String {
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
            ("assets/avatar.png".to_owned(), b"a picture", 0o644),
            ("notes.md".to_owned(), b"a note", 0o644),
        ] {
            let path = home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        symlink("standup", home.join("skills/daily")).unwrap();
        symlink("moved-away.txt", home.join("gone.md")).unwrap();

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
    /// The names in the backup folder that begin with a day, each with that day.
    fn days(&self) -> Vec<(String, String)> {
        let Ok(found) = fs::read_dir(self.backups()) else {
            return Vec::new();
        };
        found
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter_map(|name| {
                let day = name.split('.').next()?.to_owned();
                day.parse::<NaiveDate>().ok().map(|_| (day, name))
            })
            .collect()
    }
    /// The day of the newest set, as the backup named it: the clock can be past midnight since.
    pub fn day(&self) -> String {
        self.days().into_iter().max().unwrap().0
    }
    pub fn set(&self) -> PathBuf {
        self.backups().join(self.day())
    }
    /// Runs a backup that shares its day with the newest set there. When midnight passes first, the sets of that day
    /// become sets of the new one, and the backup runs once more in place of the one that was alone there.
    pub fn same_day(&self, backup: impl Fn() -> Output) -> Output {
        let had = self.days().into_iter().max();
        let out = backup();
        let (Some((had, _)), now) = (had, self.day()) else {
            return out;
        };
        if had == now {
            return out;
        }
        let at = |name: &str| self.backups().join(name);
        for (_, name) in self.days().iter().filter(|(day, _)| *day == now) {
            fs::remove_dir_all(at(name)).unwrap();
        }
        for (_, name) in self.days().iter().filter(|(day, _)| *day == had) {
            fs::rename(at(name), at(&name.replace(&had, &now))).unwrap();
        }
        self.same_day(backup)
    }
    pub fn forge(&self) -> String {
        format!("file://{}/repos/{{repo}}.git", self.dir.display())
    }
    pub fn new_home(&self) -> PathBuf {
        self.dir.join("new-home")
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lina-core"));
        command
            .args(args)
            .env("LINA_STORE_OWNER_DSN", self.db.owner_dsn())
            .env("LINA_STORE_DSN", self.db.app_dsn())
            .env("LINA_HOME", self.dir.join("home"));
        command
    }
    pub fn storage(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    pub fn backup_command(&self) -> Command {
        let forge = self.forge();
        let folder = self.backups();
        self.command(&[
            "storage",
            "backup",
            folder.to_str().unwrap(),
            "--forge",
            &forge,
        ])
    }
    pub fn backup(&self) -> Output {
        self.backup_command().output().unwrap()
    }
    /// In the new `LINA_HOME`, as docs/operations/install.md has it.
    pub fn new_forge(&self) -> String {
        format!("file://{}/new-home/repos/{{repo}}.git", self.dir.display())
    }
    /// Runs `storage` with `args` as the new server does.
    fn new_server(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lina-core"));
        command
            .arg("storage")
            .args(args)
            .args(["--forge", &self.new_forge()])
            .env("LINA_STORE_OWNER_DSN", self.target.owner_dsn("lina"))
            .env("LINA_STORE_DSN", self.target.app_dsn("lina"))
            .env("LINA_HOME", self.new_home());
        command
    }
    fn restore_command(&self, day: &str) -> Command {
        self.new_server(&["restore", self.backups().to_str().unwrap(), day])
    }
    pub fn restore_set(&self, day: &str) -> Output {
        self.restore_command(day).output().unwrap()
    }
    pub fn restore(&self) -> Output {
        self.restore_set(&self.day())
    }
    /// A restore that runs `first` when it starts to fill the database.
    fn restore_after(&self, first: &str) -> Command {
        let (bin, path) = (self.dir.join("bin"), std::env::var("PATH").unwrap());
        fs::create_dir_all(&bin).unwrap();
        let tool = bin.join("pg_restore");
        let script = format!("#!/bin/sh\nPATH='{path}'\n{first}\nexec pg_restore \"$@\"\n");
        fs::write(&tool, script).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = self.restore_command(&self.day());
        command.env("PATH", format!("{}:{path}", bin.display()));
        command
    }
    /// Runs a restore that stops after its last rename, because a store came to be meanwhile, which then goes again.
    async fn stop_a_restore(&self) {
        let first = format!(
            "psql '{}' -qc 'CREATE DATABASE lina' >&2 && psql '{}' -qc 'CREATE TABLE theirs ()' >&2 || exit 1",
            self.target.owner_dsn("postgres"),
            self.target.owner_dsn("lina")
        );
        let said = cli_err(&self.restore_after(&first).output().unwrap());
        ok! { said.contains("already holds data"), "{said}" };
        let left = |p: &str| self.new_home().join(p).exists();
        ok! { left("env") && left("skills/standup") && left("repos/inbox.git") };
        let server = connect_pg(&self.target.owner_dsn("postgres")).await;
        batch! { server, "DROP DATABASE lina" };
    }
    /// The person orders `target` forgotten, in a turn of its own.
    pub async fn forget(
        &self,
        s: &Store,
        brain: &Git,
        target: TargetRef,
        reach: Scope,
        order: &str,
    ) {
        let (agent, by) = ("alpha", Some("person:owner"));
        let said = insert_turn_msg(
            &self.c,
            self.conversation,
            agent,
            "running",
            order,
            by,
            order,
        );
        let (turn, ..) = said.await;
        let agent = AgentId::new(agent);
        let out = forget::run(s, Some(brain), &agent, turn, &[target], reach).await;
        eq! { out.unwrap().forgotten.len(), 1 };
        ex! { self.c, "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1", turn };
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

/// The reporting role and the database as [`a_restore_into_a_clean_cluster_brings_the_whole_installation_back`] sets
/// them up: a group that holds nothing itself, settings, and who may connect.
async fn access(c: &Client) -> Vec<String> {
    rows! { c, "SELECT 'member ' || pg_has_role('r2225_report', 'r2225_group', 'MEMBER')
        UNION ALL SELECT 'connect ' || r || ' ' || has_database_privilege(r, current_database(), 'CONNECT') FROM unnest(ARRAY['r2225_group', 'r2225_report', 'lina_app']) AS r
        UNION ALL SELECT concat_ws(' ', 'setting', s.setrole::regrole, s.setdatabase <> 0, one) FROM pg_db_role_setting s, unnest(s.setconfig) AS one
            WHERE s.setrole = 'r2225_report'::regrole OR s.setdatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
        ORDER BY 1" }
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
    fs::remove_dir_all(&inside).unwrap();
    batch! { r.c, "CREATE ROLE r2225_audit; CREATE POLICY r2225_audit ON talk.messages FOR SELECT TO r2225_audit USING (false);
        CREATE ROLE r2225_group; CREATE ROLE r2225_report LOGIN; GRANT r2225_group TO r2225_report;
        GRANT SELECT ON world.agents TO r2225_report; ALTER ROLE r2225_report SET search_path = talk, \"$user\";
        ALTER ROLE r2225_report SET role = r2225_group;
        DO $$ BEGIN
            EXECUTE format('REVOKE CONNECT ON DATABASE %I FROM PUBLIC', current_database());
            EXECUTE format('GRANT CONNECT ON DATABASE %I TO lina_app, r2225_report', current_database());
            EXECUTE format('ALTER DATABASE %I SET work_mem = %L', current_database(), '5MB');
            EXECUTE format('ALTER ROLE r2225_report IN DATABASE %I SET statement_timeout = %L', current_database(), '7s');
        END $$" };
    let accessed = access(&r.c).await;
    ok! { accessed.len() == 8 && accessed.contains(&"connect r2225_group false".to_owned()), "{accessed:?}" };
    let pipe = r.dir.join("pipe");
    cli_ok(&Command::new("mkfifo").arg(&pipe).output().unwrap());
    symlink(&pipe, r.dir.join("home/pipe.md")).unwrap();
    let backup = tokio::process::Command::from(r.backup_command())
        .kill_on_drop(true)
        .output();
    let backup = tokio::time::timeout(std::time::Duration::from_secs(120), backup).await;
    cli_ok(&backup.expect("the backup waits for a pipe").unwrap());
    let listed = cli_ok(&r.storage(&["storage", "list", r.backups().to_str().unwrap()]));
    ok! { listed.starts_with(&format!("{}\twhole: ", r.day())) && listed.lines().count() == 1, "{listed}" };
    let before = counts(&r.c).await;

    let said = cli_ok(&r.restore());
    let (_, closing) = said.split_once("\nrestored: ").unwrap();
    for name in [
        "spending",
        "--os-only",
        "mcp.json",
        "calendar",
        "outside messages",
        "routines",
        "goals",
        "notices",
        "World",
        "self refiner",
    ] {
        ok! { closing.contains(name), "{name}: {said}" };
    }
    let c = r.restored().await;
    eq! { counts(&c).await, before };
    eq! { access(&c).await, accessed };
    ok! { before["talk.messages"] == 1 && before["goals.artifacts"] == 1 };
    for repo in ["inbox", "films", "brain"] {
        eq! { head(&r.dir.join("new-home/repos"), repo), head(&r.dir.join("repos"), repo) };
    }
    let home = r.new_home();
    let mode = |p: &str| fs::metadata(home.join(p)).unwrap().permissions().mode() & 0o777;
    eq! { fs::read(home.join(format!("large-files/files/{}", sha(FILM)))).unwrap(), FILM };
    eq! { (mode("env"), mode("skills/standup/SKILL.md")), (0o600, 0o644) };
    eq! { fs::read_to_string(home.join("skills/daily/SKILL.md")).unwrap(), "stand up" };
    ok! { !home.join("scratch").exists() && !home.join(".restoring").exists() };
    // What the default agent keeps in the home itself.
    eq! { fs::read_to_string(home.join("assets/avatar.png")).unwrap(), "a picture" };
    eq! { fs::read_to_string(home.join("notes.md")).unwrap(), "a note" };
    eq! { fs::read_link(home.join("gone.md")).unwrap(), Path::new("moved-away.txt") };
    eq! { fs::read_link(home.join("pipe.md")).unwrap(), pipe };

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

/// Every membership in the group with its options, whichever of them this version of PostgreSQL has: before 16 the member
/// itself says whether it inherits.
async fn memberships(c: &Client) -> Vec<String> {
    rows! { c, "SELECT concat_ws(' ', u.rolname, u.rolinherit, (to_jsonb(m) - '{oid,roleid,member,grantor}'::text[])::text)
    FROM pg_auth_members m JOIN pg_roles u ON u.oid = m.member WHERE m.roleid = 'r3106_group'::regrole ORDER BY 1" }
}

#[tokio::test]
async fn a_restore_keeps_the_options_of_a_membership_and_refuses_one_that_differs() {
    let r = Rig::new("restore_members").await;
    batch! { r.c, "CREATE ROLE r3106_group; CREATE ROLE r3106_plain; CREATE ROLE r3106_admin NOINHERIT;
        GRANT SELECT ON world.agents TO r3106_plain, r3106_admin;
        GRANT r3106_group TO r3106_plain; GRANT r3106_group TO r3106_admin WITH ADMIN OPTION;
        DO $$ BEGIN
            IF current_setting('server_version_num')::int >= 160000 THEN
                EXECUTE 'GRANT r3106_group TO r3106_admin WITH INHERIT FALSE, SET FALSE';
            END IF;
        END $$" };
    let had = memberships(&r.c).await;
    eq! { had.len(), 2 };
    cli_ok(&r.backup());

    // The new cluster already lets the plain member hand the group on. The set does not.
    let server = connect_pg(&r.target.owner_dsn("postgres")).await;
    batch! { server, "CREATE ROLE r3106_group; CREATE ROLE r3106_plain; GRANT r3106_group TO r3106_plain WITH ADMIN OPTION" };
    let said = cli_err(&r.restore());
    for line in [
        "not in the restored store: membership of r3106_plain in r3106_group admin=false",
        "not in the set: membership of r3106_plain in r3106_group admin=true",
    ] {
        ok! { said.contains(line) && !r.opened().await, "{said}" };
    }
    batch! { server, "REVOKE ADMIN OPTION FOR r3106_group FROM r3106_plain" };
    cli_ok(&r.restore());
    eq! { memberships(&r.restored().await).await, had };

    // A set of an earlier version knows no options. It is restored as before and says so.
    let manifest = r.set().join("manifest.json");
    let mut earlier = read_json(&manifest);
    earlier["rights"].as_object_mut().unwrap().remove("members");
    for role in earlier["rights"]["roles"].as_array_mut().unwrap() {
        role.as_object_mut().unwrap().remove("inherit");
    }
    fs::write(&manifest, earlier.to_string()).unwrap();
    batch! { server, "DROP DATABASE lina" };
    fs::remove_dir_all(r.new_home()).unwrap();
    let said = r.restore();
    cli_ok(&said);
    let said = String::from_utf8_lossy(&said.stderr);
    ok! { said.contains("options of its role memberships were not compared"), "{said}" };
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
async fn a_set_that_is_not_what_its_manifest_says_opens_nothing() {
    let r = Rig::new("restore_differs").await;
    cli_ok(&r.backup());
    let (manifest, list) = (
        r.set().join("manifest.json"),
        r.backups().join("withdrawals.json"),
    );
    let (whole, kept) = (read_json(&manifest), read_json(&list));
    let write = |path: &Path, json: &Value| fs::write(path, json.to_string()).unwrap();
    // The payload of the path through a link is in the set, so only the path speaks against it.
    let outside = r.dir.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::create_dir(r.set().join("files/out")).unwrap();
    fs::copy(
        r.set().join("files/env"),
        r.set().join("files/out/escaped.txt"),
    )
    .unwrap();
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit, &str); 8] = [
        (
            "a table with another row",
            |m| {
                let tables = m["database"]["tables"].as_array_mut().unwrap();
                let messages = tables.iter_mut().find(|t| t["table"] == "messages");
                let rows = &mut messages.unwrap()["rows"];
                *rows = (rows.as_i64().unwrap() + 1).into();
            },
            "not the one backed up",
        ),
        (
            "a grant the dump lacks",
            |m| {
                let held = m["rights"]["held"].as_array_mut().unwrap();
                held.push("relation talk.messages nobody SELECT".into());
            },
            "not in the restored store: relation talk.messages nobody SELECT",
        ),
        (
            "a grant the manifest lacks",
            |m| _ = m["rights"]["held"].as_array_mut().unwrap().pop(),
            "not in the set: ",
        ),
        (
            "another commit",
            |m| {
                for repo in m["repositories"].as_array_mut().unwrap() {
                    repo["refs"]["refs/heads/main"] = "0".repeat(40).into();
                }
            },
            "its refs are not the ones the backup read",
        ),
        (
            "another dump",
            |m| m["dump"]["sha256"] = "0".repeat(64).into(),
            "db.dump of the set is damaged",
        ),
        (
            "a path through a link",
            |m| {
                let files = m["files"].as_array_mut().unwrap();
                let link =
                    serde_json::json!({"path": "out", "mode": 511, "link": "../../../outside"});
                let mut file = files[0].clone();
                file["path"] = "out/escaped.txt".into();
                files.extend([link, file]);
            },
            "out/escaped.txt would be written outside its place",
        ),
        (
            "a path out of its place",
            |m| m["files"][0]["path"] = "../../../escaped.txt".into(),
            "would be written outside its place",
        ),
        (
            "a repository out of its place",
            |m| m["repositories"][0]["name"] = "../escaped".into(),
            "../escaped would be written outside its place",
        ),
    ];
    for (what, edit, refusal) in edits {
        let mut other = whole.clone();
        edit(&mut other);
        write(&manifest, &other);
        let said = cli_err(&r.restore());
        ok! { said.contains(refusal) && !r.opened().await, "{what}: {said}" };
    }
    ok! { !outside.join("escaped.txt").exists() };
    write(&manifest, &whole);
    let mut other = kept.clone();
    other["installation"] = Uuid::new_v4().to_string().into();
    write(&list, &other);
    let said = cli_err(&r.restore());
    ok! { said.contains("is another installation's") && !r.opened().await, "{said}" };
    write(&list, &kept);
    cli_ok(&r.restore());
}

#[tokio::test]
async fn a_restore_cut_at_its_list_runs_again_and_a_finished_one_keeps_its_files() {
    let r = Rig::new("restore_list").await;
    cli_ok(&r.backup());
    let (home, stage) = (r.new_home(), r.new_home().join(".restoring"));
    fs::create_dir_all(&stage).unwrap();
    fs::write(stage.join("made.json.partial"), "{\"pat").unwrap();
    cli_ok(&r.restore());

    // The restore was stopped after it opened the store, and the server has written since.
    let live = home.join("skills/new.md");
    fs::write(&live, "written since").unwrap();
    fs::create_dir(&stage).unwrap();
    let list =
        serde_json::json!({"paths": [home.join("skills"), home.join("env")], "opening": true});
    fs::write(stage.join("made.json"), list.to_string()).unwrap();
    let c = connect_pg(&r.target.owner_dsn("postgres")).await;
    batch! { c, "ALTER DATABASE lina RENAME TO elsewhere" };
    let said = cli_err(&r.restore());
    ok! { said.contains("is not empty") && live.exists() && home.join("env").exists(), "{said}" };
}

#[tokio::test]
async fn a_restored_server_leaves_the_backups_of_the_original_alone() {
    let r = Rig::new("restore_copy").await;
    let folder = r.backups();
    let folder = folder.to_str().unwrap();
    fs::create_dir(folder).unwrap();
    r.db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    cli_ok(&r.storage(&["storage", "schedule", folder]));
    cli_ok(&r.backup());
    cli_ok(&r.restore());

    let (original, copy) = (
        store(&r.db, 1).await,
        Store::connect(&r.target.app_dsn("lina"), 1).await.unwrap(),
    );
    let launch = program(&r.dir, "exit 0");
    let now = DateTime::<Utc>::from(SystemTime::now());
    backup::pass(&copy, &launch, &mut Disk::default(), now)
        .await
        .unwrap();
    let said = raised(&copy, "backup:").await;
    ok! { said.len() == 1 && said[0].1.contains("another copy of this server"), "{said:?}" };
    // The general advice, a backup by hand, would replace the original's set.
    let advice = "SELECT recommend FROM goals.todos WHERE starts_with(once_key, 'backup:')";
    let advice: Vec<String> = srows! { &copy, "alpha", advice };
    ok! { advice.len() == 1 && advice[0].starts_with("Choose another folder"), "{advice:?}" };
    eq! { calls(&r.dir), 0 };
    backup::pass(&original, &launch, &mut Disk::default(), now)
        .await
        .unwrap();
    eq! { calls(&r.dir), 1 };

    // A backup the person runs gives the folder to the new server.
    cli_ok(&r.new_server(&["backup", folder]).output().unwrap());
    let later = now + chrono::Duration::days(1);
    backup::pass(&original, &launch, &mut Disk::default(), later)
        .await
        .unwrap();
    eq! { calls(&r.dir), 1 };
    backup::pass(&copy, &launch, &mut Disk::default(), later)
        .await
        .unwrap();
    eq! { calls(&r.dir), 2 };
}

#[tokio::test]
async fn a_reference_the_backup_could_not_find_is_named_and_does_not_hide_a_new_loss() {
    let r = Rig::new("restore_reference").await;
    fs::remove_file(r.dir.join("home/large-files/files").join(sha(FILM))).unwrap();
    let out = r.backup();
    cli_ok(&out);
    eq! { cli_ok(&out), format!("lost\tpointer\ttalk\t{}\n", sha(FILM)) };
    let listed = cli_ok(&r.storage(&["storage", "list", r.backups().to_str().unwrap()]));
    ok! { listed.contains("\twhole but for 1 files that were already lost: "), "{listed}" };

    // The staged upload is gone from the set and from its manifest, as if the backup had not seen the loss.
    let manifest = r.set().join("manifest.json");
    let whole = read_json(&manifest);
    let mut lacks = whole.clone();
    let files = lacks["files"].as_array_mut().unwrap();
    files.retain(|f| {
        f.get("file").is_none() || !f["path"].as_str().unwrap().starts_with("artifacts/")
    });
    ok! { files.len() < whole["files"].as_array().unwrap().len() };
    fs::write(&manifest, lacks.to_string()).unwrap();
    let said = cli_err(&r.restore());
    ok! { said.contains("scene.md") && said.contains("names what nothing holds") && !r.opened().await, "{said}" };
    fs::write(&manifest, whole.to_string()).unwrap();
    let said = cli_ok(&r.restore());
    ok! { said.contains(&format!("already lost before the backup: pointer\ttalk\t{}", sha(FILM))), "{said}" };
}

#[tokio::test]
async fn what_was_withdrawn_after_the_backup_is_gone_when_the_restored_store_opens() {
    let mut r = Rig::new("restore_withdrawn").await;
    let s = store(&r.db, 2).await;
    let brain = Git::new(&r.forge(), &r.dir);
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
    intake::ingest(&mut r.c, &[message("left"), message("kept")])
        .await
        .unwrap();
    ex! { r.c, "INSERT INTO permissions.pairings (pairing_id, name, token_sha256, paired_at) VALUES (gen_random_uuid(), 'phone', '\\x01', now()), (gen_random_uuid(), 'tablet', '\\x02', now())" };
    ex! { r.c, "INSERT INTO permissions.pairings (pairing_id, name, paired_at, removed_at) VALUES (gen_random_uuid(), 'old', now(), now())" };
    ex! { r.c, "INSERT INTO permissions.passkeys (credential_id, public_key, name, registered_by) SELECT convert_to(name, 'UTF8'), decode(repeat('00', 65), 'hex'), name, '{}' FROM unnest(ARRAY['lost key', 'kept key']) AS name" };
    ex! { r.c, "INSERT INTO public.push_subscriptions (subscription_id, endpoint, p256dh, auth, pairing_id)
    SELECT md5(name), 'https://push.example.invalid/' || name, decode(repeat('00', 65), 'hex'), decode(repeat('00', 16), 'hex'), pairing_id FROM permissions.pairings" };
    ex! { r.c, "INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary) SELECT 'alpha', $1, 'act:' || act, act FROM unnest(ARRAY['mail', 'pay', 'post']) AS act", r.conversation };
    ex! { r.c, "INSERT INTO permissions.desk_grants (agent_id, repo, path, born, can, granted_by) SELECT 'alpha', 'films', path, 'x', 'read', '{}' FROM unnest(ARRAY['cast.md', 'plot.md']) AS path" };
    ex! { r.c, "WITH asked AS (INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, shown_at)
            SELECT gen_random_uuid(), 'alpha', what, '', 'agent', now() FROM unnest(ARRAY['mail', 'notes']) AS what RETURNING todo_id, what)
        INSERT INTO permissions.mcp_registrations (registration_id, agent_id, route, account, url, oauth)
            SELECT todo_id, 'alpha', what, 'owner', 'https://' || what || '.example.invalid', '{}' FROM asked" };
    // Approved, and removed before it was saved: the list does not know it.
    ex! { r.c, "INSERT INTO permissions.mcp_installs (approval_id, answer_id, agent_id, client, proposal) VALUES (gen_random_uuid(), 1, 'alpha', 'web', '{}')" };
    cli_ok(&r.backup());
    ex! { r.c, "UPDATE permissions.mcp_installs SET pending = false" };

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
        r.forget(&s, &brain, target, reach, order).await;
    }
    intake::leave_out(&mut r.c, "slack", "account", "left")
        .await
        .unwrap();
    ex! { r.c, "UPDATE permissions.pairings SET removed_at = now(), token_sha256 = NULL WHERE name = 'phone'" };
    ex! { r.c, "UPDATE permissions.passkeys SET removed_at = now() WHERE name = 'lost key'" };
    ex! { r.c, "UPDATE permissions.call_grants SET revoked_at = clock_timestamp() WHERE summary = 'pay'" };
    ex! { r.c, "UPDATE permissions.call_grants SET used_at = clock_timestamp() WHERE summary = 'mail'" };
    ex! { r.c, "UPDATE permissions.desk_grants SET revoked_at = now(), revoked_by = '{}' WHERE path = 'cast.md'" };
    ex! { r.c, "UPDATE permissions.mcp_registrations SET revoked_at = now() WHERE route = 'mail'" };
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    // Without the list nobody could know what must not come back.
    let (list, aside) = (folder.join("withdrawals.json"), folder.join("aside"));
    ok! { !fs::read_to_string(&list).unwrap().contains("hide the tea") };
    eq! { fs::metadata(&list).unwrap().permissions().mode() & 0o777, 0o600 };
    fs::rename(&list, &aside).unwrap();
    let said = cli_err(&r.restore());
    ok! { said.contains("withdrawals.json is not beside the set") && !r.opened().await, "{said}" };
    fs::rename(&aside, &list).unwrap();

    let said = cli_ok(&r.restore());
    ok! { said.contains(" 1 rooms left out, 6 access revoked"), "{said}" };
    let c = r.restored().await;
    let messages: Vec<String> =
        rows! { c, "SELECT content FROM talk.messages WHERE forgotten_at IS NULL ORDER BY 1" };
    eq! { messages, ["I like jam.", "see the film"] };
    eq! { cnt!(c, "talk.messages WHERE content LIKE '%tea%'"), 0 };
    let slugs: Vec<String> =
        rows! { c, "SELECT slug FROM memory.pages WHERE slug IN ('ivy', 'oak')" };
    eq! { slugs, ["oak"] };
    let texts: Vec<String> = rows! { c, "SELECT text FROM channels.messages" };
    eq! { texts, ["Hello from kept."] };
    let paired: Vec<String> = rows! { c, "SELECT name FROM permissions.pairings WHERE removed_at IS NULL AND token_sha256 IS NOT NULL" };
    eq! { paired, ["tablet"] };
    let passkeys: Vec<String> =
        rows! { c, "SELECT name FROM permissions.passkeys WHERE removed_at IS NULL" };
    eq! { passkeys, ["kept key"] };
    // No notice goes to a device that was removed, before the backup or after it.
    let pushed: Vec<String> = rows! { c, "SELECT endpoint FROM public.push_subscriptions" };
    eq! { pushed, ["https://push.example.invalid/tablet"] };
    let approved: Vec<String> = rows! { c, "SELECT summary FROM permissions.call_grants WHERE revoked_at IS NULL AND used_at IS NULL" };
    let shared: Vec<String> =
        rows! { c, "SELECT path FROM permissions.desk_grants WHERE revoked_at IS NULL" };
    eq! { (approved, shared), (vec!["post".to_owned()], vec!["plot.md".to_owned()]) };
    let servers: Vec<String> =
        rows! { c, "SELECT route FROM permissions.mcp_registrations WHERE revoked_at IS NULL" };
    eq! { servers, ["notes"] };
    eq! { cnt!(c, "permissions.mcp_installs WHERE pending"), 0 };
    // No new message gets the id of one that was lost with the old server.
    let last = "SELECT last_value FROM pg_sequences WHERE format('%I.%I', schemaname, sequencename)::regclass = pg_get_serial_sequence('talk.messages', 'message_id')::regclass";
    let (is, was): (i64, i64) = (q1!(c, last), q1!(r.c, last));
    eq! { is, was };
    let history = |path: &str| {
        let bare = r.dir.join("new-home/repos/brain.git");
        git_cfg(&bare, &[], &["log", "--all", "--format=%H", "--", path])
    };
    ok! { history("people/ivy.md").is_empty() && !history("people/oak.md").is_empty() };
}

/// An upgrade's way back leaves the repositories as they are, so they hold what was written after the forget (lina#2052).
#[tokio::test]
async fn a_store_put_back_in_place_drops_what_was_forgotten_and_leaves_a_newer_page_of_that_name() {
    let r = Rig::new("restore_reapply").await;
    let s = store(&r.db, 2).await;
    let brain = Git::new(&r.forge(), &r.dir);
    let write = async |text: &str| {
        let page = format!("---\ntype: person\ntitle: Ivy\n---\n\n{text}\n").into_bytes();
        let files = [("people/ivy.md".to_owned(), page.clone())];
        brain
            .commit(BRAIN, Change::Write(&files), &Author::core(), "Ivy")
            .await
            .unwrap();
        pages::sync(&s, &brain).await.unwrap();
        page
    };
    write("Ivy hides the tea.").await;
    let settings = |mail: bool, outside: &str| {
        serde_json::json!({"channels": {"mail": mail}, "channel_readers": {"mail": {"item": "Mail"}},
            "intake": {"accept_mode": {"outside": outside}}})
    };
    set_settings(&r.c, &settings(true, "auto")).await;
    // Approved, and removed before it was saved: the list does not know it.
    ex! { r.c, "INSERT INTO permissions.mcp_installs (approval_id, answer_id, agent_id, client, proposal) VALUES (gen_random_uuid(), 1, 'alpha', 'web', '{}')" };
    cli_ok(&r.backup());
    ex! { r.c, "UPDATE permissions.mcp_installs SET pending = false" };
    set_settings(&r.c, &settings(false, "observe")).await;
    let page = TargetRef::Page("ivy".into());
    let order = "Delete page:ivy and all its history.";
    r.forget(&s, &brain, page, Scope::PageAndHistory, order)
        .await;
    let newer = write("Ivy likes jam.").await;
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    let place = support::unmigrated();
    place.sh("dropdb --force lina && createdb lina");
    let script = r.dir.join("put-back.sql");
    let dump = r.set().join("db.dump");
    let read = Command::new("pg_restore")
        .arg("-f")
        .args([&script, &dump])
        .output();
    cli_ok(&read.unwrap());
    // `pg_restore` 17 and later writes this setting, which an older store does not know.
    let sql = fs::read_to_string(&script).unwrap();
    fs::write(&script, sql.replace("SET transaction_timeout = 0;\n", "")).unwrap();
    let put_back = Command::new("psql")
        .args([&place.owner_dsn("lina"), "-qv", "ON_ERROR_STOP=1", "-f"])
        .arg(&script)
        .output();
    cli_ok(&put_back.unwrap());
    let c = connect_pg(&place.owner_dsn("lina")).await;
    let old = "memory.pages WHERE compiled_truth LIKE '%hides the tea%'";
    ok! { cnt!(c, old) == 1 };
    let reapply = || {
        let mut command = r.command(&["storage", "reapply", folder.to_str().unwrap()]);
        command.env("LINA_STORE_OWNER_DSN", place.owner_dsn("lina"));
        cli_ok(&command.output().unwrap())
    };
    eq! { cnt!(c, "permissions.mcp_installs WHERE pending"), 1 };
    let said = reapply();
    ok! { said.contains("1 forgotten"), "{said}" };
    eq! { cnt!(c, old), 0 };
    eq! { cnt!(c, "permissions.mcp_installs WHERE pending"), 0, "the first start would save it" };
    let (read, accept) = intake_switches(&c).await;
    eq! { read, Vec::<String>::new() };
    eq! { accept, serde_json::json!({"outside": "observe"}) };
    // Settings newer than the list stay.
    set_settings(&c, &settings(true, "auto")).await;
    reapply();
    let (read, accept) = intake_switches(&c).await;
    eq! { read, ["mail"] };
    eq! { accept, serde_json::json!({"outside": "auto"}) };
    let opened = Store::connect(&place.app_dsn("lina"), 2).await.unwrap();
    pages::sync(&opened, &brain).await.unwrap();
    eq! { brain.read(BRAIN, None, "people/ivy.md").await.unwrap(), newer };
}

#[tokio::test]
async fn what_was_excluded_or_released_after_the_backup_is_so_in_the_restored_store() {
    let r = Rig::new("restore_excluded").await;
    let s = store(&r.db, 2).await;
    let order = async |uid: &str, change: Exclusion, detail: &str, words: &str| {
        let by = Some("person:owner");
        let (turn, ..) =
            insert_turn_msg(&r.c, r.conversation, "alpha", "running", uid, by, words).await;
        let (agent, home) = (AgentId::new("alpha"), r.dir.join("home"));
        change_exclusion(&s, &home, &agent, turn, change, detail, &[])
            .await
            .unwrap();
        ex! { r.c, "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1", turn };
    };
    let folder = r.backups();
    let listed = || {
        cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
        fs::read_to_string(folder.join("withdrawals.json")).unwrap()
    };
    fs::create_dir_all(&folder).unwrap();
    let list = listed();
    ok! { list.contains("\"format\": 1,"), "an earlier program can apply it: {list}" };
    let keep_no_code = "From now on, don't keep my door code.";
    order("alpha:1", Exclusion::Exclude, "door code", keep_no_code).await;
    cli_ok(&r.backup());
    let again = "You can keep my door code again.";
    order("alpha:2", Exclusion::Release, "door code", again).await;
    let keep_no_room = "My studio room number is QZ4471. Don't keep my studio room number.";
    order(
        "alpha:3",
        Exclusion::Exclude,
        "studio room number",
        keep_no_room,
    )
    .await;
    let list = listed();
    ok! { list.contains("\"format\": 2,"), "an earlier program would pass over the exclusions: {list}" };
    ok! { list.contains("studio room number") && !list.contains("QZ4471"), "{list}" };

    let said = cli_ok(&r.restore());
    ok! { said.contains(" 2 exclusions,"), "{said}" };
    let c = r.restored().await;
    let active: Vec<String> =
        rows! { c, "SELECT scope FROM memory.exclusions WHERE released_at IS NULL" };
    eq! { active, ["studio room number"] };
    let words = "My studio room number is KX2031.";
    let by = Some("person:owner");
    let (turn, ..) =
        insert_turn_msg(&c, r.conversation, "alpha", "running", "alpha:4", by, words).await;
    ex! { c, "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1", turn };
    eq! { cnt!(c, "talk.messages WHERE content LIKE '%KX2031%'"), 0 };
}

#[tokio::test]
async fn a_restore_that_leaves_no_passkey_for_approvals_says_how_to_give_them_again() {
    let r = Rig::new("restore_no_passkey").await;
    let add = "INSERT INTO permissions.passkeys (credential_id, public_key, name, registered_by) VALUES (convert_to($1, 'UTF8'), decode(repeat('00', 65), 'hex'), $1, '{}')";
    ex! { r.c, add, "first" };
    ex! { r.c, "INSERT INTO public.settings (rev, by, base, settings) VALUES (1, '{\"kind\": \"cli\"}', 0, '{\"approvals\": {\"passkey\": true}}')" };
    cli_ok(&r.backup());
    ex! { r.c, add, "second" };
    ex! { r.c, "UPDATE permissions.passkeys SET removed_at = now() WHERE name = 'first'" };
    cli_ok(&r.storage(&["storage", "withdrawals", r.backups().to_str().unwrap()]));

    let said = cli_ok(&r.restore());
    ok! { said.contains(withdrawals::NO_PASSKEY_LEFT), "{said}" };
    let c = r.restored().await;
    eq! { cnt!(c, "permissions.passkeys WHERE removed_at IS NULL"), 0 };
    let dsn = r.target.app_dsn("lina");
    cli_ok(&lina_cli(&[("LINA_STORE_DSN", &dsn)], &["passkey", "off"]));
    let on: Option<bool> = q1!(
        c,
        "SELECT (settings #>> '{approvals,passkey}')::boolean FROM public.settings ORDER BY rev DESC LIMIT 1"
    );
    ok! { on != Some(true) };
}

/// The store's clock, which also dates what is forgotten.
async fn clock(c: &Client) -> String {
    q1!(
        c,
        "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
    )
}

/// Lets the extract refiner read all that is new. `facts` is what the model says of each message, in the order they are
/// read: the message's key, who and what.
async fn learn(s: &Store, c: &Client, facts: &[(&str, &str, &str)]) {
    let mut replies = Vec::new();
    for (key, who, what) in facts {
        let source: String = q1!(
            c,
            "SELECT coalesce((SELECT 'chan:' || message_id FROM channels.messages WHERE key = $1), 'msg:' || $1)",
            key
        );
        let said = serde_json::json!({"source_id": source, "who": who, "when": "2026-01-01", "what": what});
        replies.push(Reply::Stream(vec![said.to_string()], None));
    }
    let mock = Magpie::start(replies);
    let model = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let (job, agent) = (Extract::Remaining, AgentId::new("alpha"));
    while let Some(batch) = sc!(s, "alpha", |tx| job.next(tx).await) {
        let output = job.refine(&model, &agent, &batch).await.unwrap();
        sc!(s, "alpha", |tx| job.store(tx, batch, output).await);
    }
    eq! { mock.requests().len(), facts.len() };
}

#[tokio::test]
async fn what_was_forgotten_is_not_learned_again_from_a_message_that_is_read_again() {
    let mut r = Rig::new("restore_learned").await;
    let s = store(&r.db, 2).await;
    let brain = Git::new(&r.forge(), &r.dir);
    let message = |id: &str, sender: &str, ts: &str| ChannelMessage {
        channel: "slack".into(),
        account: "account".into(),
        room: "room".into(),
        room_name: None,
        id: id.into(),
        sender: sender.into(),
        sender_name: None,
        sender_phone: None,
        sender_mail: None,
        ts: ts.into(),
        text: format!("The words of {id}."),
        attachments: Vec::new(),
    };
    // What `lina-core keep` stores of a line of the collector's spool.
    let collect = async |c: &Client, uid: &str, ts: &str| {
        ex! { c, "INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id, ts)
        VALUES ($1, 'messages', 'agents', 'user', 'The words of ' || $1, 'x', 'messages:room', $2::text::timestamptz)", uid, ts }
    };
    // The owner takes part in the room, and the account is read from now on.
    let mine = message("mine", "account", "2026-01-01T00:00:00Z");
    intake::ingest(&mut r.c, &[mine]).await.unwrap();
    ex! { r.c, "UPDATE channels.messages SET history_read = true" };
    for name in ["Ivy", "Oak"] {
        let page = "SELECT memory.page_for('person', $1, '{}', false, true)";
        sc!(&s, "alpha", |tx| {
            tx.execute(page, &[&name]).await?;
            Ok(())
        });
    }
    let bees = message("bees", "oak", &clock(&r.c).await);
    intake::ingest(&mut r.c, &[bees]).await.unwrap();
    learn(&s, &r.c, &[("bees", "Oak", "Oak keeps bees.")]).await;
    cli_ok(&r.backup());

    let sent = clock(&r.c).await;
    let lost = ["move", "again", "hens", "boat"].map(|id| message(id, "ivy", &sent));
    intake::ingest(&mut r.c, &lost).await.unwrap();
    collect(&r.c, "figs", &sent).await;
    let facts = [
        ("figs", "Elm", "Elm grows figs."),
        ("move", "Ivy", "Ivy moved to Oslo."),
        ("again", "Oak", "Oak keeps bees."),
        ("hens", "Oak", "Oak keeps hens."),
        ("boat", "Oak", "Oak bought a boat."),
    ];
    learn(&s, &r.c, &facts).await;
    let page = TargetRef::Page("person:Ivy".into());
    r.forget(&s, &brain, page, Scope::Item, "Delete page:person:Ivy.")
        .await;
    for (_, _, what) in [facts[0], facts[2], facts[3]] {
        let line: i64 = q1!(
            r.c,
            "SELECT line_id FROM memory.lines WHERE text = $1",
            what
        );
        let order = format!("Forget line:{line}.");
        r.forget(&s, &brain, TargetRef::Line(line), Scope::Item, &order)
            .await;
    }
    let later = clock(&r.c).await;
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    let list = fs::read_to_string(folder.join("withdrawals.json")).unwrap();
    let words = ["Oslo", "bees", "hens", "figs", "The words"];
    ok! { words.iter().all(|word| !list.contains(word)), "{list}" };

    cli_ok(&r.restore());
    let mut c = r.restored().await;
    let copy = Store::connect(&r.target.app_dsn("lina"), 2).await.unwrap();
    // The readers go on from what the backup has, and then there is news.
    intake::ingest(&mut c, &lost).await.unwrap();
    let news = ["cafe", "eggs"].map(|id| message(id, "ivy", &later));
    intake::ingest(&mut c, &news).await.unwrap();
    collect(&c, "figs", &sent).await;
    collect(&c, "plums", &later).await;
    let [figs, moved, again, hens, _] = facts;
    // Nothing on the page came from this one, so only the time it was sent speaks against it.
    let boat = ("boat", "Ivy", "Ivy bought a boat.");
    let new = [
        ("plums", "Elm", "Elm grows plums."),
        ("cafe", "Ivy", "Ivy opened a cafe."),
        ("eggs", "Oak", "Oak sells eggs."),
    ];
    learn(
        &copy,
        &c,
        &[figs, new[0], moved, again, hens, boat, new[1], new[2]],
    )
    .await;
    let texts: Vec<String> = rows! { c, "SELECT text FROM memory.lines ORDER BY line_id" };
    let has = |(_, _, what): (&str, &str, &str)| texts.iter().any(|text| text == what);
    ok! { !has(moved) && !has(boat), "a forgotten page is learned again: {texts:?}" };
    ok! { !has(hens), "a forgotten line is learned again: {texts:?}" };
    ok! { !has(again), "a forgotten line is learned again from what repeated it: {texts:?}" };
    ok! { !has(figs), "a forgotten line is learned again from a kept message: {texts:?}" };
    ok! { new.into_iter().all(has), "what was sent after the forget is not learned: {texts:?}" };
}

/// Lets `job` read all it has not read. The model answers from what it is shown.
async fn read_all<J: Refiner>(
    s: &Store,
    job: J,
    mut answer: impl FnMut(&str) -> Value + Send + 'static,
) {
    let mock = Magpie::answering(move |request| {
        let shown = request.body["messages"][1]["content"].as_str().unwrap();
        Reply::Stream(vec![answer(shown).to_string()], None)
    });
    let model = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    while let Some(batch) = sc!(s, "alpha", |tx| job.next(tx).await) {
        let output = job.refine(&model, &AgentId::new("alpha"), &batch).await;
        let output = output.unwrap();
        sc!(s, "alpha", |tx| job.store(tx, batch, output).await);
    }
}

/// What the model draws from the conversation: `(words of a message, fact, whom it is about)`.
async fn converse(s: &Store, facts: &[(&'static str, &'static str, &'static str)]) {
    let facts = facts.to_vec();
    let answer = move |shown: &str| {
        if let Some((_, drawn)) = shown.split_once("Conclusions:") {
            let all: Vec<_> = (1..=drawn.trim().lines().count()).collect();
            return serde_json::json!({"supported": all});
        }
        let said: Vec<_> = shown.split("<message ").skip(1).collect();
        let fact = |(words, fact, about): (&str, &str, &str)| {
            let n = said.iter().position(|one| one.contains(words))? + 1;
            Some(serde_json::json!({"text": fact, "messages": [n], "about": about}))
        };
        let facts: Vec<_> = facts.iter().copied().filter_map(fact).collect();
        serde_json::json!({"conclusions": facts})
    };
    read_all(s, Person::nightly(lina_core::world::read::served), answer).await;
}

/// What the model draws from the tool results: `(name, exact words of the result, fact, its date)`. The name is the
/// topic too, so a fact of a later date takes the place of the one before.
async fn read_results<const N: usize>(
    s: &Store,
    facts: [(&'static str, &'static str, &'static str, &'static str); N],
) {
    let answer = move |shown: &str| {
        let (name, quote, fact, date) = facts.into_iter().find(|f| shown.contains(f.1)).unwrap();
        let fact = serde_json::json!({"kind": "company", "name": name, "date": date, "fact": fact, "quote": quote, "subject_key": name});
        serde_json::json!({"facts": [fact]})
    };
    read_all(s, Extract::Remaining, answer).await;
}

#[tokio::test]
async fn what_was_forgotten_is_not_learned_again_from_what_was_unread_at_the_backup() {
    let r = Rig::new("restore_unread").await;
    let s = store(&r.db, 2).await;
    let brain = Git::new(&r.forge(), &r.dir);
    for (uid, said) in [
        ("alpha:ivy", "My friend Ivy moved to Oslo."),
        ("alpha:figs", "I grow figs at home."),
        ("alpha:korean", "Let us speak Korean here."),
        ("alpha:brief", "Keep the answers brief."),
    ] {
        let by = Some("person:owner");
        insert_turn_msg(&r.c, r.conversation, "alpha", "complete", uid, by, said).await;
    }
    let keep = async |uid: &str, body: &str| {
        let turn = Uuid::new_v4();
        ex! { r.c, "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort) VALUES ($1, $2, 'alpha', 'running', 'test-model', 'medium')", turn, r.conversation };
        ex! { r.c, "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id) VALUES ($1, 'agent', 'alpha', 'tool', 'read', 'x', $2)", uid, turn };
        ex! { r.c, "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
        SELECT 'alpha', turn_id, message_id, 'file', uid, encode(sha256(convert_to($2::text, 'UTF8')), 'hex'), octet_length($2::text), $2 FROM talk.messages WHERE uid = $1", uid, body };
        ex! { r.c, "UPDATE talk.turns SET state = 'complete', ended_at = now() WHERE turn_id = $1", turn };
    };
    // One fact is known before the backup and told again after it.
    keep("alpha:fern-1", "Fern has a goat in July.").await;
    let fern = [("in July", "2026-07-01"), ("in August", "2026-08-01")]
        .map(|(quote, date)| ("Fern", quote, "Fern keeps a goat.", date));
    read_results(&s, [fern[0]]).await;
    let page = "organization:Fern";
    let text = "Fern and the goat.";
    eq! { ex!(r.c, "UPDATE memory.pages SET compiled_truth = $2 WHERE slug = $1", page, text), 1 };
    for (uid, body) in [
        ("alpha:fern-2", "Fern still has the goat in August."),
        ("alpha:acme", "Acme delivered 42 units."),
        ("alpha:birch", "Birch opened a mill."),
        ("alpha:dale-1", "Dale leased the barn in March."),
        ("alpha:dale-2", "Dale still has the barn in April."),
        ("alpha:elm-1", "Elm hired a cook in May."),
        ("alpha:elm-2", "Elm still has the cook in June."),
        ("alpha:cedar", "Cedar makes chairs in Turku."),
    ] {
        keep(uid, body).await;
    }
    cli_ok(&r.backup());

    let figs = ("grow figs", "The person grows figs.", "person");
    let ivy = ("moved to Oslo", "Ivy moved to Oslo.", "person");
    let korean = ("speak Korean", "We speak Korean.", "us");
    converse(&s, &[ivy, figs, korean]).await;
    let day = "2026-01-01";
    let birch = ("Birch", "Birch opened a mill", "Birch runs a mill.", day);
    let acme = (
        "Acme",
        "Acme delivered 42 units",
        "Acme shipped 42 units.",
        day,
    );
    // One fact, told on two days: the later line ends the earlier one.
    let dale = [("in March", "2026-03-01"), ("in April", "2026-04-01")]
        .map(|(quote, date)| ("Dale", quote, "Dale rents a barn.", date));
    let elm = [
        ("Elm", "in May", "Elm employs a cook.", "2026-05-01"),
        ("Elm", "in June", "A cook works at Elm.", "2026-06-01"),
    ];
    let cedar = ("Cedar", "Cedar makes chairs", "Cedar builds chairs.", day);
    read_results(
        &s,
        [
            acme, birch, dale[0], dale[1], elm[0], elm[1], cedar, fern[1],
        ],
    )
    .await;
    eq! { cnt!(r.c, "memory.lines WHERE text = 'Dale rents a barn.'"), 2 };
    for what in [ivy.1, acme.2, dale[1].2, elm[1].2, fern[1].2] {
        let line: i64 = q1!(
            r.c,
            "SELECT line_id FROM memory.lines WHERE text = $1 AND state = 'current'",
            what
        );
        let order = format!("Forget line:{line}.");
        r.forget(&s, &brain, TargetRef::Line(line), Scope::Item, &order)
            .await;
    }
    for page in ["person:owner@alpha", "organization:Cedar"] {
        let order = format!("Delete page:{page}.");
        r.forget(
            &s,
            &brain,
            TargetRef::Page(page.into()),
            Scope::Item,
            &order,
        )
        .await;
    }
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    let list = fs::read_to_string(folder.join("withdrawals.json")).unwrap();
    ok! { ["Oslo", "Korean", "42 units", "barn", "cook", "goat", "chairs", "alpha:acme"].iter().all(|word| !list.contains(word)), "{list}" };

    cli_ok(&r.restore());
    let copy = Store::connect(&r.target.app_dsn("lina"), 2).await.unwrap();
    // The model finds other words this time, and other names for what the forgotten pages were about.
    let ivy = (ivy.0, "Ivy lives in Norway now.", ivy.2);
    let korean = (korean.0, "Korean is the person's language.", "person");
    let brief = ("answers brief", "We keep the answers short.", "us");
    converse(&copy, &[ivy, figs, korean, brief]).await;
    let acme = (acme.0, acme.1, "42 units left Acme.", day);
    let again =
        |f: (&'static str, &'static str, &'static str, &'static str), said| (f.0, f.1, said, f.3);
    let dale = [dale[0], again(dale[1], "Dale has the use of a barn.")];
    let elm = [elm[0], again(elm[1], "Elm's cook is still there.")];
    let fern = again(fern[1], "The goat is Fern's.");
    let cedar = ("Cedar Chairs", cedar.1, "Cedar Chairs is in Turku.", day);
    read_results(
        &copy,
        [acme, birch, dale[0], dale[1], elm[0], elm[1], cedar, fern],
    )
    .await;
    let c = r.restored().await;
    let texts: Vec<String> = rows! { c, "SELECT text FROM memory.lines ORDER BY line_id" };
    let has = |what: &str| texts.iter().any(|text| text == what);
    ok! { !has(ivy.1), "a forgotten line is learned again from the person's words: {texts:?}" };
    ok! { !has(acme.2), "a forgotten line is learned again from a tool result: {texts:?}" };
    ok! { !has(dale[0].2), "a forgotten line is learned again from the day before: {texts:?}" };
    ok! { !has(elm[0].2), "a forgotten fact is current again in its earlier words: {texts:?}" };
    let shown = cnt!(
        c,
        "memory.lines WHERE page_slug = $1 AND state IN ('current', 'contested')",
        page
    );
    eq! { shown, 0, "a forgotten line is current again because the backup has it from an earlier day: {texts:?}" };
    eq! { cnt!(c, "memory.pages WHERE compiled_truth LIKE '%goat%'"), 0, "the page still tells what was forgotten" };
    ok! { !has(brief.1), "a forgotten page is learned again from the person's words: {texts:?}" };
    ok! { !has(korean.1) && !has(cedar.2), "a forgotten page is learned again under another name: {texts:?}" };
    ok! { has(figs.1) && has(birch.2), "what nobody forgot is not learned: {texts:?}" };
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

#[tokio::test]
async fn a_node_shut_out_after_the_backup_is_shut_out_of_the_restored_store() {
    let r = Rig::new("restore_nodes").await;
    let (s, alpha) = (store(&r.db, 2).await, AgentId::new("alpha"));
    let join = async |s: &Store, name: &str, token: &str| {
        sh! { s, |tx| {
            nodes::machine_invite(tx, name, &alpha, name, INVITE_LIFE).await?.unwrap();
            Ok(nodes::machine_join(tx, name, token).await?.unwrap())
        } }
    };
    let by_token =
        async |s: &Store, token: &str| sh! { s, |tx| nodes::machine_by_token(tx, token).await };
    // Joins the node again with a new token after its old one was taken back.
    let renew = async |s: &Store, name: &str, token: &str| {
        sh! { s, |tx| {
            let Some(NodeChange::Renewed { invite, .. }) = nodes::machine_remove(tx, name, true).await? else {
                panic!("{name} is not there");
            };
            Ok(nodes::machine_join(tx, &invite.code, token).await?.unwrap())
        } }
    };
    let mut ids = Vec::new();
    for name in ["gone", "renewed", "same"] {
        ids.push(join(&s, name, &format!("{name}-token")).await);
    }
    // Only its node could end this run.
    ex! { r.c, "UPDATE goals.runs SET state = 'running', node_id = (SELECT node_id FROM public.nodes WHERE name = 'gone'), claim = gen_random_uuid(), lease_until = now()" };
    ex! { r.c, "INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary) VALUES ('alpha', $1, 'act:mail', 'mail')", r.conversation };
    ex! { r.c, "INSERT INTO goals.browser_profiles (owner, name, site, item, node_id, generation)
    VALUES ('owner', 'work', 'https://shop.example', 'Shop', $1, 10)", ids[2].0 };
    ex! { r.c, "UPDATE world.agents SET mcp_servers = '{parcels}' WHERE agent_id = 'alpha'" };
    // All three are silent and told when the backup is made.
    ex! { r.c, "UPDATE public.nodes SET seen_at = now() - interval '1 day', seen_current = true,
    contact_at = now() - interval '1 day', last_live = '{}'" };
    let silence = std::time::Duration::from_secs(60);
    sh! { &s, |tx| nodes::nodes_record_quiet(tx, SystemTime::now(), silence).await };
    let alerting = "SELECT n.name FROM public.outgoing AS o JOIN public.nodes AS n ON strpos(o.once_key, n.node_id::text) > 0
        WHERE o.kind = 'risk' AND o.resolved_at IS NULL ORDER BY n.name";
    let told: Vec<String> = rows! { r.c, alerting };
    eq! { told, ["gone", "renewed", "same"] };
    let folder = r.backups();
    fs::create_dir(&folder).unwrap();
    cli_ok(&r.storage(&["storage", "schedule", folder.to_str().unwrap()]));
    let reads = serde_json::json!({"channels": {"calendar": true}, "intake": {"accept_mode": {"outside": "auto"}}});
    set_settings(&r.c, &reads).await;
    cli_ok(&r.backup());
    // Five more runs used the profile, and its node opens none of these generations again.
    ex! { r.c, "UPDATE goals.browser_profiles SET generation = 15" };

    // The running core notices each of them and writes it down.
    let owner = OwnerStore::connect(r.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let (mut disk, mut kept) = (Disk::default(), None);
    let mut listed = async || {
        backup::keep_withdrawals(&s, &owner, &r.dir.join("home"), &mut disk, &mut kept)
            .await
            .unwrap();
        fs::read_to_string(folder.join("withdrawals.json")).unwrap()
    };
    let gone: Uuid = q1!(r.c, "SELECT node_id FROM public.nodes WHERE name = 'gone'");
    ok! { !listed().await.contains(&gone.to_string()) };
    sh! { &s, |tx| nodes::machine_remove(tx, "gone", false).await };
    ok! { listed().await.contains(&gone.to_string()) };
    eq! { renew(&s, "renewed", "second-token").await, ids[1] };
    let list = listed().await;
    ok! { list.contains(&sha(b"renewed-token")) && !list.contains(&sha(b"second-token")) && !list.contains("-token"), "{list}" };
    ex! { r.c, "UPDATE permissions.call_grants SET used_at = clock_timestamp()" };
    ok! { listed().await.contains(&sha(b"act:mail")) };
    for (servers, off) in [("{}", true), ("{parcels}", false)] {
        ex! { r.c, "UPDATE world.agents SET mcp_servers = $1::text::text[] WHERE agent_id = 'alpha'", servers };
        eq! { listed().await.contains("\"parcels\""), off, "{servers}" };
    }
    approve_spending(&r.c, Some("images"), 3, None).await;
    ok! { listed().await.contains("\"images\"") };
    let switches = |list: String| {
        let list: serde_json::Value = serde_json::from_str(&list).unwrap();
        let reading = list["switches"]["reading"].as_object().unwrap();
        let reading: Vec<String> = reading.keys().cloned().collect();
        (reading, list["switches"]["accept"]["outside"].clone())
    };
    eq! { switches(listed().await), (vec!["calendar".to_owned()], "auto".into()) };
    let reads = serde_json::json!({"channels": {"calendar": false, "parrot": true}, "intake": {"accept_mode": {"outside": "observe"}}});
    set_settings(&r.c, &reads).await;
    eq! { switches(listed().await), (vec!["parrot".to_owned()], "observe".into()) };
    let again = join(&s, "gone", "third-token").await;
    ok! { again != ids[0] };
    listed().await;
    // In the running store all that joined again stays.
    for (token, node) in [
        ("second-token", ids[1]),
        ("same-token", ids[2]),
        ("third-token", again),
    ] {
        eq! { by_token(&s, token).await, Some(node), "{token}" };
    }

    cli_ok(&r.restore());
    let copy = Store::connect(&r.target.app_dsn("lina"), 1).await.unwrap();
    for token in ["gone-token", "renewed-token", "second-token", "third-token"] {
        eq! { by_token(&copy, token).await, None, "{token}" };
    }
    eq! { by_token(&copy, "same-token").await, Some(ids[2]) };
    let c = r.restored().await;
    let (read, accept) = intake_switches(&c).await;
    eq! { read, Vec::<String>::new() };
    eq! { accept, serde_json::json!({"outside": "observe"}) };
    let generation: i64 = q1!(c, "SELECT generation FROM goals.browser_profiles");
    ok! { generation > 15, "the node has closed generation {generation}" };
    let runs: Vec<String> = rows! { c, "SELECT state FROM goals.runs ORDER BY state" };
    eq! { runs, ["cancelled", "queued"] };
    // Its last report belonged to the token it lost.
    let reported: Vec<String> = rows! { c, "SELECT name FROM public.nodes WHERE contact_at IS NOT NULL OR last_live IS NOT NULL ORDER BY name" };
    eq! { reported, ["same"] };
    // A node that is shut out can never report again, so its alert ends with its access.
    let told: Vec<String> = rows! { c, alerting };
    eq! { told, ["same"] };
    let roster: Vec<String> = rows! { c, "SELECT m->>'name' || ' ' || (m->>'lifecycle') FROM jsonb_array_elements(
    (SELECT machines FROM public.machine_roster ORDER BY rev DESC LIMIT 1)) AS m ORDER BY 1" };
    eq! { roster, ["gone retired", "renewed preparing", "same joined"] };
    // The node that lost its token is still known and joins again as itself.
    eq! { renew(&copy, "renewed", "fourth-token").await, ids[1] };
    eq! { by_token(&copy, "fourth-token").await, Some(ids[1]) };
}

#[tokio::test]
async fn a_set_without_its_list_opens_only_when_the_person_accepts_that_or_the_store_had_no_id_yet()
{
    let r = Rig::new("restore_no_list").await;
    let (s, alpha) = (store(&r.db, 1).await, AgentId::new("alpha"));
    let node = sh! { &s, |tx| {
        nodes::machine_invite(tx, "work", &alpha, "work", INVITE_LIFE).await?.unwrap();
        Ok(nodes::machine_join(tx, "work", "work-token").await?.unwrap())
    } };
    ex! { r.c, "INSERT INTO goals.browser_profiles (owner, name, site, item, node_id, generation)
    VALUES ('owner', 'work', 'https://shop.example', 'Shop', $1, 10)", node.0 };

    // A newer program backs the store up before it is migrated, and cannot write the list.
    let list = r.backups().join("withdrawals.json");
    let newest: String = q1!(r.c, "SELECT max(version) FROM public.schema_migrations");
    let rename = "UPDATE public.schema_migrations SET version = $2 WHERE version = $1";
    ex! { r.c, rename, newest, "0000-later" };
    cli_ok(&r.backup());
    ok! { !list.exists() };
    let id: Uuid = q1!(r.c, "SELECT installation_id FROM public.installation");
    let named = read_json(&r.set().join("manifest.json"))["installation"].clone();
    eq! { named, Value::from(id.to_string()), "the set names its installation" };
    let said = cli_err(&r.restore());
    ok! { said.contains("withdrawals.json is not beside the set") && !r.opened().await, "{said}" };
    ex! { r.c, rename, "0000-later", newest };

    ex! { r.c, "INSERT INTO permissions.mcp_installs (approval_id, answer_id, agent_id, client, proposal) VALUES (gen_random_uuid(), 1, 'alpha', 'web', '{}')" };
    // The server is lost, and its list is damaged and then gone.
    cli_ok(&r.same_day(|| r.backup()));
    let accepted = || {
        let mut command = r.restore_command(&r.day());
        command.args(["--missing-withdrawals", "accept"]);
        command.output().unwrap()
    };
    for (damaged, advice) in [
        (&b"{"[..], "move it out of the folder"),
        (b"\xff", "move it out of the folder"),
        (b"{\"format\": 3}", "use a newer lina-core"),
    ] {
        fs::write(&list, damaged).unwrap();
        let said = cli_err(&accepted());
        ok! { said.contains(advice) && !r.opened().await, "{said}" };
    }
    fs::remove_file(&list).unwrap();
    let said = cli_err(&r.restore());
    ok! { said.contains("--missing-withdrawals accept") && !r.opened().await, "{said}" };
    let out = accepted();
    cli_ok(&out);
    let said = String::from_utf8(out.stdout).unwrap();
    ok! { said.contains("withdrawals since the backup: not known"), "{said}" };
    ok! { said.contains("reading that you switched off after the backup"), "{said}" };
    let c = r.restored().await;
    let generation: i64 = q1!(c, "SELECT generation FROM goals.browser_profiles");
    ok! { generation > 10, "accepted, still at generation {generation}" };
    eq! { cnt!(c, "permissions.mcp_installs WHERE pending"), 0 };
    drop(c);
    let server = connect_pg(&r.target.owner_dsn("postgres")).await;
    batch! { server, "DROP DATABASE lina WITH (FORCE)" };
    fs::remove_dir_all(r.new_home()).unwrap();

    // A set from before installations had an id.
    let manifest = r.set().join("manifest.json");
    let mut old = read_json(&manifest);
    old["installation"] = Value::Null;
    fs::write(&manifest, old.to_string()).unwrap();
    cli_ok(&r.restore());
    let generation: i64 = q1!(
        r.restored().await,
        "SELECT generation FROM goals.browser_profiles"
    );
    ok! { generation > 10, "still at generation {generation}" };
}

/// What a forget reaches beyond the item itself has to go again too, although a replay names no message that ordered it.
#[tokio::test]
async fn forgetting_again_withdraws_the_milestones_and_feed_items_that_rested_on_it() {
    let r = Rig::new("restore_impact").await;
    let s = store(&r.db, 2).await;
    let brain = Git::new(&r.forge(), &r.dir);
    let page = project(&r.c, false).await;
    let evidence = line(&r.c, "*").await;
    let milestone: Uuid = q1!(r.c, MAKE, page, "Original", "final_delivery");
    let _: Uuid = q1!(r.c, WRITE, milestone, "2026-12-18", evidence, "start");
    let task = Uuid::new_v4();
    let due = Input::Milestone(MilestoneId(milestone));
    sc! { &s, "alpha", |tx| impact::depend(tx, Consumer::Task(task.as_u128()), &due).await }
        .unwrap();
    let (turn, body) = (Uuid::new_v4(), "Harbor Festival opens on 5 March 2027.");
    ex! { r.c, "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort) VALUES ($1, $2, 'alpha', 'complete', 'test-model', 'medium')", turn, r.conversation };
    ex! { r.c, "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id, tool_name) VALUES ('alpha:news', 'agent', 'alpha', 'tool', 'result', 'x', $1, 'read')", turn };
    let source: i64 = q1!(r.c, "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
        SELECT 'alpha', turn_id, message_id, 'web_page', 'https://example.com/news', encode(sha256(convert_to($1::text, 'UTF8')), 'hex'), octet_length($1::text), $1
        FROM talk.messages WHERE uid = 'alpha:news' RETURNING source_id", body);
    let added: String = sc! { &s, "alpha", |tx| Ok(tx.query_one(
    "SELECT outcome FROM memory.feed_contribute($1, $2, 'https://example.com/news', $3, NULL, 'Harbor Festival', 'Harbor Festival', 'announced', NULL, 'It opens.', 'You asked.')",
    &[&turn, &source, &body]).await?.get(0)) };
    eq! { added, "added" };
    ex! { r.c, "INSERT INTO memory.source_entries (source_id, n, agent_id, holder, entry_key, revision, title, start_char, end_char)
    SELECT source_id, 0, agent_id, holder, 'festival', sha256, 'Harbor Festival', 0, 15 FROM memory.sources WHERE source_id = $1", source };
    ex! { r.c, "INSERT INTO memory.source_reads (agent_id, holder, turn_id, message_id, call_id, address, outcome, code)
    SELECT agent_id, holder, turn_id, message_id, 'news', 'https://example.com/old', 'failed', 'not_found' FROM memory.sources WHERE source_id = $1", source };
    let resting = async |c: &Client| {
        [
            cnt!(c, "memory.milestones"),
            cnt!(c, "memory.claims"),
            cnt!(c, "memory.feed_contributions"),
            cnt!(c, "memory.impact_captures WHERE consumer_id = $1", task),
            cnt!(c, "memory.source_entries"),
            cnt!(c, "memory.source_reads"),
            cnt!(c, "memory.feed_page_figures"),
        ]
    };
    eq! { resting(&r.c).await, [1, 1, 1, 0, 1, 1, 1] };
    cli_ok(&r.backup());

    let slug: String = q1!(
        r.c,
        "SELECT slug FROM memory.pages WHERE page_id = $1",
        page
    );
    let order = format!("Delete page:{slug}.");
    r.forget(&s, &brain, TargetRef::Page(slug), Scope::Item, &order)
        .await;
    let news = TargetRef::Message("alpha:news".into());
    r.forget(&s, &brain, news, Scope::Item, "Forget msg:alpha:news.")
        .await;
    eq! { resting(&r.c).await, [0, 0, 0, 1, 0, 0, 0] };
    cli_ok(&r.storage(&["storage", "withdrawals", r.backups().to_str().unwrap()]));

    cli_ok(&r.restore());
    eq! { resting(&r.restored().await).await, [0, 0, 0, 1, 0, 0, 0], "restored" };
}

/// The list beside the sets holds no ended habit, so one the person objected to after the backup applies again until the
/// next objection (docs/core/storage.md). One that ended before it stays ended.
#[tokio::test]
async fn a_habit_ended_after_the_backup_applies_again_until_the_next_objection() {
    let r = Rig::new("restore_habits").await;
    let s = store(&r.db, 2).await;
    let correct = async |uid: &str, said: &str| -> Uuid {
        let by = Some("person:owner");
        insert_turn_msg(&r.c, r.conversation, "alpha", "complete", uid, by, said).await;
        // A habit is only kept from the owner's own words in the conversation of the correction.
        let native = serde_json::json!({"input": {"parts": [{"type": "text", "text": said}]}});
        ex! { r.c, "UPDATE talk.messages SET conversation_id = $2, native = $3 WHERE uid = $1", uid, r.conversation.to_string(), native };
        sc! { &s, "alpha", |tx| Ok(tx.query_one("INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
        VALUES (gen_random_uuid(), 'alpha', $1, $2, $3, 'work', '{\"reach\": {\"kind\": \"general\"}}') RETURNING correction_id",
        &[&r.conversation, &uid, &said]).await?.get(0)) }
    };
    let habit = async |name: &str, said: &str| -> Uuid {
        let first = correct(&format!("alpha:{name}-1"), said).await;
        let second = correct(&format!("alpha:{name}-2"), said).await;
        sc! { &s, "alpha", |tx| Ok(tx.query_one("SELECT habit FROM memory.keep_habit($1, $2)", &[&second, &first]).await?.get(0)) }
    };
    let active = async |s: &Store| -> Vec<Uuid> {
        let found = sc! { s, "alpha", |tx| habits::active(tx).await };
        found.iter().map(|habit| habit.id).collect()
    };
    let end = async |s: &Store, habit: Uuid| -> bool {
        sc! { s, "alpha", |tx| habits::end(tx, habit, "alpha:enough").await }
    };
    let before = habit("total", "Put the total first.").await;
    let after = habit("title", "Leave the title out.").await;
    ok! { end(&s, before).await };
    eq! { active(&s).await, [after] };
    cli_ok(&r.backup());

    ok! { end(&s, after).await };
    ok! { active(&s).await.is_empty() };
    cli_ok(&r.storage(&["storage", "withdrawals", r.backups().to_str().unwrap()]));
    cli_ok(&r.restore());
    let restored = Store::connect(&r.target.app_dsn("lina"), 2).await.unwrap();
    eq! { active(&restored).await, [after] };
    ok! { end(&restored, after).await };
    ok! { active(&restored).await.is_empty() };
}

/// The forget of a message takes its words out of what the agent feels and likes, and the forget of a fixed rule ends
/// what it said about feelings and empties the call that made it. A restore does both again, and leaves the mood itself.
#[tokio::test]
async fn forgetting_again_takes_the_words_out_of_moods_tastes_and_the_relationship() {
    let r = Rig::new("restore_feelings").await;
    let s = store(&r.db, 2).await;
    let brain = Git::new(&r.forge(), &r.dir);
    let said = "You ruined the whole plan with that tin kettle.";
    let by = Some("person:owner");
    let (_, message, _) = insert_turn_msg(
        &r.c,
        r.conversation,
        "alpha",
        "complete",
        "alpha:plan",
        by,
        said,
    )
    .await;
    ex! { r.c, "INSERT INTO world.bonds (agent_id, mood_name, mood_strength, mood_about) VALUES ('alpha', 'hurt', 'strong', 'ruined the whole plan by accident')" };
    ex! { r.c, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person) VALUES ('about-owner', 'alpha', 'person', 'Owner', 'They plan trips.', 'owner')" };
    ex! { r.c, "WITH l AS (INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
            VALUES ('alpha', 'about-owner', current_date, 'owner', 'They were angry about the plan.') RETURNING line_id)
        INSERT INTO memory.line_sources (line_id, message_id, agent_id) SELECT line_id, $1, 'alpha' FROM l", message };
    let rule = Uuid::new_v4();
    ex! { r.c, "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
    VALUES ($1, 1, 'conduct', 'agent', 'agent:alpha', 'Always tell me how you feel.', 'alpha:film', '2026-01-01', 'agent:alpha', 'active')", rule };
    let (call, result) = (
        json!([{"id": "call_rule", "type": "function", "function": {"name": "rule",
            "arguments": json!({"action": "add", "text": "Always tell me how you feel."}).to_string()}}]),
        json!({"id": rule, "version": 1, "status": "active"}).to_string(),
    );
    ex! { r.c, "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, scope, content, content_sha256, ts, tool_calls)
    SELECT 'alpha:rule-call', 'agent', 'alpha', turn_id, 'assistant', 'agent', '', md5(''), now(), $1 FROM talk.messages WHERE uid = 'alpha:film'", call };
    ex! { r.c, "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
    SELECT 'alpha:rule-result', 'agent', 'alpha', turn_id, 'tool', 'agent', $1, md5($1), now(), 'call_rule', 'rule' FROM talk.messages WHERE uid = 'alpha:film'", result };
    sc! { &s, "alpha", |tx| {
        tx.execute("SELECT FROM world.record_taste_evidence('taste', 'media', 'tin kettle', 'like', 1::smallint, 'conv:1',
                'conversation', current_date, 'agent_reaction', 'msg:alpha:plan',
                (SELECT message_id || ':' || xmin FROM talk.messages WHERE message_id = $1), $1, NULL, NULL, NULL, 'real',
                false, '{}', NULL, '{}', 'with that tin kettle', now())", &[&message]).await?;
        tx.execute("SELECT memory.set_relationship_line('They were angry about the plan.', repeat('0', 64))", &[]).await?;
        tx.execute("SELECT world.set_feeling_rule($1, 'high')", &[&rule]).await?;
        Ok(())
    } };
    let words = async |c: &Client| {
        [
            cnt!(c, "world.bonds WHERE mood_about LIKE '%plan%'"),
            cnt!(c, "world.tastes WHERE label = 'tin kettle'"),
            cnt!(c, "memory.relationship_lines"),
            cnt!(c, "world.agents WHERE feeling_rule IS NOT NULL"),
            cnt!(
                c,
                "talk.messages WHERE tool_calls::text LIKE '%how you feel%' OR (uid = 'alpha:rule-result' AND content LIKE '{%')"
            ),
        ]
    };
    eq! { words(&r.c).await, [1, 1, 1, 1, 2] };
    cli_ok(&r.backup());

    for (target, order) in [
        (
            TargetRef::Message("alpha:plan".into()),
            "Forget msg:alpha:plan.".to_owned(),
        ),
        (TargetRef::Rule(rule), format!("Forget rule:{rule}.")),
    ] {
        r.forget(&s, &brain, target, Scope::Item, &order).await;
    }
    eq! { words(&r.c).await, [0, 0, 0, 0, 0] };
    cli_ok(&r.storage(&["storage", "withdrawals", r.backups().to_str().unwrap()]));

    cli_ok(&r.restore());
    let restored = r.restored().await;
    eq! { words(&restored).await, [0, 0, 0, 0, 0], "restored" };
    eq! { cnt!(restored, "world.bonds WHERE mood_name = 'hurt'"), 1 };
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_waits_for_the_lock_of_one_that_just_ended_and_is_refused_while_one_runs() {
    let r = Rig::new("restore_lock").await;
    cli_ok(&r.backup());
    let other = connect_pg(&r.target.owner_dsn("postgres")).await;
    let held: bool = q1!(
        other,
        "SELECT pg_try_advisory_lock(hashtextextended('lina.restore', 0))"
    );
    ok! { held };
    let said = cli_err(&r.restore());
    ok! { said.contains("another restore into this cluster is running"), "{said}" };
    ok! { !r.new_home().exists() && !r.opened().await };

    // The server closes the other session only once this restore waits for its lock.
    let mut command = r.restore_command(&r.day());
    let mut restore = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let waits = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
    loop {
        let waiting: bool = q1!(other, waits);
        if waiting {
            break;
        }
        ok! { restore.try_wait().unwrap().is_none(), "the restore did not wait" };
    }
    drop(other);
    cli_ok(&restore.wait_with_output().unwrap());
    ok! { r.opened().await };
}

#[tokio::test]
async fn a_restore_that_starts_over_removes_only_what_a_restore_made() {
    let r = Rig::new("restore_over").await;
    let mode =
        |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let (old, home) = (r.dir.join("home/skills"), r.new_home());
    mode(&old, 0o555);
    cli_ok(&r.backup());
    mode(&old, 0o755);
    let stored = r
        .set()
        .join(format!("files/large-files/files/{}", sha(FILM)));
    fs::write(&stored, vec![b'x'; FILM.len()]).unwrap();
    let said = cli_err(&r.restore());
    ok! { said.contains("is damaged"), "{said}" };
    fs::write(&stored, FILM).unwrap();

    // Meanwhile a new server was set up in the same place.
    let live = ["env", "skills/mine/SKILL.md", "repos/mine.git/HEAD"].map(|p| home.join(p));
    for path in &live {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "live").unwrap();
    }
    let said = cli_err(&r.restore());
    ok! { said.contains("is not empty"), "{said}" };
    let left = |p: &str| home.join(p).exists();
    ok! { live.iter().all(|path| fs::read_to_string(path).unwrap() == "live") };
    ok! { !left(".restoring") && !left("repos/inbox.git.restoring") };
    fs::remove_dir_all(&home).unwrap();

    r.stop_a_restore().await;
    // All of it is the restore's, a read-only folder too, so it starts over.
    r.stop_a_restore().await;

    // As if it was killed before it moved the skills and the environment, whose places somebody took since.
    let stage = home.join(".restoring/home");
    mode(&home.join("skills"), 0o755);
    for name in ["skills", "env"] {
        fs::rename(home.join(name), stage.join(name)).unwrap();
    }
    fs::create_dir(home.join("skills")).unwrap();
    for path in &live[..2] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "live").unwrap();
    }
    let said = cli_err(&r.restore());
    ok! { said.contains("is not empty"), "{said}" };
    ok! { live[..2].iter().all(|path| fs::read_to_string(path).unwrap() == "live") };
    ok! { !left(".restoring") && !left("repos") && !left("large-files") };

    fs::remove_dir_all(&home).unwrap();
    cli_ok(&r.restore());
    let skills = home.join("skills");
    eq! { fs::metadata(&skills).unwrap().permissions().mode() & 0o777, 0o555 };
    ok! { skills.join("standup/SKILL.md").exists() };
    mode(&skills, 0o755);
}

#[tokio::test]
async fn a_restore_neither_takes_nor_removes_the_place_of_another() {
    let r = Rig::new("restore_place").await;
    cli_ok(&r.backup());
    let home = r.new_home();
    let left = |p: &str| home.join(p).exists();
    let live = ["env", "skills/mine/SKILL.md"].map(|p| home.join(p));
    let still = || {
        live.iter()
            .filter(|p| fs::read_to_string(p).is_ok_and(|text| text == "live"))
            .count()
    };

    // Somebody writes an environment while the restore runs.
    let first = format!("printf live > '{}'", live[0].display());
    let said = cli_err(&r.restore_after(&first).output().unwrap());
    ok! { said.contains("env came to be while the restore ran") && !r.opened().await, "{said}" };
    eq! { still(), 1 };
    let said = cli_err(&r.restore());
    ok! { said.contains("is not empty") && still() == 1 && !left("repos"), "{said}" };
    fs::remove_dir_all(&home).unwrap();

    // A restore stopped after its renames. Somebody removed what they saw of it and set a new server up there.
    r.stop_a_restore().await;
    fs::remove_file(&live[0]).unwrap();
    fs::remove_dir_all(home.join("skills")).unwrap();
    for path in &live {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "live").unwrap();
    }
    ok! { left(".restoring/made.json") };
    let said = cli_err(&r.restore());
    ok! { said.contains("is not empty") && still() == 2, "{said}" };
    ok! { !left(".restoring") && !left("repos") && !left("large-files") };
}

#[tokio::test]
async fn a_write_that_was_taken_back_or_used_after_the_backup_is_not_allowed_in_the_restored_store()
{
    let r = Rig::new("restore_writes").await;
    let (s, alpha) = (store(&r.db, 2).await, AgentId::new("alpha"));
    let node: Uuid = q1!(
        r.c,
        "INSERT INTO public.nodes (node_id, name, keeper) VALUES (gen_random_uuid(), 'web', 'alpha') RETURNING node_id"
    );
    let run: Uuid = q1!(r.c, "SELECT run_id FROM goals.runs");
    let names = ["reopened", "revoked", "taken", "again", "same"];
    ex! { r.c, "INSERT INTO goals.tasks SELECT (jsonb_populate_record(t, jsonb_build_object('task_id', md5(name)::uuid, 'n', t.n + i, 'title', name))).*
    FROM goals.tasks AS t, unnest($1::text[]) WITH ORDINALITY AS c(name, i)", names.map(str::to_owned).to_vec() };
    let mut asked = Vec::new();
    for name in names {
        let (card, task): (Uuid, Uuid) = (
            q1!(r.c, "INSERT INTO goals.todos (todo_id, keeper, goal_id, task_id, what, why, opened_by, shown_at)
                SELECT gen_random_uuid(), 'alpha', goal_id, task_id, title, '', 'agent', now() FROM goals.tasks WHERE title = $1 RETURNING todo_id", name),
            q1!(r.c, "SELECT task_id FROM goals.tasks WHERE title = $1", name),
        );
        let write = Write {
            node,
            target: format!("/srv/site/{name}"),
        };
        sh! { &s, |tx| write_grant::ask(tx, &alpha, card, task, &write).await };
        sh! { &s, |tx| write_grant::card_ended(tx, card, true).await };
        asked.push((card, task));
    }
    let [reopened, revoked, taken, again, _] = asked[..] else {
        panic!("five cards")
    };
    let allowed_at = "SELECT granted_at FROM permissions.write_grants WHERE todo_id = $1";
    let before: SystemTime = q1!(r.c, allowed_at, reopened.0);
    let folder = r.backups();
    fs::create_dir(&folder).unwrap();
    cli_ok(&r.storage(&["storage", "schedule", folder.to_str().unwrap()]));
    cli_ok(&r.backup());

    // The running core notices each of them and writes it down, by its card only.
    let owner = OwnerStore::connect(r.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let (mut disk, mut kept) = (Disk::default(), None);
    let list = folder.join("withdrawals.json");
    let mut listed = async |card: Uuid| {
        backup::keep_withdrawals(&s, &owner, &r.dir.join("home"), &mut disk, &mut kept)
            .await
            .unwrap();
        let text = fs::read_to_string(&list).unwrap();
        ok! { !text.contains("/srv/site"), "{text}" };
        text.contains(&card.to_string())
    };
    ok! { !listed(reopened.0).await };
    for card in [reopened.0, again.0] {
        sh! { &s, |tx| write_grant::reopened(tx, card).await };
        ok! { listed(card).await };
    }
    sh! { &s, |tx| write_grant::revoke_untaken(tx, &[revoked.1]).await };
    ok! { listed(revoked.0).await };
    ok! { sh! { &s, |tx| write_grant::take(tx, taken.1, run, node).await }.is_some() };
    ok! { listed(taken.0).await };
    // Approved once more, it is allowed as before.
    sh! { &s, |tx| write_grant::card_ended(tx, again.0, true).await };
    ok! { !listed(again.0).await };
    // A store brought back by hand has the approval of before, and only the list knows that it was taken back.
    ex! { r.c, "UPDATE permissions.write_grants SET ended_at = $2, granted_at = $2 WHERE todo_id = $1", reopened.0, before };
    ok! { listed(reopened.0).await };

    // A list written before it named these cards can still be read.
    let (mut earlier, aside) = (read_json(&list), r.dir.join("earlier"));
    ok! { earlier["revoked"].as_object_mut().unwrap().remove("writes").is_some() };
    fs::create_dir(&aside).unwrap();
    fs::write(aside.join("withdrawals.json"), earlier.to_string()).unwrap();
    ok! { withdrawals::read(&aside).unwrap().is_some() };

    let said = cli_ok(&r.restore());
    ok! { said.contains(" 3 access revoked"), "{said}" };
    let c = r.restored().await;
    let allowed: Vec<String> = rows! { c, "SELECT t.title FROM permissions.write_grants JOIN goals.tasks AS t USING (task_id)
    WHERE granted_at IS NOT NULL AND run_id IS NULL ORDER BY 1" };
    eq! { allowed, ["again", "same"] };
}

#[tokio::test]
async fn a_tool_server_taken_off_an_agent_after_the_backup_stays_off_in_the_restored_store() {
    let r = Rig::new("restore_agent_servers").await;
    let set = |servers: &str| {
        cli_ok(&r.storage(&["agent", "set", "alpha", "--mcp-servers", servers]));
    };
    set("mail,chat,again,notes");
    cli_ok(&r.backup());
    set("chat,notes");
    set("chat,notes,again");
    // As the removal in chat does it.
    ex! { r.c, "UPDATE world.agents SET mcp_servers = array_remove(mcp_servers, 'chat') WHERE agent_id = 'alpha'" };
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    let said = cli_ok(&r.restore());
    let c = r.restored().await;
    let listed: Vec<String> = q1!(
        c,
        "SELECT mcp_servers FROM world.agents WHERE agent_id = 'alpha'"
    );
    eq! { listed, ["again", "notes"] };
    ok! { said.contains(" 2 access revoked"), "{said}" };
}

/// The core runs beside this test's own connections, so they need a thread of their own.
#[tokio::test(flavor = "multi_thread")]
async fn a_tool_server_the_owner_removed_through_the_api_stays_off_in_the_restored_store() {
    let r = Rig::new("restore_removed_server").await;
    let home = r.dir.join("home");
    // With a key of its own no server needs a sign-in, so only the agent's list says that it was removed.
    let with_key = |name: &str| {
        json!({"url": format!("https://{name}.example.invalid/mcp"),
            "headers": {"authorization": "Bearer synthetic-key"}})
    };
    let servers = json!({"mcpServers": {"mail": with_key("mail"), "notes": with_key("notes")}});
    fs::write(home.join("mcp.json"), servers.to_string()).unwrap();
    cli_ok(&r.storage(&["agent", "set", "alpha", "--mcp-servers", "mail,notes"]));
    cli_ok(&r.backup());

    let args = server::owner_args(&r.dir);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let vars = [("LINA_HOME", home.to_str().unwrap())];
    let mut core = Core::launch(&r.db, &Magpie::start(Vec::new()), &vars, &args);
    let base = core.agents.strip_suffix("/agents").unwrap();
    let removed = lina_core::http_client::new()
        .post(format!("{base}/mcp/connections/remove"))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&json!({"agent": "alpha", "route": "notes"}))
        .send()
        .await
        .unwrap();
    eq! { removed.status(), 200 };
    eq! { removed.json::<Value>().await.unwrap(), json!({"removed": true, "ended": []}) };
    core.terminate();
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    let said = cli_ok(&r.restore());
    let c = r.restored().await;
    let listed: Vec<String> = q1!(
        c,
        "SELECT mcp_servers FROM world.agents WHERE agent_id = 'alpha'"
    );
    eq! { listed, ["mail"] };
    ok! { said.contains(" 1 access revoked"), "{said}" };
}

#[tokio::test]
async fn a_tool_server_the_person_put_back_later_survives_an_older_list_of_removals() {
    let r = Rig::new("restore_server_again").await;
    let set = |servers: &str| {
        cli_ok(&r.storage(&["agent", "set", "alpha", "--mcp-servers", servers]));
    };
    let folder = r.backups();
    fs::create_dir(&folder).unwrap();
    let list = folder.join("withdrawals.json");
    let write = || cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    let removed = || -> Vec<String> {
        let servers = read_json(&list)["agent_servers"].clone();
        let servers = servers.as_array().unwrap();
        servers
            .iter()
            .map(|s| s["server"].as_str().unwrap().to_owned())
            .collect()
    };
    set("again,off");
    set("off");
    write();
    eq! { removed(), ["again"] };
    let older = read_json(&list)["agent_servers"].clone();
    set("again,off");
    cli_ok(&r.backup());
    eq! { removed(), [""; 0] };

    set("again");
    write();
    // A store restored by hand has the server and knows of no removal: only the folder does.
    ex! { r.c, "SET session_replication_role = replica" };
    ex! { r.c, "UPDATE world.agents SET mcp_servers = '{again,off}' WHERE agent_id = 'alpha'" };
    ex! { r.c, "DELETE FROM world.agent_server_changes WHERE route = 'off'" };
    ex! { r.c, "SET session_replication_role = origin" };
    write();
    eq! { removed(), ["off"] };

    // The list was last written before the person put the server back, and the backup is from after that.
    let mut json = read_json(&list);
    let servers = json["agent_servers"].as_array_mut().unwrap();
    servers.extend(older.as_array().unwrap().iter().cloned());
    fs::write(&list, json.to_string()).unwrap();
    cli_ok(&r.restore());
    let c = r.restored().await;
    let listed: Vec<String> = q1!(
        c,
        "SELECT mcp_servers FROM world.agents WHERE agent_id = 'alpha'"
    );
    eq! { listed, ["again"] };
}

/// Saves the limits for all goals in the settings.
async fn set_limits(c: &Client, [day, month]: [i64; 2]) {
    let limits = serde_json::json!({"day": day, "month": month, "margin_percent": 50});
    set_settings(c, &serde_json::json!({ "spending": limits })).await;
}

/// Approves an allowance for `service`, or on a card the limits for all goals when there is none.
async fn approve_spending(c: &Client, service: Option<&str>, amount: i64, caps: Option<[i64; 2]>) {
    let (day, month) = (caps.map(|c| c[0]), caps.map(|c| c[1]));
    ex! { c, "WITH asked AS (INSERT INTO goals.todos (todo_id, keeper, what, opened_by, state, ended_by, answer)
            VALUES (gen_random_uuid(), 'alpha', 'limit', 'agent', 'done', 'person', 'approve') RETURNING todo_id)
        INSERT INTO goals.spend_cards (todo_id, goal_id, kind, service, amount, day_cap, month_cap, margin, approved, answered_at)
            SELECT todo_id, (SELECT goal_id FROM goals.goals LIMIT 1), CASE WHEN $1::text IS NULL THEN 'caps' ELSE 'standing' END,
                $1, $2, $3, $4, CASE WHEN $1 IS NULL THEN 50 END, true, clock_timestamp() FROM asked", service, amount, day, month };
}

/// The limits saved in the newest settings and the newest approved allowance of each service.
async fn spending(c: &Client) -> Vec<String> {
    rows! { c, "SELECT concat_ws(' ', 'caps', s->>'day', s->>'month', s->>'margin_percent') FROM (
            SELECT settings->'spending' AS s FROM public.settings ORDER BY rev DESC LIMIT 1) AS newest
        UNION ALL SELECT concat_ws(' ', service, amount) FROM (
            SELECT DISTINCT ON (service) * FROM goals.spend_cards WHERE approved AND kind = 'standing'
            ORDER BY service, answered_at DESC) AS newest ORDER BY 1" }
}

#[tokio::test]
async fn spending_lowered_after_the_backup_is_lowered_in_the_restored_store_and_none_is_raised() {
    let r = Rig::new("restore_spending").await;
    approve_spending(&r.c, Some("images"), 10, None).await;
    approve_spending(&r.c, Some("voice"), 5, None).await;
    set_limits(&r.c, [100, 600]).await;
    cli_ok(&r.backup());
    approve_spending(&r.c, Some("images"), 3, None).await;
    approve_spending(&r.c, Some("voice"), 9, None).await;
    approve_spending(&r.c, Some("rental"), 7, None).await;
    set_limits(&r.c, [40, 900]).await;
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    cli_ok(&r.restore());
    let c = r.restored().await;
    eq! { spending(&c).await, ["caps 40 600 50", "images 3", "voice 5"] };
}

#[tokio::test]
async fn first_spending_limits_set_after_the_backup_hold_and_an_older_allowance_does_not() {
    let r = Rig::new("restore_first_limits").await;
    let folder = r.backups();
    fs::create_dir(&folder).unwrap();
    let list = folder.join("withdrawals.json");
    let write = || cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    approve_spending(&r.c, Some("images"), 2, None).await;
    write();
    let older = read_json(&list)["spending"].clone();
    approve_spending(&r.c, Some("images"), 8, None).await;
    cli_ok(&r.backup());
    // The month is above the default, which holds in a store that saved no limits.
    set_limits(&r.c, [20_000_000, 900_000_000]).await;
    write();
    // As if the list had last seen the allowance before the person raised it, and the backup after that.
    let mut json = read_json(&list);
    if let Some(spending) = json["spending"].as_array_mut() {
        spending.retain(|one| one["service"].is_null());
        spending.extend(older.as_array().unwrap().iter().cloned());
        fs::write(&list, json.to_string()).unwrap();
    }

    cli_ok(&r.restore());
    let c = r.restored().await;
    eq! { spending(&c).await, ["caps 20000000 600000000 50", "images 8"] };
}

#[tokio::test]
async fn limits_put_back_to_the_defaults_after_the_backup_do_not_rise_again_in_the_restored_store()
{
    let r = Rig::new("restore_default_limits").await;
    set_limits(&r.c, [900_000_000, 900_000_000]).await;
    cli_ok(&r.backup());
    ex! { r.c, "INSERT INTO public.settings (rev, at, by, base, settings)
    SELECT rev + 1, clock_timestamp(), by, rev, settings - 'spending' FROM public.settings ORDER BY rev DESC LIMIT 1" };
    // A later change of another setting does not make the limits newer or older.
    set_settings(&r.c, &serde_json::json!({"todos": {"ceiling": 4}})).await;
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    cli_ok(&r.restore());
    eq! { spending(&r.restored().await).await, ["caps 120000000 600000000 50"] };
}

#[tokio::test]
async fn limits_raised_before_the_backup_survive_an_older_list() {
    let r = Rig::new("restore_raised_limits").await;
    let folder = r.backups();
    fs::create_dir(&folder).unwrap();
    let list = folder.join("withdrawals.json");
    set_limits(&r.c, [40, 600]).await;
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    let older = read_json(&list)["spending"].clone();
    set_limits(&r.c, [100, 900]).await;
    cli_ok(&r.backup());
    let mut json = read_json(&list);
    json["spending"] = older;
    fs::write(&list, json.to_string()).unwrap();

    cli_ok(&r.restore());
    eq! { spending(&r.restored().await).await, ["caps 100 900 50"] };
}

#[tokio::test]
async fn limits_lowered_after_a_backup_without_settings_stay_low_when_the_restore_writes_a_switch()
{
    let r = Rig::new("restore_limits_and_switch").await;
    cli_ok(&r.backup());
    let observe = serde_json::json!({"intake": {"accept_mode": {"agent": "observe"}}});
    set_settings(&r.c, &observe).await;
    set_limits(&r.c, [40, 600]).await;
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));

    cli_ok(&r.restore());
    eq! { spending(&r.restored().await).await, ["caps 40 600 50"] };
}

#[tokio::test]
async fn limits_the_list_knows_stay_in_it_when_a_store_without_any_changes_another_setting() {
    let r = Rig::new("restore_limits_by_hand").await;
    let folder = r.backups();
    fs::create_dir(&folder).unwrap();
    let write = || cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    set_limits(&r.c, [40, 600]).await;
    write();
    // A store restored by hand from before the first settings.
    ex! { r.c, "DELETE FROM public.settings" };
    set_settings(&r.c, &serde_json::json!({"todos": {"ceiling": 4}})).await;
    write();
    let list = read_json(&folder.join("withdrawals.json"));
    eq! { list["spending"][0]["day_cap"], 40, "{list}" };
}

#[tokio::test]
async fn a_list_with_an_impossible_limit_stops_the_restore() {
    let r = Rig::new("restore_impossible_limit").await;
    cli_ok(&r.backup());
    set_limits(&r.c, [40, 600]).await;
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    let list = folder.join("withdrawals.json");
    let mut json = read_json(&list);
    json["spending"][0]["day_cap"] = (-5).into();
    fs::write(&list, json.to_string()).unwrap();

    let said = cli_err(&r.restore());
    ok! { said.contains("invalid spending limits") && !r.opened().await, "{said}" };
}

#[tokio::test]
async fn limits_lowered_after_a_backup_that_kept_them_on_a_card_stay_low_when_the_restore_migrates_it()
 {
    let r = Rig::new("restore_card_limits").await;
    let (old, c) = store_below(&number_of("_spending_limits.sql")).await;
    move_ledger(&c).await;
    let of_old = |mut command: Command| {
        command
            .env("LINA_STORE_OWNER_DSN", old.owner_dsn("lina"))
            .env("LINA_STORE_DSN", old.app_dsn("lina"));
        cli_ok(&command.output().unwrap())
    };
    ex! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model') ON CONFLICT DO NOTHING" };
    approve_spending(&c, None, 0, Some([100, 600])).await;
    of_old(r.backup_command());
    old.migrate("lina");
    set_limits(&c, [40, 900]).await;
    let folder = r.backups();
    of_old(r.command(&["storage", "withdrawals", folder.to_str().unwrap()]));

    cli_ok(&r.restore());
    let c = r.restored().await;
    let carried: i64 = q1!(
        c,
        "SELECT count(*) FROM public.settings WHERE by->>'device' = 'migrate' AND settings #>> '{spending,day}' = '100'"
    );
    eq! { carried, 1, "the restore's migration carried the limits of the card over" };
    eq! { spending(&c).await, ["caps 40 600 50"] };
}

/// Writes a revision with these top-level settings over the newest ones.
async fn set_settings(c: &Client, settings: &serde_json::Value) {
    ex! { c, "INSERT INTO public.settings (rev, at, by, base, settings)
    SELECT coalesce(max(rev), 0) + 1, clock_timestamp(), '{\"kind\": \"test\"}', coalesce(max(rev), 0),
            coalesce((SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1), '{}') || $1::text::jsonb FROM public.settings", settings.to_string() };
}

/// What is read and the accept modes, as the newest revision has them.
async fn intake_switches(c: &Client) -> (Vec<String>, serde_json::Value) {
    let newest: serde_json::Value = q1!(
        c,
        "SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1"
    );
    let mut read: Vec<String> = newest["channels"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, on)| **on == true)
        .map(|(name, _)| name.clone())
        .collect();
    read.sort();
    (read, newest["intake"]["accept_mode"].clone())
}

#[tokio::test]
async fn reading_and_accept_modes_switched_off_after_the_backup_are_off_in_the_restored_store() {
    let r = Rig::new("restore_readers").await;
    let settings = |mail: bool, room: bool, calendar: bool, account: &str, accept: [&str; 2]| {
        serde_json::json!({
            "channels": {"mail": mail, "kakao": room, "discord": true, "slack": true, "calendar": calendar},
            "channel_readers": {
                "mail": {"item": "Mail"},
                "discord": {"item": "Discord", "account": "1"},
                "slack": {"item": "Slack", "account": account},
                "calendar": {"item": "Calendar", "account": "team@example.invalid"},
            },
            "intake": {"accept_mode": {"outside": accept[0], "agent": accept[1]}},
        })
    };
    set_settings(
        &r.c,
        &settings(true, true, false, "old", ["auto", "observe"]),
    )
    .await;
    cli_ok(&r.backup());
    // Mail and the messenger room are off, Slack reads another account, and the calendar and the agents may do more.
    set_settings(
        &r.c,
        &settings(false, false, true, "new", ["observe", "auto"]),
    )
    .await;
    let folder = r.backups();
    let write = || cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    write();
    // A store restored by hand has the settings of before: only the folder knows the later ones.
    ex! { r.c, "DELETE FROM public.settings WHERE rev = 2" };
    write();

    cli_ok(&r.restore());
    let (read, accept) = intake_switches(&r.restored().await).await;
    eq! { read, ["discord"] };
    eq! { accept, serde_json::json!({"outside": "observe", "agent": "observe"}) };
}

#[tokio::test]
async fn reading_and_accept_modes_stay_off_when_a_migration_of_the_restore_writes_settings() {
    let r = Rig::new("restore_migrated_settings").await;
    // The backup is of a store whose next migration replaces a switch in the settings, in a revision of its own.
    let (old, c) = store_below(&number_of("_notification_switch.sql")).await;
    move_ledger(&c).await;
    let of_old = |mut command: Command| {
        command
            .env("LINA_STORE_OWNER_DSN", old.owner_dsn("lina"))
            .env("LINA_STORE_DSN", old.app_dsn("lina"));
        cli_ok(&command.output().unwrap())
    };
    let settings = |mail: bool, outside: &str| {
        serde_json::json!({"channels": {"mail": mail}, "channel_readers": {"mail": {"item": "Mail"}},
            "intake": {"accept_mode": {"outside": outside}}})
    };
    let mut before = settings(true, "auto");
    before["dnd"] = serde_json::json!({"enabled": false});
    set_settings(&c, &before).await;
    of_old(r.backup_command());
    old.migrate("lina");
    set_settings(&c, &settings(false, "observe")).await;
    let folder = r.backups();
    of_old(r.command(&["storage", "withdrawals", folder.to_str().unwrap()]));

    // The first try stops after its migrations, and the second starts over.
    r.stop_a_restore().await;
    cli_ok(&r.restore());
    let c = r.restored().await;
    let migrated: i64 = q1!(
        c,
        "SELECT count(*) FROM public.settings WHERE by->>'principal' = 'lina-core migrate'"
    );
    eq! { migrated, 1, "the restore's migration wrote settings" };
    let (read, accept) = intake_switches(&c).await;
    eq! { read, Vec::<String>::new() };
    eq! { accept, serde_json::json!({"outside": "observe"}) };
}

#[tokio::test]
async fn reading_switched_on_again_before_the_backup_survives_an_older_list() {
    let r = Rig::new("restore_reader_again").await;
    let folder = r.backups();
    fs::create_dir(&folder).unwrap();
    let list = folder.join("withdrawals.json");
    let settings = |mail: bool, outside: &str| {
        serde_json::json!({"channels": {"mail": mail}, "channel_readers": {"mail": {"item": "Mail"}},
            "intake": {"accept_mode": {"outside": outside}}})
    };
    set_settings(&r.c, &settings(false, "observe")).await;
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    let older = read_json(&list)["switches"].clone();
    ok! { older.is_object(), "{older}" };
    set_settings(&r.c, &settings(true, "auto")).await;
    cli_ok(&r.backup());
    // As if the list had last seen the settings before the person switched both on.
    let mut json = read_json(&list);
    json["switches"] = older;
    fs::write(&list, json.to_string()).unwrap();

    cli_ok(&r.restore());
    let (read, accept) = intake_switches(&r.restored().await).await;
    eq! { read, ["mail"] };
    eq! { accept, serde_json::json!({"outside": "auto"}) };
}

#[tokio::test]
async fn reading_and_work_of_agents_follow_a_list_of_the_first_settings_and_an_older_list_is_named()
{
    let r = Rig::new("restore_first_settings").await;
    cli_ok(&r.backup());
    // The backup is from before the first setting, when agents start work by themselves.
    let observe = serde_json::json!({"intake": {"accept_mode": {"agent": "observe"}}});
    set_settings(&r.c, &observe).await;
    let folder = r.backups();
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    let said = cli_ok(&r.restore());
    ok! { !said.contains("reading that you switched off after the backup"), "{said}" };
    let restored: serde_json::Value = q1!(
        r.restored().await,
        "SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1"
    );
    eq! { restored, observe };

    let r = Rig::new("restore_older_list").await;
    cli_ok(&r.backup());
    let list = r.backups().join("withdrawals.json");
    let mut json = read_json(&list);
    ok! { json.as_object_mut().unwrap().remove("switches").is_some() };
    fs::write(&list, json.to_string()).unwrap();
    let said = cli_ok(&r.restore());
    ok! { said.contains("reading that you switched off after the backup"), "{said}" };
}

#[tokio::test]
async fn a_tool_server_signed_out_after_the_backup_is_signed_out_in_the_restored_files() {
    let r = Rig::new("restore_signed_out").await;
    let s = store(&r.db, 2).await;
    let (home, folder) = (r.dir.join("home"), r.backups());
    let grants = GrantStore::new(home.clone());
    let sign_in = |account: &str, generation| -> GrantId {
        let key = GrantKey::new("alpha", "mail", account);
        let grant_id = grants.ensure_grant_id(&key).unwrap();
        let record = GrantRecord {
            grant_id,
            key,
            upstream_url: "https://mail.example.invalid".into(),
            token_endpoint: None,
            revocation_endpoint: None,
            client_id: None,
            client_secret: Some("synthetic-secret".into()),
            sign_in: None,
            generation,
            tokens: TokenPair {
                access_token: "synthetic-access".into(),
                refresh_token: Some("synthetic-refresh".into()),
                expires_at: None,
            },
            active: true,
            ended: None,
        };
        grants.commit(&record).unwrap();
        grant_id
    };
    let (left, again, same) = (sign_in("left", 3), sign_in("again", 1), sign_in("same", 1));
    // Its first sign-in was begun and has not ended.
    let begun = grants
        .ensure_grant_id(&GrantKey::new("alpha", "mail", "begun"))
        .unwrap();
    fs::create_dir(&folder).unwrap();
    cli_ok(&r.storage(&["storage", "schedule", folder.to_str().unwrap()]));

    let owner = OwnerStore::connect(r.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let (mut disk, mut kept) = (Disk::default(), None);
    let list = folder.join("withdrawals.json");
    let mut listed = async || {
        backup::keep_withdrawals(&s, &owner, &home, &mut disk, &mut kept)
            .await
            .unwrap();
        let mut ended: Vec<(String, u64)> = read_json(&list)["revoked"]["signed_out"]
            .as_array()
            .unwrap()
            .iter()
            .map(|one| {
                let grant = one["grant"].as_str().unwrap().to_owned();
                (grant, one["generation"].as_u64().unwrap())
            })
            .collect();
        ended.sort_by_key(|(_, generation)| *generation);
        ended
    };
    ok! { listed().await.is_empty() };
    // Signed out and in again before the backup.
    ok! { grants.revoke(again).unwrap() };
    eq! { listed().await, [(again.to_string(), 2)] };
    eq! { sign_in("again", 3), again };
    cli_ok(&r.backup());
    // Its tokens are renewed some times, and then the person signs out.
    eq! { sign_in("left", 7), left };
    ok! { grants.revoke(left).unwrap() };
    ok! { grants.revoke(begun).unwrap() };
    let both = [
        (begun.to_string(), 1),
        (again.to_string(), 2),
        (left.to_string(), 8),
    ];
    eq! { listed().await, both };

    // What the list has stays when the files are damaged or gone.
    let files = grants.grants_dir().to_owned();
    fs::write(files.join(format!("{left}.json")), "{\"grant_id\": \"synth").unwrap();
    eq! { listed().await, both };
    fs::rename(&files, r.dir.join("away")).unwrap();
    eq! { listed().await, both };
    cli_ok(&r.storage(&["storage", "withdrawals", folder.to_str().unwrap()]));
    eq! { listed().await, both };
    let text = fs::read_to_string(&list).unwrap();
    ok! { !text.contains("synthetic-") && !text.contains("mail.example"), "{text}" };

    let said = cli_ok(&r.restore());
    ok! { said.contains(" 1 access revoked"), "{said}" };
    let restored = GrantStore::new(r.new_home());
    let now = |grant| restored.get_by_id(grant).unwrap().unwrap();
    // The next sign-in must be above every end the list has.
    eq! { (now(left).active, now(left).generation), (false, 8) };
    eq! { (now(begun).active, now(begun).generation), (false, 1) };
    // The connection shows as ended, as after a sign-out. Nothing was signed in under the other one.
    ok! { now(left).ended.is_some() && now(begun).ended.is_none() };
    let file = restored.grants_dir().join(format!("{left}.json"));
    ok! { !fs::read_to_string(&file).unwrap().contains("synthetic-") };
    eq! { fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600 };
    for (grant, generation) in [(again, 3), (same, 1)] {
        let grant = now(grant);
        eq! { (grant.active, grant.generation), (true, generation) };
        eq! { grant.tokens.access_token, "synthetic-access" };
    }
}
