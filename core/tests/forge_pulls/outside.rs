//! The copy of a repository's branches and tags to an outside host (lina#1139).

use super::*;
use lina_core::forge::sync::Scope;
use std::os::unix::fs::PermissionsExt as _;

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

    fn delete(&self, branch: &str) {
        let gone = format!(":refs/heads/{branch}");
        git(&self.album, &["push", "--quiet", "origin", &gone]);
    }

    fn at(&self, branch: &str) -> Option<String> {
        tip(&self.outside, "album", branch)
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
