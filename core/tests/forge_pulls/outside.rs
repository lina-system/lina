//! The copy of a repository's branches and tags to an outside host (lina#1139).

use super::*;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, Uri, header};
use axum::http::{StatusCode as Answer, header::CONTENT_TYPE};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use lina_core::forge::sync::Scope;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

struct Hosts {
    root: PathBuf,
    forge_dir: PathBuf,
    outside: PathBuf,
    album: PathBuf,
    forge: Git,
    store: Store,
    // After the store, so that its connections close before the database goes.
    _database: Database,
}

/// A script the repository `album` of `host` runs before it takes a push.
pub(super) fn hook(host: &Path, name: &str, script: &str) {
    let path = host.join("album.git/hooks").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

pub(super) fn refs(host: &Path) -> Vec<String> {
    let dir = host.join("album.git");
    git(&dir, &["for-each-ref", "--format=%(refname) %(objectname)"])
        .lines()
        .map(str::to_owned)
        .collect()
}

impl Hosts {
    async fn setup(name: &str) -> Self {
        let root = folder(name);
        let (forge_dir, outside) = (root.join("forge"), root.join("outside"));
        for host in [&forge_dir, &outside] {
            bare(host, "album", "sha1");
        }
        let album = clone_of(&root, &forge_dir, "album", "album");
        push(&album, "main", "a.txt", "one\n");
        let forge = Git::new(&forge_url(&forge_dir), &root.join("home"));
        let (database, store) = sync_store(name).await;
        Self {
            store,
            _database: database,
            root,
            forge_dir,
            outside,
            album,
            forge,
        }
    }

    /// The copy as a core that just started has it.
    fn sync(&self) -> OutsideSync {
        let album = vec!["album".to_owned()];
        OutsideSync::new(Some(&forge_url(&self.outside)), album, true)
            .unwrap()
            .unwrap()
    }

    /// The copy over HTTP, to a host that answers 413 to a push over 50 kB.
    async fn sync_over_http(&self) -> OutsideSync {
        let routes = Router::new()
            .fallback(git_over_http)
            .layer(DefaultBodyLimit::max(50_000))
            .with_state(self.outside.clone());
        let there = self.outside.join("album.git");
        git(&there, &["config", "http.receivepack", "true"]);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/{{repo}}.git", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        OutsideSync::new(Some(&url), vec!["album".to_owned()], true)
            .unwrap()
            .unwrap()
    }

    /// Whether `branch` is outside as the Forge has it.
    fn copied(&self, branch: &str) -> bool {
        let inside = tip(&self.forge_dir, "album", branch);
        inside.is_some() && self.at(branch) == inside
    }

    fn delete(&self, branch: &str) {
        let gone = format!(":refs/heads/{branch}");
        git(&self.album, &["push", "--quiet", "origin", &gone]);
    }

    fn at(&self, branch: &str) -> Option<String> {
        tip(&self.outside, "album", branch)
    }

    /// Pushes `object` from the album's clone to the Forge as the branch `a` and as 14 branches the outside host hangs
    /// up on, or deletes them there when it is empty. The host counts each push it gets from now on.
    fn push_many(&self, object: &str) {
        let counted = format!(
            "echo push >> '{}'\ngrep -q refs/heads/bad && kill -9 $PPID\nexit 0",
            self.root.join("pushes").display()
        );
        hook(&self.outside, "pre-receive", &counted);
        let mut specs = vec![format!("{object}:refs/heads/a")];
        specs.extend((0..14).map(|n| format!("{object}:refs/heads/bad{n:02}")));
        let mut args = vec!["push", "--quiet", "origin"];
        args.extend(specs.iter().map(String::as_str));
        git(&self.album, &args);
    }

    /// The copy of [`Hosts::push_many`]'s branches, for a test that deletes them.
    async fn copy_many(&self) {
        self.push_many("HEAD");
        fs::remove_file(self.outside.join("album.git/hooks/pre-receive")).unwrap();
        self.sync().drive(&self.store, &self.forge).await;
    }

    fn pushes(&self) -> usize {
        let counted = fs::read_to_string(self.root.join("pushes")).unwrap();
        counted.lines().count()
    }

    async fn refused(&self) -> Vec<(String, String)> {
        let q = "SELECT name, refused FROM goals.forge_sync_refs WHERE refused IS NOT NULL ORDER BY name";
        let rows = self.store.shared(async |tx| Ok(tx.query(q, &[]).await?));
        let rows = rows.await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    }
}

#[tokio::test]
async fn annotated_and_lightweight_tags_go_outside_as_they_are() {
    let h = Hosts::setup("sync_tags").await;
    git(&h.album, &["tag", "light"]);
    git(&h.album, &["tag", "--annotate", "v1", "--message", "First"]);
    git(&h.album, &["push", "--quiet", "origin", "light", "v1"]);
    let scope = Scope::parse("refs/heads/*,refs/tags/*").unwrap();
    let mut sync = h.sync().with_refs(scope);
    sync.drive(&h.store, &h.forge).await;
    assert_eq!(refs(&h.outside), refs(&h.forge_dir));

    // A tag that is another one outside is no more overwritten than a branch, and nothing else waits for it.
    git(&h.album, &["tag", "--force", "light", "v1"]);
    git(&h.album, &["push", "--quiet", "--force", "origin", "light"]);
    let next = push(&h.album, "next", "b.txt", "two\n");
    sync.drive(&h.store, &h.forge).await;
    assert_ne!(refs(&h.outside), refs(&h.forge_dir));
    assert_eq!(h.at("next"), Some(next));
    assert_eq!(h.refused().await[0].0, "refs/tags/light");
}

#[tokio::test]
async fn a_tag_nobody_named_stays_inside_while_its_branch_is_copied() {
    let h = Hosts::setup("sync_no_tags").await;
    git(&h.album, &["tag", "light"]);
    git(&h.album, &["tag", "--annotate", "v1", "--message", "First"]);
    git(&h.album, &["push", "--quiet", "origin", "light", "v1"]);
    h.sync().drive(&h.store, &h.forge).await;
    let main = tip(&h.forge_dir, "album", "main").unwrap();
    assert_eq!(refs(&h.outside), [format!("refs/heads/main {main}")]);
}

#[tokio::test]
async fn only_the_named_refs_go_outside() {
    let h = Hosts::setup("sync_scope").await;
    for branch in ["lina/work", "release/1", "private"] {
        push(&h.album, branch, "b.txt", branch);
    }
    git(&h.album, &["tag", "draft"]);
    git(&h.album, &["tag", "--annotate", "v1", "--message", "First"]);
    git(&h.album, &["push", "--quiet", "origin", "draft", "v1"]);
    let scope =
        "refs/heads/*,^refs/heads/lina/*,^refs/heads/private,refs/tags/v*:refs/lina/tags/v*";
    let mut sync = h.sync().with_refs(Scope::parse(scope).unwrap());
    sync.drive(&h.store, &h.forge).await;
    let there = refs(&h.outside);
    let names: Vec<_> = there.iter().map(|r| r.split(' ').next().unwrap()).collect();
    assert_eq!(
        names,
        [
            "refs/heads/main",
            "refs/heads/release/1",
            "refs/lina/tags/v1"
        ]
    );
}

#[tokio::test]
async fn a_branch_deleted_in_the_forge_is_deleted_outside_only_when_the_copy_made_it() {
    let h = Hosts::setup("sync_delete").await;
    for branch in ["work", "moved", "guarded", "before"] {
        push(&h.album, branch, "b.txt", branch);
    }
    // The outside host held these before the copy: one of them at the commit the Forge has too.
    let theirs = clone_of(&h.root, &h.forge_dir, "album", "theirs");
    let to = h.outside.join("album.git").display().to_string();
    git(
        &theirs,
        &["push", "--quiet", &to, "origin/before:refs/heads/before"],
    );
    git(
        &theirs,
        &["push", "--quiet", &to, "origin/before:refs/heads/foreign"],
    );
    h.sync().drive(&h.store, &h.forge).await;
    git(
        &theirs,
        &["checkout", "--quiet", "--detach", "origin/moved"],
    );
    git(
        &theirs,
        &["commit", "--quiet", "--allow-empty", "--message", "Outside"],
    );
    git(&theirs, &["push", "--quiet", &to, "HEAD:refs/heads/moved"]);
    hook(&h.outside, "update", "[ \"$1\" != refs/heads/guarded ]");
    for branch in ["work", "moved", "guarded", "before"] {
        h.delete(branch);
    }
    // `work` is in the way of this one until it is gone.
    let below = push(&h.album, "work/next", "c.txt", "three\n");

    // A core started since knows what the last one pushed.
    let mut sync = h.sync();
    sync.drive(&h.store, &h.forge).await;

    assert_eq!(h.at("work"), None);
    assert_eq!(h.at("work/next"), Some(below));
    for kept in ["main", "moved", "guarded", "before", "foreign"] {
        assert!(h.at(kept).is_some(), "{kept}");
    }
    let refused: Vec<_> = h.refused().await.into_iter().map(|r| r.0).collect();
    assert_eq!(refused, ["refs/heads/guarded", "refs/heads/moved"]);

    // A Forge that lost the repository takes nothing with it.
    fs::remove_dir_all(h.forge_dir.join("album.git")).unwrap();
    bare(&h.forge_dir, "album", "sha1");
    let before = refs(&h.outside);
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!(refs(&h.outside), before);
}

#[tokio::test]
async fn the_outside_default_branch_stays_though_the_host_would_let_it_go() {
    let h = Hosts::setup("sync_default").await;
    let there = h.outside.join("album.git");
    git(&there, &["config", "receive.denyDeleteCurrent", "ignore"]);
    git(&there, &["config", "receive.denyDeletes", "false"]);
    for branch in ["work", "next"] {
        push(&h.album, branch, "b.txt", branch);
    }
    h.sync().drive(&h.store, &h.forge).await;
    // The Forge's own repository would refuse this one as a push.
    let inside = h.forge_dir.join("album.git");
    git(&inside, &["update-ref", "-d", "refs/heads/main"]);
    h.delete("work");

    // A host that names no default branch loses nothing.
    let head = |branch: &str| {
        let to = format!("refs/heads/{branch}");
        git(&there, &["symbolic-ref", "HEAD", &to]);
    };
    head("nowhere");
    h.sync().drive(&h.store, &h.forge).await;
    let unnamed = "the outside host does not say which branch is its default".to_owned();
    assert_eq!(
        h.refused().await,
        [
            ("refs/heads/main".to_owned(), unnamed.clone()),
            ("refs/heads/work".to_owned(), unnamed)
        ]
    );
    assert!(h.at("main").is_some() && h.at("work").is_some());

    head("main");
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!(h.at("work"), None);
    assert!(h.at("main").is_some());
    let default = "it is the outside host's default branch".to_owned();
    assert_eq!(h.refused().await, [("refs/heads/main".to_owned(), default)]);

    // Nothing but the core's own check kept it.
    head("next");
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!(h.at("main"), None);
    assert!(h.at("next").is_some());
}

#[tokio::test]
async fn one_refused_branch_does_not_hold_back_the_others() {
    let h = Hosts::setup("sync_refused").await;
    let mut sync = h.sync();
    sync.drive(&h.store, &h.forge).await;
    let theirs = clone_of(&h.root, &h.outside, "album", "theirs");
    git(&theirs, &["reset", "--quiet", "--hard", "origin/main"]);
    let moved = push(&theirs, "main", "o.txt", "outside\n");
    // This host refuses a whole push for one ref in it.
    hook(&h.outside, "pre-receive", "! grep -q refs/heads/bad");
    push(&h.album, "main", "i.txt", "inside\n");
    let mut good = Vec::new();
    for branch in ["bad", "one", "two", "three"] {
        good.push((branch, push(&h.album, branch, "b.txt", branch)));
    }
    good.remove(0);
    sync.drive(&h.store, &h.forge).await;
    // The refused ones wait; what the Forge gets meanwhile does not.
    good.push(("next", push(&h.album, "next", "n.txt", "next\n")));
    sync.drive(&h.store, &h.forge).await;

    assert_eq!(h.at("main"), Some(moved));
    assert_eq!(h.at("bad"), None);
    for (branch, commit) in good {
        assert_eq!(h.at(branch), Some(commit), "{branch}");
    }
    let refused = h.refused().await;
    let refused: Vec<_> = refused
        .iter()
        .map(|(n, w)| (n.as_str(), w.as_str()))
        .collect();
    assert_eq!(
        refused,
        [
            ("refs/heads/bad", "the outside host refused it"),
            (
                "refs/heads/main",
                "the outside host holds other commits under this name"
            ),
        ]
    );
}

#[tokio::test]
async fn a_branch_the_host_hangs_up_on_holds_back_no_other() {
    let h = Hosts::setup("sync_hangup").await;
    for branch in ["guarded", "work"] {
        push(&h.album, branch, "b.txt", branch);
    }
    h.sync().drive(&h.store, &h.forge).await;
    let hang_up = "grep -q -e refs/heads/guarded -e refs/heads/zbad && kill -9 $PPID\nexit 0";
    hook(&h.outside, "pre-receive", hang_up);
    // This one arrives, and only the answer is lost.
    let lost = "[ \"$1\" = committed ] && grep -q refs/heads/late && kill -9 $PPID\nexit 0";
    hook(&h.outside, "reference-transaction", lost);
    for branch in ["guarded", "work"] {
        h.delete(branch);
    }
    for branch in ["late", "one", "two", "zbad"] {
        push(&h.album, branch, "c.txt", branch);
    }
    h.sync().drive(&h.store, &h.forge).await;

    for branch in ["late", "one", "two"] {
        assert!(h.copied(branch), "{branch}");
    }
    assert_eq!((h.at("work"), h.at("zbad")), (None, None));
    assert!(h.at("guarded").is_some());
    let why = "git push: failed".to_owned();
    let refused = ["refs/heads/guarded", "refs/heads/zbad"].map(|n| (n.to_owned(), why.clone()));
    assert_eq!(h.refused().await, refused);
    let q = "SELECT commit FROM goals.forge_sync_refs WHERE name = 'refs/heads/late'";
    let kept = h.store.shared(async |tx| Ok(tx.query_one(q, &[]).await?));
    assert_eq!(
        kept.await.unwrap().get::<_, Option<String>>(0),
        h.at("late")
    );
}

#[tokio::test]
async fn a_commit_that_arrives_after_its_refusal_is_kept_and_not_claimed() {
    let h = Hosts::setup("sync_late").await;
    push(&h.album, "work", "b.txt", "one");
    h.sync().drive(&h.store, &h.forge).await;
    hook(&h.outside, "pre-receive", "kill -9 $PPID");
    let late = push(&h.album, "work", "b.txt", "two");
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!(h.refused().await[0].0, "refs/heads/work");
    // For the copy, its own late push and somebody else's of the same commit look alike.
    fs::remove_file(h.outside.join("album.git/hooks/pre-receive")).unwrap();
    let to = h.outside.join("album.git").display().to_string();
    let arrives = format!("{late}:refs/heads/work");
    git(&h.album, &["push", "--quiet", &to, &arrives]);
    h.sync().drive(&h.store, &h.forge).await;
    let q = "SELECT commit, ours FROM goals.forge_sync_refs WHERE name = 'refs/heads/work'";
    let kept = h.store.shared(async |tx| Ok(tx.query_one(q, &[]).await?));
    let kept = kept.await.unwrap();
    assert_eq!((kept.get(0), kept.get(1)), (Some(late.clone()), false));

    h.delete("work");
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!(h.at("work"), Some(late));
    assert_eq!(h.refused().await, []);
}

#[tokio::test]
async fn a_branch_somebody_else_may_have_moved_during_a_push_is_not_deleted_later() {
    let h = Hosts::setup("sync_race").await;
    push(&h.album, "work", "b.txt", "one");
    h.sync().drive(&h.store, &h.forge).await;
    let two = push(&h.album, "work", "b.txt", "two");
    let to = h.outside.join("album.git").display().to_string();
    let beside = format!("{two}:refs/heads/beside");
    git(&h.album, &["push", "--quiet", &to, &beside]);
    // Somebody else moves the branch to the same commit while the copy's push runs, which then gets no answer.
    let moved = format!(
        "grep -q refs/heads/work || exit 0\nenv -u GIT_QUARANTINE_PATH git update-ref refs/heads/work {two}\nkill -9 $PPID"
    );
    hook(&h.outside, "pre-receive", &moved);
    h.sync().drive(&h.store, &h.forge).await;
    assert!(h.copied("work"));
    assert_eq!(h.refused().await, []);

    fs::remove_file(h.outside.join("album.git/hooks/pre-receive")).unwrap();
    h.delete("work");
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!(h.at("work"), Some(two));
}

#[tokio::test]
async fn a_branch_somebody_else_moved_between_the_listing_and_the_push_is_not_deleted_later() {
    // Somebody else moves it part of the way, or to the very commit the copy is about to push.
    for (name, whole) in [("sync_part", false), ("sync_whole", true)] {
        let h = Hosts::setup(name).await;
        for branch in ["gone", "work"] {
            push(&h.album, branch, "b.txt", branch);
        }
        h.sync().drive(&h.store, &h.forge).await;
        let two = push(&h.album, "work", "b.txt", "two");
        let three = push(&h.album, "work", "b.txt", "three");
        let to = h.outside.join("album.git").display().to_string();
        let beside = format!("{three}:refs/heads/beside");
        git(&h.album, &["push", "--quiet", &to, &beside]);
        // The copy pushes its deletions after it listed the outside refs and before it pushes its branches.
        let moved = if whole { &three } else { &two };
        let script = format!(
            "grep -q refs/heads/gone || exit 0\nenv -u GIT_QUARANTINE_PATH git update-ref refs/heads/work {moved}"
        );
        hook(&h.outside, "pre-receive", &script);
        h.delete("gone");
        h.sync().drive(&h.store, &h.forge).await;
        assert_eq!((h.at("gone"), h.at("work")), (None, Some(three.clone())));
        assert_eq!(h.refused().await, []);

        h.delete("work");
        h.sync().drive(&h.store, &h.forge).await;
        assert_eq!(h.at("work"), Some(three), "{name}");
    }
}

#[tokio::test]
async fn a_branch_the_host_takes_too_long_over_holds_back_no_other() {
    let h = Hosts::setup("sync_hang").await;
    h.sync().drive(&h.store, &h.forge).await;
    // Longer than the limit below, and then refused, so that nothing arrives late.
    let hang = "grep -q refs/heads/zbad || exit 0\nsleep 60\nexit 1";
    hook(&h.outside, "pre-receive", hang);
    for branch in ["one", "zbad"] {
        push(&h.album, branch, "b.txt", branch);
    }
    let mut sync = h.sync().with_push_limit(Duration::from_secs(10));
    sync.drive(&h.store, &h.forge).await;
    assert!(h.copied("one"));
    let why = "git push: timed out".to_owned();
    assert_eq!(h.refused().await, [("refs/heads/zbad".to_owned(), why)]);
}

/// Serves the repositories under a folder over git's HTTP protocol. The router's body limit answers 413, as a reverse
/// proxy in front of a git host does.
async fn git_over_http(
    State(root): State<PathBuf>,
    uri: Uri,
    body: Bytes,
) -> impl axum::response::IntoResponse {
    let (dir, asked) = uri.path()[1..].split_once('/').unwrap();
    let listing = uri.query().and_then(|q| q.strip_prefix("service="));
    let service = listing.unwrap_or(asked);
    let mut serve = Command::new("git");
    serve
        .arg(service.strip_prefix("git-").unwrap())
        .arg("--stateless-rpc");
    let mut answer = Vec::new();
    if listing.is_some() {
        serve.arg("--advertise-refs");
        let line = format!("# service={service}\n");
        answer = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
    }
    let mut child = serve
        .arg(root.join(dir))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&body).unwrap();
    answer.extend(child.wait_with_output().unwrap().stdout);
    let kind = if listing.is_some() {
        "advertisement"
    } else {
        "result"
    };
    (
        [(CONTENT_TYPE, format!("application/x-{service}-{kind}"))],
        answer,
    )
}

/// Text that stays over the limit of [`Hosts::sync_over_http`] however well git packs it.
fn big() -> String {
    (0..6000).map(|_| Uuid::new_v4().to_string()).collect()
}

#[tokio::test]
async fn a_branch_over_the_hosts_http_limit_holds_back_no_other() {
    let h = Hosts::setup("sync_http").await;
    let mut sync = h.sync_over_http().await;
    for branch in ["one", "two"] {
        push(&h.album, branch, "b.txt", branch);
    }
    push(&h.album, "zbad", "big.txt", &big());
    sync.drive(&h.store, &h.forge).await;
    for branch in ["main", "one", "two"] {
        assert!(h.copied(branch), "{branch}");
    }
    let why = "git push: failed".to_owned();
    assert_eq!(h.refused().await, [("refs/heads/zbad".to_owned(), why)]);
}

/// git rejects `main` by itself and says so, though the host answers for no ref of the push.
async fn beside_a_moved_main(name: &str, zbad: &str, hang_up: Option<&str>) {
    let h = Hosts::setup(name).await;
    let mut sync = h.sync_over_http().await;
    sync.drive(&h.store, &h.forge).await;
    let theirs = clone_of(&h.root, &h.outside, "album", "theirs");
    git(&theirs, &["reset", "--quiet", "--hard", "origin/main"]);
    let moved = push(&theirs, "main", "o.txt", "outside\n");
    if let Some(script) = hang_up {
        hook(&h.outside, "pre-receive", script);
    }
    push(&h.album, "main", "i.txt", "inside\n");
    for (branch, text) in [("one", "one"), ("two", "two"), ("zbad", zbad)] {
        push(&h.album, branch, "b.txt", text);
    }
    sync.drive(&h.store, &h.forge).await;
    for branch in ["one", "two"] {
        assert!(h.copied(branch), "{branch}");
    }
    assert_eq!((h.at("main"), h.at("zbad")), (Some(moved), None));
    let refused = [
        (
            "refs/heads/main",
            "the outside host holds other commits under this name",
        ),
        ("refs/heads/zbad", "git push: failed"),
    ];
    let refused = refused.map(|(name, why)| (name.to_owned(), why.to_owned()));
    assert_eq!(h.refused().await, refused);
}

#[tokio::test]
async fn a_branch_over_the_http_limit_beside_a_moved_one_holds_back_no_other() {
    beside_a_moved_main("sync_moved_http", &big(), None).await;
}

#[tokio::test]
async fn a_branch_the_host_hangs_up_on_beside_a_moved_one_holds_back_no_other() {
    let hang_up = "grep -q refs/heads/zbad && kill -9 $PPID\nexit 0";
    beside_a_moved_main("sync_moved_hangup", "zbad", Some(hang_up)).await;
}

#[tokio::test]
async fn many_branches_the_host_hangs_up_on_cost_a_bounded_pass_and_later_ones_get_further() {
    let h = Hosts::setup("sync_many").await;
    h.sync().drive(&h.store, &h.forge).await;
    h.push_many("HEAD");
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!(h.pushes(), 12);
    for _ in 0..3 {
        h.sync().drive(&h.store, &h.forge).await;
    }
    assert!(h.copied("a"));
}

#[tokio::test]
async fn many_deletions_the_host_hangs_up_on_get_further_with_each_restart() {
    let h = Hosts::setup("sync_many_gone").await;
    h.copy_many().await;
    h.push_many("");
    h.sync().drive(&h.store, &h.forge).await;
    // The last names go first.
    let refused: Vec<_> = h.refused().await.into_iter().map(|r| r.0).collect();
    assert!(!refused.is_empty());
    let last: Vec<_> = (14 - refused.len()..14)
        .map(|n| format!("refs/heads/bad{n:02}"))
        .collect();
    assert_eq!(refused, last);
    // Each core starts with what the store says was refused, and `a` is the last of the others.
    for _ in 0..3 {
        h.sync().drive(&h.store, &h.forge).await;
    }
    assert_eq!(h.at("a"), None);
}

#[tokio::test]
async fn slow_refusals_that_do_answer_cost_a_bounded_pass_too() {
    let h = Hosts::setup("sync_slow").await;
    let mut sync = h.sync().with_push_limit(Duration::from_secs(2));
    sync.drive(&h.store, &h.forge).await;
    let slow = format!(
        "echo push >> '{}'\nsleep 1\nexit 1",
        h.root.join("pushes").display()
    );
    hook(&h.outside, "pre-receive", &slow);
    // Alone and in every half, these are 31 pushes.
    let specs: Vec<_> = (0..16)
        .map(|n| format!("HEAD:refs/heads/slow{n:02}"))
        .collect();
    let mut args = vec!["push", "--quiet", "origin"];
    args.extend(specs.iter().map(String::as_str));
    git(&h.album, &args);
    sync.drive(&h.store, &h.forge).await;
    // Each takes a second or more, and the pass ends once they took more than 22.
    assert!(h.pushes() <= 23, "{}", h.pushes());
    let refused = h.refused().await.len();
    assert!((1..16).contains(&refused), "{refused}");
}

/// One core meets more changes the host hangs up on than one pass settles.
async fn a_pass_that_gives_up_rests_only_what_was_refused(h: &Hosts, object: &str) {
    let mut sync = h.sync();
    sync.drive(&h.store, &h.forge).await;
    h.push_many(object);
    sync.drive(&h.store, &h.forge).await;
    assert_eq!(h.pushes(), 12);
    let refused = h.refused().await.len();
    assert!((1..14).contains(&refused), "{refused}");
    push(&h.album, "next", "n.txt", "next\n");
    sync.drive(&h.store, &h.forge).await;
    assert!(h.copied("next"));
    // The rest has its turn without a wait, and then everything the host refused rests.
    for _ in 0..4 {
        sync.drive(&h.store, &h.forge).await;
    }
    assert_eq!(h.at("a"), tip(&h.forge_dir, "album", "a"));
    assert_eq!(h.refused().await.len(), 14);
    let settled = h.pushes();
    sync.drive(&h.store, &h.forge).await;
    assert_eq!(h.pushes(), settled);
}

#[tokio::test]
async fn a_new_branch_does_not_wait_for_many_the_host_hangs_up_on() {
    let h = Hosts::setup("sync_left").await;
    a_pass_that_gives_up_rests_only_what_was_refused(&h, "HEAD").await;
}

#[tokio::test]
async fn a_new_branch_does_not_wait_for_many_deletions_the_host_hangs_up_on() {
    let h = Hosts::setup("sync_left_gone").await;
    h.copy_many().await;
    a_pass_that_gives_up_rests_only_what_was_refused(&h, "").await;
}

#[tokio::test]
async fn a_branch_that_vanishes_during_a_pass_is_not_said_to_hold_other_commits() {
    let h = Hosts::setup("sync_vanish").await;
    for branch in ["one", "two"] {
        push(&h.album, branch, "b.txt", branch);
    }
    h.sync().drive(&h.store, &h.forge).await;
    // Both are listed; somebody deletes them while the host refuses the first push.
    let vanish = "for b in one two; do env -u GIT_QUARANTINE_PATH git update-ref -d refs/heads/$b; done\nexit 1";
    hook(&h.outside, "pre-receive", vanish);
    for branch in ["one", "two"] {
        h.delete(branch);
    }
    h.sync().drive(&h.store, &h.forge).await;
    assert_eq!((h.at("one"), h.at("two")), (None, None));
    assert_eq!(h.refused().await, []);
}

#[tokio::test]
async fn a_served_core_copies_only_the_refs_it_was_started_with() {
    let c = Ctx::setup("sync_served").await;
    let outside = c.forge_dir.parent().unwrap().join("outside");
    bare(&outside, "album", "sha1");
    c.push_branch("origin/main", "lina/work", "b.txt", "inside");
    git(&c.work, &["tag", "v1", "origin/main"]);
    git(&c.work, &["push", "--quiet", "origin", "v1"]);
    let magpie = Magpie::start(Vec::new());
    let (from, to) = (forge_url(&c.forge_dir), forge_url(&outside));
    let scope = "refs/heads/*,^refs/heads/lina/*,refs/tags/v*";
    let args = [
        "--forge",
        &from,
        "--forge-sync",
        &to,
        "--forge-sync-repos",
        "album",
        "--forge-sync-refs",
        scope,
    ];
    let home = [("LINA_HOME", c.home.to_str().unwrap())];
    let _core = Core::launch(&c.database, &magpie, &home, &args);
    let main = c.main_tip();
    let copied = [
        format!("refs/heads/main {main}"),
        format!("refs/tags/v1 {main}"),
    ];
    until("the core copied the named refs", async || {
        refs(&outside) == copied
    })
    .await;
}

const USER: &str = "some one";
/// The end of the synthetic password: characters an address has to encode, one that ends a user name and one a shell reads.
const REST: &str = ":%/@'$HOME";

/// What a host that asks for a sign-in saw.
#[derive(Clone)]
struct Guard {
    /// How the password begins, in letters no encoding changes, so one search finds it however it was written. Each test
    /// has its own, because the process list is the whole machine's.
    mark: String,
    /// The arguments of every process of the machine, read while each request waited for its answer.
    processes: Arc<Mutex<Vec<String>>>,
    signed_in: Arc<Mutex<usize>>,
}

impl Guard {
    /// The processes whose arguments held the password. The look is only worth something if git ran during it.
    fn showed(&self) -> Vec<String> {
        let all = self.processes.lock().unwrap();
        assert!(all.iter().any(|line| line.contains("remote-http")));
        all.iter()
            .filter(|l| l.contains(&self.mark))
            .cloned()
            .collect()
    }
}

async fn asks_for_a_sign_in(
    State(guard): State<Guard>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    let listed = Command::new("ps")
        .args(["-A", "-ww", "-o", "args="])
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    guard
        .processes
        .lock()
        .unwrap()
        .extend(listed.lines().map(str::to_owned));
    let pair = base64::prelude::BASE64_STANDARD.encode(format!("{USER}:{}{REST}", guard.mark));
    let given = headers.get(header::AUTHORIZATION);
    if given.is_some_and(|given| *given == format!("Basic {pair}")) {
        *guard.signed_in.lock().unwrap() += 1;
        return next.run(request).await;
    }
    let ask = [(header::WWW_AUTHENTICATE, "Basic realm=\"outside\"")];
    (Answer::UNAUTHORIZED, ask).into_response()
}

/// Serves the repositories under `outside` to who signs in. The answer is `<host>/{repo}.git`, without a scheme.
async fn guarded(outside: &Path) -> (String, Guard) {
    let guard = Guard {
        mark: format!("synthetic{}", Uuid::new_v4().simple()),
        processes: Arc::default(),
        signed_in: Arc::default(),
    };
    let routes = Router::new()
        .fallback(git_over_http)
        .layer(from_fn_with_state(guard.clone(), asks_for_a_sign_in))
        .with_state(outside.to_owned());
    let there = outside.join("album.git");
    git(&there, &["config", "http.receivepack", "true"]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (format!("{host}/{{repo}}.git"), guard)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_in_the_address_is_in_no_argument_of_git() {
    let h = Hosts::setup("sync_sign_in").await;
    let (to, guard) = guarded(&h.outside).await;
    // curl finds every name under `localhost` on this machine. git binds no helper to a name with an underscore.
    let to = to.replace("127.0.0.1", "git_host.localhost");
    let copy = |sign_in: &str| {
        let url = format!("http://{sign_in}@{to}");
        OutsideSync::new(Some(&url), vec!["album".to_owned()], true)
            .unwrap()
            .unwrap()
    };
    let encoded = format!("some%20one:{}%3A%25%2F%40%27%24HOME", guard.mark);
    push(&h.album, "work", "b.txt", "two\n");
    copy(&encoded).drive(&h.store, &h.forge).await;
    assert!(h.copied("main") && h.copied("work"));
    // A deletion asks for the default branch first, which is a listing of its own.
    h.delete("work");
    copy(&encoded).drive(&h.store, &h.forge).await;
    assert_eq!(h.at("work"), None);
    let through = *guard.signed_in.lock().unwrap();
    assert!(through > 0);

    // A sign-in the host refuses copies nothing, and shows as little.
    let next = push(&h.album, "main", "c.txt", "three\n");
    copy(&format!("other:{}", guard.mark))
        .drive(&h.store, &h.forge)
        .await;
    assert_ne!(h.at("main"), Some(next));
    assert_eq!(*guard.signed_in.lock().unwrap(), through);
    assert_eq!(guard.showed(), [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_sends_the_copy_elsewhere_does_not_send_the_sign_in_along() {
    let h = Hosts::setup("sync_sign_in_moved").await;
    let (elsewhere, guard) = guarded(&h.outside).await;
    let elsewhere = elsewhere.split_once('/').unwrap().0.to_owned();
    let moved = Router::new().fallback(async move |uri: Uri| {
        let to = format!("http://{elsewhere}{}", uri.path_and_query().unwrap());
        (Answer::FOUND, [(header::LOCATION, to)])
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, moved).await.unwrap() });
    let url = format!(
        "http://some%20one:{}%3A%25%2F%40%27%24HOME@{host}/{{repo}}.git",
        guard.mark
    );
    let sync = OutsideSync::new(Some(&url), vec!["album".to_owned()], true);
    let mut sync = sync.unwrap().unwrap();
    sync.drive(&h.store, &h.forge).await;
    // It was asked, and got no sign-in.
    assert_eq!(guard.showed(), [""; 0]);
    assert_eq!(*guard.signed_in.lock().unwrap(), 0);
    assert_eq!(h.at("main"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_served_core_takes_the_sign_in_from_its_environment_and_shows_it_nowhere() {
    let c = Ctx::setup("sync_sign_in_served").await;
    let outside = c.forge_dir.parent().unwrap().join("outside");
    bare(&outside, "album", "sha1");
    let (to, guard) = guarded(&outside).await;
    let magpie = Magpie::start(Vec::new());
    let (from, to) = (forge_url(&c.forge_dir), format!("http://{to}"));
    let args = [
        "--forge",
        &from,
        "--forge-sync",
        &to,
        "--forge-sync-repos",
        "album",
    ];
    let home = c.home.to_str().unwrap();
    let launch = |sign_in: &str| {
        let vars = [("LINA_HOME", home), ("LINA_FORGE_SYNC_SIGN_IN", sign_in)];
        Core::launch(&c.database, &magpie, &vars, &args)
    };
    let mut refused = launch(&format!("{USER}:{}", guard.mark));
    refused
        .logged("lina-core: copying album to the outside host: git ls-remote: sign-in refused")
        .await;
    refused.terminate();
    let core = launch(&format!("{USER}:{}{REST}", guard.mark));
    until("the core copied the branch", async || {
        tip(&outside, "album", "main") == Some(c.main_tip())
    })
    .await;
    assert_eq!(guard.showed(), [""; 0]);
    let said = [refused.stderr(), core.stderr()].concat();
    assert!(
        !said.iter().any(|line| line.contains(&guard.mark)),
        "{said:?}"
    );
}
