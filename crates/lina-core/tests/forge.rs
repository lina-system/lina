//! Forge commit, area-move, read-path, and listing integration tests (lina#1472, #1408, #1548, #1918, #1957).

use lina_mock_magpie as magpie;
#[allow(dead_code)]
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lina_core::artifacts;
use lina_core::forge::{
    self, Author, Change, Entry, Forge, ForgeError, Git, Hit, ListedKind, Version, Writes,
};
use lina_core::goals::verify;
use lina_core::goals::{self, End, GoalId, MachineId, NewRun, NewTask, RunId, StartedBy, TaskKind};
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use magpie::Magpie;
use server::{Core, TOKEN};
use support::Database;
use uuid::Uuid;

const FILES: [(&str, &[u8]); 2] = [("notes.md", b"the notes"), ("out/data.csv", b"a,b\n1,2\n")];
const NEWER: [(&str, &[u8]); 2] = [
    ("notes.md", b"newer notes"),
    ("out/data.csv", b"a,b\n3,4\n"),
];
const RES: &str = "result: done\nstands: It is written.\nnext: Read the files.\nartifacts: notes.md, out/data.csv\n\nSee the files.";
const NO_GC: [&str; 4] = ["-c", "gc.auto=0", "-c", "maintenance.auto=false"];

fn folder(name: &str) -> PathBuf {
    let f = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forge-{name}"));
    let _ = fs::remove_dir_all(&f);
    fs::create_dir_all(&f).unwrap();
    f
}

fn git_try(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let o = Command::new("git")
        .current_dir(dir)
        .args(NO_GC)
        .args(args)
        .output()
        .ok()?;
    o.status.success().then_some(o.stdout)
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = git_try(dir, args).unwrap_or_else(|| panic!("git {args:?} in {}", dir.display()));
    if args.iter().any(|a| *a == "init" || *a == "clone")
        && let Some(r) = args.last()
    {
        for kv in [
            ["config", "gc.auto", "0"],
            ["config", "maintenance.auto", "false"],
        ] {
            git_try(&dir.join(r), &kv).unwrap();
        }
    }
    out
}

fn commit_as(work: &Path, name: &str, email: &str, args: &[&str]) {
    let n = format!("user.name={name}");
    let e = format!("user.email={email}");
    git(
        work,
        &[&["-c", &n, "-c", &e, "commit", "--quiet"], args].concat(),
    );
}

fn lines(b: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(b)
        .lines()
        .map(str::to_owned)
        .collect()
}
fn file(g: GoalId, n: &str, b: &[u8]) -> (String, Vec<u8>) {
    (forge::path(g.0, n), b.to_vec())
}
fn hex(b: &[u8]) -> String {
    artifacts::sha256(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}
fn forge_url(dir: &Path) -> String {
    format!("file://{}/{{repo}}.git", dir.display())
}

async fn read_artifacts(core: &Core, run: RunId) -> Vec<Vec<u8>> {
    let base = core.agents.strip_suffix("/agents").unwrap();
    let mut out = Vec::new();
    for (n, _) in FILES {
        let r = reqwest::Client::new()
            .get(format!("{base}/runs/{}/artifacts/{n}", run.0))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK, "{n}");
        out.push(r.bytes().await.unwrap().to_vec());
    }
    out
}

async fn until(msg: &str, mut probe: impl AsyncFnMut() -> bool) {
    let dl = Instant::now() + Duration::from_secs(30);
    while !probe().await {
        assert!(Instant::now() < dl, "{msg}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

struct Ctx {
    store: Store,
    database: Database,
    home: PathBuf,
    forge_dir: PathBuf,
    forge: Git,
}

impl Ctx {
    async fn shared<R>(&self, w: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>) -> R {
        self.store.shared(w).await.unwrap()
    }
    async fn drive(&self) {
        forge::drive(&self.store, &self.home, &self.forge).await;
    }
    async fn set_area(&self, g: GoalId, a: &str) {
        assert!(
            self.shared(async |tx| goals::goal_area(tx, g, a).await)
                .await
        );
    }
    fn repo(&self, r: &str) -> PathBuf {
        self.forge_dir.join(format!("{r}.git"))
    }
    fn git(&self, r: &str, args: &[&str]) -> Vec<u8> {
        git(&self.repo(r), args)
    }
    fn show(&self, r: &str, rev: &str, path: &str) -> Vec<u8> {
        self.git(r, &["show", &format!("{rev}:{path}")])
    }
    fn names_in(&self, r: &str, c: &str) -> Vec<String> {
        lines(&self.git(r, &["show", "--format=", "--name-only", c]))
    }
    fn msg(&self, r: &str, c: &str) -> String {
        String::from_utf8(self.git(r, &["log", "-1", "--format=%B", c])).unwrap()
    }
    fn commits(&self, r: &str) -> Vec<String> {
        git_try(&self.repo(r), &["log", "--format=%H"])
            .map(|b| lines(&b))
            .unwrap_or_default()
    }
    fn h(&self, r: &str, g: GoalId, n: &str) -> Option<Vec<u8>> {
        git_try(
            &self.repo(r),
            &["show", &format!("HEAD:{}", forge::path(g.0, n))],
        )
    }
    fn inbox_empty(&self, g: GoalId) -> bool {
        self.git("inbox", &["ls-tree", "HEAD", "--", &g.0.to_string()])
            .is_empty()
    }
    fn core(&self, m: &Magpie, args: &[&str]) -> Core {
        Core::launch(
            &self.database,
            m,
            &[("LINA_HOME", self.home.to_str().unwrap())],
            args,
        )
    }

    async fn setup(name: &str, r: &[&str], area: Option<&str>) -> (Self, GoalId, RunId) {
        let database = support::database(&format!("forge_{name}"));
        database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
        let root = folder(name);
        let (home, forge_dir) = (root.join("home"), root.join("forge"));
        fs::create_dir_all(&forge_dir).unwrap();
        for n in r {
            git(
                &forge_dir,
                &["init", "--quiet", "--bare", &format!("{n}.git")],
            );
        }
        let forge = Git::new(&forge_url(&forge_dir), &forge_dir);
        let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
        let owner = AgentId::new("alpha");
        let q = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.') RETURNING conversation_id";
        let conv: Uuid = store
            .scoped(&owner, async |tx| Ok(tx.query_one(q, &[]).await?.get(0)))
            .await
            .unwrap();
        let (goal, m) = store
            .shared(async |tx| {
                let g = goals::goal_open(tx, &owner, conv, "write", "do it", area, None).await?;
                goals::machine_invite(tx, "box", &owner, "box", Duration::from_secs(600)).await?;
                Ok((
                    g,
                    goals::machine_join(tx, "box", "synthetic-token-box")
                        .await?
                        .unwrap(),
                ))
            })
            .await
            .unwrap();
        let ctx = Self {
            store,
            database,
            home,
            forge_dir,
            forge,
        };
        let run = ctx.prove(goal, m, &FILES).await;
        (ctx, goal, run)
    }

    async fn prove(&self, goal: GoalId, m: MachineId, files: &[(&str, &[u8])]) -> RunId {
        let cl = self
            .shared(async |tx| {
                let t = NewTask {
                    title: "Write it".into(),
                    purpose: "Write it".into(),
                    done_when: "it is written".into(),
                    kind: TaskKind::Other { doer: None },
                    brief: "write".into(),
                    skills: vec![],
                    tool: None,
                    after: vec![],
                    needs: Default::default(),
                    secrets: vec![],
                };
                let task = goals::plan_change(tx, goal, &[t], &[]).await?[0];
                let nr = NewRun {
                    brief: "write",
                    started_by: StartedBy::Plan,
                    tool: None,
                };
                let run = goals::run_queue(tx, task, nr).await?.unwrap();
                let cl = goals::run_claim(tx, m, &["claude".into()], &[], Duration::from_secs(600))
                    .await?
                    .unwrap();
                assert_eq!(cl.run, run);
                Ok(cl)
            })
            .await;
        for (n, b) in files {
            assert!(
                artifacts::keep(&self.store, &self.home, cl.run, cl.claim, n, b.to_vec())
                    .await
                    .unwrap()
            );
        }
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            result: Some(RES),
            head: None,
        };
        assert!(
            self.shared(async |tx| goals::run_end(tx, cl.run, cl.claim, end).await)
                .await
        );
        verify::one(&self.store, cl.run).await.unwrap();
        let st: String = self
            .shared(async |tx| {
                Ok(tx
                    .query_one(
                        "SELECT state FROM goals.runs WHERE run_id = $1",
                        &[&cl.run.0],
                    )
                    .await?
                    .get(0))
            })
            .await;
        assert_eq!(st, "proven");
        cl.run
    }

    async fn given(name: &str) -> (Self, GoalId, RunId, String) {
        let (c, g, r) = Self::setup(name, &["inbox", "album"], None).await;
        let inbox = c.in_inbox(g, r).await;
        (c, g, r, inbox)
    }
    async fn owner_save(&self, repo: &str, files: &[(String, Vec<u8>)]) {
        let a = Author {
            name: "owner".into(),
            email: "owner@example.com".into(),
        };
        self.forge
            .commit(repo, Change::Write(files), &a, "Save")
            .await
            .unwrap();
    }
    fn refuse(&self, r: &str) -> PathBuf {
        let h = self.repo(r).join("hooks/pre-receive");
        fs::write(&h, "#!/bin/sh\necho 'write access denied' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&h, fs::Permissions::from_mode(0o755)).unwrap();
        h
    }
    async fn rows(&self, run: RunId) -> Vec<(String, String, Option<String>)> {
        let q = "SELECT name, encode(sha256, 'hex'), commit FROM goals.artifacts WHERE run_id = $1 ORDER BY name";
        self.shared(async |tx| {
            Ok(tx
                .query(q, &[&run.0])
                .await?
                .iter()
                .map(|r| (r.get(0), r.get(1), r.get(2)))
                .collect())
        })
        .await
    }
    async fn placed(&self, run: RunId) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        for (n, _) in FILES {
            let c = self
                .shared(async |tx| goals::artifact(tx, run, n).await)
                .await
                .unwrap()
                .commit
                .unwrap();
            out.push((n.to_owned(), c.repo, c.id));
        }
        out
    }
    async fn in_inbox(&self, g: GoalId, r: RunId) -> String {
        self.drive_to("inbox", g, r).await;
        self.set_area(g, "album").await;
        self.commits("inbox")[0].clone()
    }
    async fn drive_to(&self, repo: &str, goal: GoalId, run: RunId) {
        self.drive().await;
        let cs = self.commits(repo);
        assert_eq!(cs.len(), 1, "one commit in {repo}");
        let paths: Vec<String> = FILES
            .iter()
            .map(|(n, _)| format!("{}/{n}", goal.0))
            .collect();
        assert_eq!(self.names_in(repo, &cs[0]), paths);
        for ((n, b), p) in FILES.iter().zip(&paths) {
            assert_eq!(&self.show(repo, "HEAD", p), b, "{n}");
        }
        let exp: Vec<_> = FILES
            .iter()
            .map(|(n, b)| ((*n).to_owned(), hex(b), Some(cs[0].clone())))
            .collect();
        assert_eq!(self.rows(run).await, exp);
        assert!(!self.home.join("artifacts").join(run.0.to_string()).exists());
    }
    async fn readable(&self, forge: &Git, goal: GoalId, run: RunId) {
        for ((n, r, c), (_, b)) in self.placed(run).await.into_iter().zip(FILES) {
            assert_eq!(
                forge
                    .read(&r, Some(&c), &forge::path(goal.0, &n))
                    .await
                    .unwrap(),
                b,
                "{n} at {r} {c}"
            );
        }
    }
    async fn assert_placed(&self, run: RunId, repo: &str, commit: &str) {
        for (_, r, c) in self.placed(run).await {
            assert_eq!((r.as_str(), c.as_str()), (repo, commit));
        }
    }
    async fn check_read(&self, forge: &Git, g: GoalId, r: RunId, repo: &str, commit: &str) {
        self.assert_placed(r, repo, commit).await;
        self.readable(forge, g, r).await;
    }
    async fn both_kept(&self, forge: &Git, g: GoalId, run: RunId, inbox: &str) {
        assert_eq!(
            self.h("album", g, "notes.md"),
            Some(b"the owner's notes".to_vec())
        );
        assert_eq!(
            self.h("album", g, "out/data.csv"),
            Some(FILES[1].1.to_vec())
        );
        assert_eq!(self.h("inbox", g, "notes.md"), Some(FILES[0].1.to_vec()));
        assert_eq!(self.h("inbox", g, "out/data.csv"), None);
        let p = self.placed(run).await;
        assert_eq!(
            (p[0].1.as_str(), p[0].2.as_str(), p[1].1.as_str()),
            ("inbox", inbox, "album")
        );
        self.readable(forge, g, run).await;
    }
    async fn drive_w(&self, repo: &'static str, files: Vec<(String, Vec<u8>)>) -> Watched {
        let f = Watched {
            git: Git::new(&forge_url(&self.forge_dir), &self.forge_dir),
            forge: self.forge_dir.clone(),
            before: Mutex::new(Some((repo, files))),
        };
        forge::drive(&self.store, &self.home, &f).await;
        assert!(f.before.lock().unwrap().is_none(), "the save ran");
        f
    }
    async fn assert_moved(&self, g: GoalId, run: RunId, from: &str, src_id: &str, to: &str) {
        let paths: Vec<String> = FILES.iter().map(|(n, _)| format!("{}/{n}", g.0)).collect();
        let dst = self.commits(to);
        assert_eq!(dst.len(), 1, "one commit in {to}");
        assert_eq!(self.names_in(to, &dst[0]), paths);
        let moved = self.msg(to, &dst[0]);
        if from != "inbox" {
            assert!(moved.contains(&format!("from {from}")), "{moved}");
        }
        assert!(moved.contains(src_id), "{moved}");
        let src = self.commits(from);
        assert_eq!((src.len(), src[1].as_str()), (2, src_id));
        assert_eq!(self.names_in(from, &src[0]), paths);
        assert!(self.msg(from, &src[0]).contains(&dst[0]));
        assert!(
            self.git(from, &["ls-tree", "HEAD", "--", &g.0.to_string()])
                .is_empty()
        );
        for ((_, b), p) in FILES.iter().zip(&paths) {
            assert_eq!(&self.show(to, "HEAD", p), b);
            assert_eq!(&self.show(from, src_id, p), b, "earlier {p}");
        }
        self.assert_placed(run, to, &dst[0]).await;
    }
}

#[tokio::test]
async fn a_proven_runs_files_are_committed_once_under_the_goals_folder_of_its_areas_repository() {
    let (c, g, r) = Ctx::setup("area", &["album", "inbox"], Some("album")).await;
    c.drive_to("album", g, r).await;
    assert!(c.commits("inbox").is_empty());
    c.drive().await;
    for (_, b) in FILES {
        let p = artifacts::blob(&c.home, r, &artifacts::sha256(b));
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b).unwrap();
    }
    let q = "UPDATE goals.artifacts SET repo = NULL, commit = NULL WHERE run_id = $1";
    c.shared(async |tx| {
        tx.execute(q, &[&r.0]).await?;
        Ok(())
    })
    .await;
    c.drive_to("album", g, r).await;
}

#[tokio::test]
async fn a_goal_with_no_area_commits_its_files_to_the_inbox_repository() {
    let (c, g, r) = Ctx::setup("inbox", &["inbox"], None).await;
    c.drive_to("inbox", g, r).await;
}

#[tokio::test]
async fn a_commit_that_fails_leaves_the_staged_files_and_rows_for_the_next_pass() {
    let (c, g, r) = Ctx::setup("failed", &["album"], Some("album")).await;
    let hook = c.refuse("album");
    c.drive().await;
    let uncommitted: Vec<_> = FILES
        .iter()
        .map(|(n, b)| ((*n).to_owned(), hex(b), None))
        .collect();
    assert_eq!(c.rows(r).await, uncommitted);
    for (_, b) in FILES {
        assert!(artifacts::blob(&c.home, r, &artifacts::sha256(b)).exists());
    }
    assert!(c.commits("album").is_empty());
    fs::remove_file(&hook).unwrap();
    c.drive_to("album", g, r).await;
}

#[tokio::test]
async fn the_read_path_returns_the_same_bytes_from_the_forge_once_the_staged_copy_is_gone() {
    let (c, _, r) = Ctx::setup("read", &["inbox"], None).await;
    let exp: Vec<Vec<u8>> = FILES.iter().map(|(_, b)| b.to_vec()).collect();
    let magpie = Magpie::start(Vec::new());
    let mut staged = c.core(&magpie, &[]);
    assert_eq!(read_artifacts(&staged, r).await, exp);
    staged.terminate();

    let core = c.core(&magpie, &["--forge", &c.forge.url]);
    until("not committed", async || {
        c.rows(r).await.iter().all(|(_, _, x)| x.is_some())
    })
    .await;
    until("staged copy kept", async || {
        !c.home.join("artifacts").join(r.0.to_string()).exists()
    })
    .await;
    assert_eq!(read_artifacts(&core, r).await, exp);
}

#[tokio::test]
async fn a_goal_given_an_area_moves_its_files_to_the_areas_repository_in_one_commit() {
    let (c, g, r) = Ctx::setup("move", &["inbox", "album"], None).await;
    let until_repo = async |repo: &str| {
        until(&format!("did not reach {repo}"), async || {
            c.rows(r).await.iter().all(|(_, _, x)| x.is_some())
                && c.placed(r).await.iter().all(|(_, at, _)| at == repo)
                && (repo == "inbox" || c.commits("inbox").len() >= 2)
        })
        .await;
    };
    let magpie = Magpie::start(Vec::new());
    let core = c.core(&magpie, &["--forge", &c.forge.url]);
    until_repo("inbox").await;
    let before = read_artifacts(&core, r).await;
    let inbox = c.commits("inbox")[0].clone();
    c.set_area(g, "album").await;
    until_repo("album").await;
    c.assert_moved(g, r, "inbox", &inbox, "album").await;
    assert_eq!(read_artifacts(&core, r).await, before);
}

#[tokio::test]
async fn a_move_that_stops_half_way_stays_readable_and_finishes_with_no_second_copy() {
    let (c, g, r) = Ctx::setup("move_half", &["inbox", "album"], None).await;
    let inbox = c.in_inbox(g, r).await;
    let hook = c.refuse("inbox");
    c.drive().await;
    let album = c.commits("album");
    assert_eq!((album.len(), c.commits("inbox")), (1, vec![inbox]));
    c.check_read(&c.forge, g, r, "album", &album[0]).await;
    fs::remove_file(hook).unwrap();
    for _ in 0..2 {
        c.drive().await;
        assert_eq!((&c.commits("album"), c.commits("inbox").len()), (&album, 2));
        c.check_read(&c.forge, g, r, "album", &album[0]).await;
    }
}

#[tokio::test]
async fn a_move_without_write_access_to_the_areas_repository_leaves_the_files_where_they_are() {
    let (c, g, r) = Ctx::setup("move_refused", &["inbox", "album"], None).await;
    let inbox = c.in_inbox(g, r).await;
    let before = c.placed(r).await;
    c.refuse("album");
    c.drive().await;
    assert!(c.commits("album").is_empty());
    assert_eq!(c.commits("inbox"), [inbox]);
    assert_eq!(c.placed(r).await, before);
    c.readable(&c.forge, g, r).await;
}

#[tokio::test]
async fn a_move_takes_the_folder_as_the_inbox_holds_it_and_keeps_each_runs_version_readable() {
    let (c, g, r) = Ctx::setup("move_desk", &["inbox", "album"], None).await;
    let inbox = c.in_inbox(g, r).await;
    let saved = [
        file(g, "notes.md", b"the owner's notes"),
        file(g, "plan.txt", b"a plan"),
    ];
    c.owner_save(forge::INBOX, &saved).await;
    c.drive().await;
    let album = c.commits("album");
    assert_eq!(album.len(), 1, "one commit in album");
    for (p, b) in &saved {
        assert_eq!(&c.show("album", "HEAD", p), b);
    }
    assert_eq!(c.h("album", g, "out/data.csv"), Some(FILES[1].1.to_vec()));
    assert!(c.inbox_empty(g));
    let exp = [
        ("notes.md".into(), "inbox".into(), inbox),
        ("out/data.csv".into(), "album".into(), album[0].clone()),
    ];
    assert_eq!(c.placed(r).await, exp);
    c.readable(&c.forge, g, r).await;
}

type PushHook = Option<(&'static str, Vec<(String, Vec<u8>)>)>;

struct Watched {
    git: Git,
    forge: PathBuf,
    before: Mutex<PushHook>,
}

macro_rules! fwd { ($($f:ident($($a:ident: $t:ty),*) -> $r:ty;)*) => { $(async fn $f(&self, $($a: $t),*) -> Result<$r, ForgeError> { self.git.$f($($a),*).await })* }; }

impl Forge for Watched {
    async fn lock(&self) -> Writes<'_> {
        self.git.lock().await
    }
    async fn commit_held(
        &self,
        w: &Writes<'_>,
        repo: &str,
        ch: Change<'_>,
        au: &Author,
        msg: &str,
    ) -> Result<String, ForgeError> {
        let due = {
            let mut b = self.before.lock().unwrap();
            b.as_ref()
                .is_some_and(|(at, _)| *at == repo)
                .then(|| b.take())
                .flatten()
        };
        if let Some((at, saves)) = due {
            let dir = self.forge.join("pushes").join(Uuid::new_v4().to_string());
            let bare = self.forge.join(format!("{at}.git"));
            git(
                &self.forge,
                &["clone", "-q", bare.to_str().unwrap(), dir.to_str().unwrap()],
            );
            for (path, bytes) in &saves {
                let p = dir.join(path);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, bytes).unwrap();
            }
            git(&dir, &["add", "-A"]);
            commit_as(&dir, "owner", "owner@example.com", &["-m", "Save"]);
            git(&dir, &["push", "-q", "origin", "HEAD"]);
        }
        self.git.commit_held(w, repo, ch, au, msg).await
    }
    fwd! { read(r: &str, c: Option<&str>, p: &str) -> Vec<u8>; tree(r: &str) -> Vec<Entry>; history(r: &str, p: &str) -> Vec<Version>; diff(r: &str, p: &str, f: &str, t: &str) -> String; search(r: &str, q: &str) -> Vec<Hit>; head(r: &str) -> Option<String>; files(r: &str, c: &str, s: &str) -> Vec<(String, Vec<u8>)>; }
}

#[tokio::test]
async fn a_file_the_area_holds_with_other_bytes_stays_in_both_repositories() {
    let (c, g, r, inbox) = Ctx::given("move-other").await;
    c.owner_save("album", &[file(g, "notes.md", b"the owner's notes")])
        .await;
    c.drive().await;
    c.both_kept(&c.forge, g, r, &inbox).await;
    let (album, kept) = (c.commits("album"), c.commits("inbox"));
    c.drive().await;
    assert_eq!((c.commits("album"), c.commits("inbox")), (album, kept));
}

#[tokio::test]
async fn a_save_in_the_area_between_the_moves_look_and_its_commit_stays() {
    let (c, g, r, inbox) = Ctx::given("move-area-save").await;
    let f = c
        .drive_w("album", vec![file(g, "notes.md", b"the owner's notes")])
        .await;
    c.both_kept(&f.git, g, r, &inbox).await;
}

#[tokio::test]
async fn a_save_in_the_inbox_between_the_copy_and_the_removal_stays_and_moves_on_the_next_pass() {
    let (c, g, r, _) = Ctx::given("move-inbox-save").await;
    let saves = vec![
        file(g, "notes.md", b"the owner's edit"),
        file(g, "late.txt", b"late"),
    ];
    let f = c.drive_w("inbox", saves).await;
    let edit = Some(b"the owner's edit".to_vec());
    assert_eq!(c.h("inbox", g, "notes.md"), edit);
    assert_eq!(c.h("inbox", g, "late.txt"), Some(b"late".to_vec()));
    assert_eq!(c.h("inbox", g, "out/data.csv"), None);
    forge::drive(&c.store, &c.home, &f.git).await;
    assert_eq!(c.h("album", g, "late.txt"), Some(b"late".to_vec()));
    assert_eq!(c.h("inbox", g, "late.txt"), None);
    assert_eq!(c.h("inbox", g, "notes.md"), edit);
    assert_eq!(c.h("album", g, "notes.md"), Some(FILES[0].1.to_vec()));
    c.readable(&f.git, g, r).await;
}

#[tokio::test]
async fn a_save_to_the_goals_inbox_folder_after_the_move_moves_on_the_next_pass() {
    let (c, g, r, _) = Ctx::given("move-after").await;
    c.drive().await;
    assert!(c.inbox_empty(g));
    c.drive().await;
    c.owner_save(forge::INBOX, &[file(g, "late.txt", b"late")])
        .await;
    c.drive().await;
    assert_eq!(c.h("album", g, "late.txt"), Some(b"late".to_vec()));
    assert!(c.inbox_empty(g));
    c.readable(&c.forge, g, r).await;
}

#[tokio::test]
async fn a_goal_whose_newer_files_went_straight_to_the_area_keeps_both_versions() {
    let (c, g, r, inbox) = Ctx::given("move-newer").await;
    let q = "SELECT node_id FROM public.nodes WHERE name = 'box'";
    let m: Uuid = c
        .shared(async |tx| Ok(tx.query_one(q, &[]).await?.get(0)))
        .await;
    c.prove(g, MachineId(m), &NEWER).await;
    c.drive().await;
    assert_eq!(
        c.commits("album").len(),
        1,
        "the older files replace nothing"
    );
    for ((n, newer), (_, older)) in NEWER.iter().zip(FILES) {
        assert_eq!(c.h("album", g, n), Some(newer.to_vec()));
        assert_eq!(c.h("inbox", g, n), Some(older.to_vec()));
    }
    assert_eq!(c.commits("inbox"), std::slice::from_ref(&inbox));
    c.check_read(&c.forge, g, r, "inbox", &inbox).await;
}

#[tokio::test]
async fn changing_a_goals_area_moves_its_files_to_the_new_areas_repository_in_one_commit() {
    let (c, g, r) = Ctx::setup("move_area", &["inbox", "album", "shelf"], Some("album")).await;
    c.drive_to("album", g, r).await;
    let src = c.commits("album")[0].clone();
    assert!(c.commits("inbox").is_empty());
    c.set_area(g, "shelf").await;
    c.drive().await;
    c.assert_moved(g, r, "album", &src, "shelf").await;
    assert!(c.commits("inbox").is_empty());
    c.drive().await;
    assert_eq!((c.commits("shelf").len(), c.commits("album").len()), (1, 2));
    assert!(c.commits("inbox").is_empty());
}

#[tokio::test]
async fn naming_the_inbox_as_an_area_leaves_the_goals_files_there() {
    let (c, g, r) = Ctx::setup("area_inbox", &["inbox"], None).await;
    c.drive_to("inbox", g, r).await;
    let inbox = c.commits("inbox");
    assert_eq!(inbox.len(), 1);
    c.set_area(g, forge::INBOX).await;
    c.drive().await;
    assert_eq!(c.commits("inbox"), inbox);
    for (n, b) in FILES {
        assert_eq!(c.h("inbox", g, n), Some(b.to_vec()));
    }
    c.assert_placed(r, forge::INBOX, &inbox[0]).await;
}

#[tokio::test]
async fn a_file_saved_in_the_area_with_no_row_moves_when_the_area_changes() {
    let (c, g, r) = Ctx::setup("desk_area", &["inbox", "album", "shelf"], Some("album")).await;
    c.drive_to("album", g, r).await;
    c.owner_save("album", &[file(g, "plan.txt", b"a plan")])
        .await;
    c.set_area(g, "shelf").await;
    c.drive().await;
    assert_eq!(c.h("shelf", g, "plan.txt"), Some(b"a plan".to_vec()));
    assert_eq!(c.h("album", g, "plan.txt"), None);
    assert_eq!(c.h("album", g, "notes.md"), None);
}

fn clone_album(name: &str) -> (Git, PathBuf) {
    let root = folder(name);
    let fd = root.join("forge");
    fs::create_dir_all(&fd).unwrap();
    git(&fd, &["init", "--quiet", "--bare", "album.git"]);
    git(
        &fd.join("album.git"),
        &["config", "uploadpack.allowFilter", "true"],
    );
    let work = root.join("work");
    git(
        &root,
        &[
            "clone",
            "--quiet",
            fd.join("album.git").to_str().unwrap(),
            "work",
        ],
    );
    (Git::new(&forge_url(&fd), &fd), work)
}

#[tokio::test]
async fn the_listing_of_2000_files_and_200_commits_takes_at_most_half_again_the_bare_tree() {
    let (forge, work) = clone_album("listing-time");
    for file in 0..2000 {
        let dir = work.join(format!("part{}", file / 100));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("file{file}.md")), format!("file {file}\n")).unwrap();
    }
    git(&work, &["add", "--all"]);
    commit_as(
        &work,
        "Someone",
        "someone@example.com",
        &["--all", "--message", "first"],
    );
    for n in 1..200 {
        for k in 0..5 {
            let file = (n * 37 + k * 401) % 2000;
            let p = work.join(format!("part{}/file{file}.md", file / 100));
            let mut b = fs::read(&p).unwrap();
            b.extend(format!("change {n}\n").as_bytes());
            fs::write(p, b).unwrap();
        }
        commit_as(
            &work,
            "Someone",
            "someone@example.com",
            &["--all", "--message", &format!("change {n}")],
        );
    }
    git(&work, &["push", "--quiet", "origin", "HEAD"]);

    let listed = forge.listing("album").await.unwrap();
    assert_eq!(
        listed
            .iter()
            .filter(|e| matches!(e.kind, ListedKind::File { .. }))
            .count(),
        2000
    );
    let (mut bare_tree, mut listing) = (Duration::MAX, Duration::MAX);
    for round in 0..21 {
        for op in [round % 2, 1 - round % 2] {
            let s = Instant::now();
            if op == 0 {
                forge.tree("album").await.unwrap();
            } else {
                forge.listing("album").await.unwrap();
            }
            if op == 0 {
                bare_tree = bare_tree.min(s.elapsed());
            } else {
                listing = listing.min(s.elapsed());
            }
        }
    }
    eprintln!("fastest of 21: tree {bare_tree:?}, listing {listing:?}");
    assert!(
        listing <= bare_tree * 3 / 2,
        "the listing took {listing:?}, the tree {bare_tree:?}"
    );
}

#[tokio::test]
async fn files_whose_names_start_like_the_logs_framing_are_listed_with_their_change() {
    const NAMES: [&str; 8] = [
        "\u{1}a.md",
        "\u{1}b.md",
        "\n:a.md",
        "\nM",
        "\na.md",
        "\nb.md",
        ":c.md",
        "M",
    ];
    let (forge, work) = clone_album("listing-newline");
    for name in NAMES {
        fs::write(work.join(name), b"x").unwrap();
    }
    git(&work, &["add", "--all"]);
    commit_as(
        &work,
        "Someone",
        "someone@example.com",
        &["--message", "one"],
    );
    git(&work, &["push", "--quiet", "origin", "HEAD"]);
    let listed = forge.listing("album").await.unwrap();
    let mut names: Vec<&str> = listed.iter().map(|e| e.path.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, NAMES);
}

#[tokio::test]
async fn a_proven_runs_files_for_an_area_with_no_repository_make_it_and_land_there() {
    let (c, g, r) = Ctx::setup("absent_area", &[], Some("album")).await;
    c.drive_to("album", g, r).await;
}

#[tokio::test]
async fn a_repository_on_a_percent_encoded_file_forge_is_made_where_git_reads_it() {
    let root = folder("encoded-forge");
    let forge = Git::new(
        &format!("file://{}/my%20forge/{{repo}}.git", root.display()),
        &root.join("home"),
    );
    let files = [("notes.md".to_owned(), b"the notes".to_vec())];
    let commit = forge
        .commit("album", Change::Write(&files), &Author::core(), "Save")
        .await
        .unwrap();
    let made = root.join("my forge").join("album.git");
    assert_eq!(lines(&git(&made, &["log", "--format=%H"])), vec![commit]);
    assert_eq!(
        forge.read("album", None, "notes.md").await.unwrap(),
        b"the notes"
    );
}
