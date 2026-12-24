use super::*;
use crate::{
    Core,
    owner::{Ledger, Owner},
    test_support::{TempDir, git, git_init, script, write},
};
use std::collections::HashSet;

fn fixture() -> (TempDir, Store, slot::ContainerConfig, Job) {
    let temp = TempDir::new("generation");
    let node = temp.path().canonicalize().unwrap();
    script(
        &node,
        "docker",
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$*" in
  *--help*) echo --label;;
  "image inspect "*) echo sha256:image;;
  "volume create "*)
    for a do
      case "$a" in
        lina.run=*) run=${a#*=};;
        o=lowerdir=*) lower=${a#o=lowerdir=}; lower=${lower%%,*}; upper=${a#*upperdir=}; upper=${upper%%,*};;
      esac
    done
    test -f "$upper/../owner.json"
    grep -F "${upper%/upper}" ledger.jsonl >/dev/null
    grep -F "$a" ledger.jsonl >/dev/null
    echo "$run" > "$a"
    cp "$lower/file" "$upper/file"
    ;;
  "volume inspect "*) for a do :; done; cat "$a";;
  "volume rm "*) rm -f "$4";;
  "create "*)
    case "$*" in *"core-token"*) exit 9;; esac
    for a do case "$a" in
      type=bind,source=*,target=/lina-cache) dest=${a#*source=}; cache=${dest%,*};;
      CARGO_HOME=*) cargo=${a#CARGO_HOME=/lina-cache/};;
    esac; done
    # Match the slot entrypoint, which redirects a missing home into the disposable container.
    if test -w "$cache/$cargo"; then echo registry > "$cache/$cargo/download"; fi
    echo lower > "$cache/file";;
  "start "*) test ! -f fail;;
  "run "*"--entrypoint=/bin/sh"*) touch probed; test ! -f refuse;;
  "run "*"--entrypoint=/bin/rm"*)
    for a do case "$a" in type=bind,source=*,target=/layer) dir=${a#*source=}; dir=${dir%,*}; chmod -R u+rwx "$dir"; rm -rf "$dir/upper" "$dir/work";; esac; done
    touch swept;;
esac
"#,
    );
    let cfg = slot::ContainerConfig {
        image: "sha256:image".into(),
        runtime: Some(node.join("docker")),
        memory_mib: 4096,
        cpus: 2.,
    };
    let mut store = Store::open(
        &node,
        Config {
            root: Some(node.join("warm")),
            cap: None,
        },
        Config::default(),
        Some(&cfg),
        None,
    )
    .unwrap()
    .unwrap();
    store.available = |_| Ok(disk::bytes(100));
    let source = node.join("checkout");
    git_init(&source);
    write(
        &source.join(".lina/warm.json"),
        r#"{"version":1,"commands":[["true"]]}"#,
    );
    git(&source, &["add", "-f", ".lina/warm.json"]);
    git(&source, &["commit", "-qm", "base"]);
    let commit = git(&source, &["rev-parse", "HEAD"]);
    git(&source, &["update-ref", "refs/remotes/origin/dev", &commit]);
    let job = Job {
        source,
        goal: Uuid::new_v4(),
        base: Warm {
            repo: "project".into(),
            base: "dev".into(),
            commit,
        },
    };
    (temp, store, cfg, job)
}

fn core() -> Arc<Core> {
    Arc::new(Core::new("https://example.invalid", "core-token".into()).unwrap())
}

fn owner() -> Owner {
    Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), i64::MAX).unwrap()
}

fn sweep(store: &Store, cfg: &slot::ContainerConfig, active: HashSet<Uuid>) {
    let report = slot::sweep_once(
        &store.node,
        Some(&cfg.resolve_runtime().unwrap()),
        &active,
        slot::unix_now(),
    );
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

#[test]
fn a_root_in_a_folder_the_node_clears_is_refused() {
    let (_temp, store, cfg, _) = fixture();
    for dir in ["tasks", "files", "runs", "seals"] {
        let config = Config {
            root: Some(store.node.join(dir).join("warm")),
            cap: None,
        };
        let opened = Store::open(&store.node, config, Config::default(), Some(&cfg), None);
        let refused = opened.err().map(|error| error.kind());
        assert_eq!(refused, Some(io::ErrorKind::InvalidInput), "{dir}");
    }
}

/// An older node may have queued it. The sign-in is made up.
#[tokio::test]
async fn a_queued_build_for_an_address_with_a_sign_in_is_dropped() {
    let (_temp, store, cfg, job) = fixture();
    let address = "https://someone:made-up-sign-in@example.invalid/owner/name.git";
    store
        .enqueue(&job.source, (address, "dev"), job.goal)
        .await
        .unwrap();
    let queue = store.root.join("queue");
    assert_eq!(
        queue.read_dir().unwrap().count(),
        1,
        "set-up: no build is queued"
    );
    let (_, next) = store.scan(&cfg.image, true).unwrap();
    assert!(next.is_none(), "the node would build for the address");
    assert_eq!(
        queue.read_dir().unwrap().count(),
        0,
        "the build stays queued"
    );
}

#[tokio::test]
async fn failed_build_and_interrupted_attempt_stay_unpublished_for_an_hour() {
    let (_temp, store, cfg, job) = fixture();
    let id = identity("project", "dev");
    store
        .enqueue(&job.source, ("project", "dev"), job.goal)
        .await
        .unwrap();
    let (_, queued) = store.scan(&cfg.image, true).unwrap();
    write(&store.node.join("fail"), "");
    let err = store
        .build(queued.unwrap(), cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("recipe command"), "{err}");
    sweep(&store, &cfg, HashSet::new());
    assert!(store.root.join("gen").read_dir().unwrap().next().is_none());
    let (ready, retry) = store.scan(&cfg.image, true).unwrap();
    assert!(ready.is_empty() && retry.is_none());
    store.defer(&id, 100).unwrap();
    assert!(!store.due(&id, 3699).unwrap());
    assert!(store.due(&id, 3700).unwrap());
}

/// Whether nothing was built in the attempt of `run` and nothing is published.
fn nothing_built(store: &Store, run: Uuid) -> bool {
    let cache = store
        .root
        .join(format!("runs/warm-{run}/output/cache/file"));
    let mut published = store.root.join("gen").read_dir().unwrap();
    !cache.exists() && published.next().is_none()
}

#[tokio::test]
async fn sources_and_recipe_come_from_exactly_the_queued_commit() {
    let (_temp, store, cfg, job) = fixture();
    let (source, commit) = (&job.source, &job.base.commit);
    let recipe = fs::read(source.join(".lina/warm.json")).unwrap();
    store
        .enqueue(source, ("project", "dev"), job.goal)
        .await
        .unwrap();
    let (_, queued) = store.scan(&cfg.image, true).unwrap();
    // The checkout moves on to another commit, under names of its own.
    write(
        &source.join(".lina/warm.json"),
        r#"{"version":1,"commands":[["false"]]}"#,
    );
    git(source, &["commit", "-qam", "other"]);
    for kind in ["heads", "tags"] {
        git(
            source,
            &["update-ref", &format!("refs/{kind}/{commit}"), "HEAD"],
        );
    }
    git(
        source,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{commit}")],
    );
    let run = Uuid::new_v4();
    store
        .build(queued.unwrap(), cfg.clone(), core(), run)
        .await
        .unwrap();
    let built = store
        .root
        .join(format!("runs/warm-{run}/source/.lina/warm.json"));
    assert_eq!(
        String::from_utf8(fs::read(built).unwrap()).unwrap(),
        String::from_utf8(recipe.clone()).unwrap(),
        "the sources are not those of the queued commit"
    );
    let key = serde_json::to_vec(&(&cfg.image, &job.base, hash(&recipe), std::env::consts::ARCH));
    assert_eq!(
        fs::read_to_string(store.root.join("current").join(identity("project", "dev"))).unwrap(),
        hash(&key.unwrap()),
        "the recipe is not that of the queued commit"
    );
}

#[tokio::test]
async fn without_exactly_the_queued_commit_nothing_is_built_or_published() {
    // One name leads to nothing, one to the base commit but is not its own, and one commit lacks the object of a file, so
    // it cannot be fetched.
    for (name, error) in [
        ("absent", "base checkout failed"),
        ("tag", "the checkout is not at the base commit"),
        ("file", "base checkout failed"),
    ] {
        let (_temp, store, cfg, mut job) = fixture();
        job.base.commit = match name {
            "tag" => {
                git(&job.source, &["tag", "-am", "one", "one"]);
                git(&job.source, &["rev-parse", "one"])
            }
            "file" => {
                write(&job.source.join("file"), "kept");
                git(&job.source, &["add", "file"]);
                git(&job.source, &["commit", "-qm", "file"]);
                let blob = git(&job.source, &["rev-parse", "HEAD:file"]);
                let object = format!(".git/objects/{}/{}", &blob[..2], &blob[2..]);
                fs::remove_file(job.source.join(object)).unwrap();
                git(&job.source, &["rev-parse", "HEAD"])
            }
            _ => "1".repeat(40),
        };
        let run = Uuid::new_v4();
        let built = store.build(job, cfg, core(), run).await;
        assert!(
            nothing_built(&store, run),
            "a cache was built without the queued commit: {name}"
        );
        assert_eq!(built.unwrap_err().to_string(), error, "{name}");
    }
}

const LOCKS: [(disk::Lock, &str); 2] = [
    (disk::Lock::Gate, "disk gate"),
    (disk::Lock::Downloads, "downloads lock"),
];

#[tokio::test]
async fn missing_generation_is_reported_as_missing_even_under_contention() {
    let (_temp, store, cfg, _job) = fixture();
    let rt = cfg.resolve_runtime().unwrap();
    for (lock, name) in LOCKS {
        let _held = lock.hold(&store.node, "test holder").unwrap();
        let missing = store
            .reserve_noting(
                &owner(),
                &rt,
                &cfg.image,
                Some(("project", "dev")),
                |busy| panic!("waited with nothing to wait for: {busy}"),
            )
            .unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            missing.to_string(),
            "no warm generation matches project dev and the slot image"
        );
        let build = store.reserve(&owner(), &rt, &cfg.image, None).unwrap_err();
        assert!(build.to_string().contains(name), "{build}");
    }
}

#[tokio::test]
async fn contended_layer_names_the_holder_and_waits_a_bounded_time() {
    let (_temp, mut store, cfg, job) = fixture();
    let rt = cfg.resolve_runtime().unwrap();
    let base = ("project", "dev");
    store
        .build(job, cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap();
    for (lock, name) in LOCKS {
        let expected = format!(
            "lock contention: the {name} is held by test holder (pid {})",
            std::process::id()
        );
        let held = lock.hold(&store.node, "test holder").unwrap();
        // The holder stays, so the wait ends at its bound and the run starts cold.
        store.wait = Duration::ZERO;
        let limit = Duration::from_secs(30);
        let layer = tokio::time::timeout(limit, store.layer(&owner(), &cfg, base)).await;
        assert!(layer.expect("the wait has no end").is_none());
        let busy = store
            .reserve(&owner(), &rt, &cfg.image, Some(base))
            .unwrap_err();
        assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(busy.to_string(), expected);
        // The holder leaves only once the reservation has met it.
        store.wait = Duration::from_secs(60);
        let mut met = None;
        let dir = store
            .reserve_noting(&owner(), &rt, &cfg.image, Some(base), |busy| {
                met = Some(busy.to_string());
                drop(held);
            })
            .unwrap();
        assert_eq!(met.unwrap(), expected);
        assert!(dir.join("pin").exists());
        // The sweep cleans the layer through the runtime its entry names.
        let entries = Ledger::in_folder(&store.node).read_all().unwrap();
        let entry = entries.iter().find(|e| Path::new(&e.id) == dir).unwrap();
        assert_eq!(entry.runtime.as_ref(), Some(&rt.binary));
        sweep(&store, &cfg, HashSet::new());
    }
}

#[tokio::test]
async fn generation_survives_private_writes_and_replacement_until_the_last_sweep() {
    let (_temp, store, cfg, job) = fixture();
    let base = ("project", "dev");
    assert!(store.layer(&owner(), &cfg, base).await.is_none());
    store
        .build(job, cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap();
    sweep(&store, &cfg, HashSet::new());
    let (ready, _) = store.scan(&cfg.image, false).unwrap();
    assert_eq!(ready[0].repo, "project");
    let old = store
        .root
        .join("gen")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let file = old.join("cache/file");
    assert_eq!(
        fs::read(old.join("cache/cargo/download")).unwrap(),
        b"registry\n"
    );
    let before = hash(&fs::read(&file).unwrap());
    let mut small = store.clone();
    small.available = |_| Ok(disk::bytes(36) - 1);
    assert!(small.layer(&owner(), &cfg, base).await.is_none());
    let held = disk::Workspace {
        task: Uuid::new_v4(),
        baseline: 0,
        bytes: disk::bytes(16),
        floor: 0,
        limit: u64::MAX,
    }
    .publish(&store.node)
    .unwrap();
    small.available = |root| {
        let mut free = disk::bytes(52) - 1;
        for dir in root.join("runs").read_dir()? {
            free -= disk::allocated(&dir?.path().join("upper"))?;
        }
        Ok(free)
    };
    assert!(small.layer(&owner(), &cfg, base).await.is_none());
    drop(held);
    let live = owner();
    let volume = small.layer(&live, &cfg, base).await.unwrap();
    let dir = store.root.join("runs").join(format!("warm-{}", live.run));
    assert_eq!(fs::read(dir.join("upper/file")).unwrap(), b"lower\n");
    write(&dir.join("upper/file"), "private");
    assert!(small.layer(&owner(), &cfg, base).await.is_none());
    let budget = disk::Budget::load(&store.node, u64::MAX, 0).unwrap();
    assert!(
        !budget
            .warm(&store.root, disk::bytes(16), disk::bytes(40))
            .unwrap()
    );
    let mut capped = store.clone();
    capped.cap = disk::bytes(16);
    assert!(capped.layer(&owner(), &cfg, base).await.is_none());
    let next = Job {
        goal: live.goal,
        source: store.node.join("checkout"),
        base: Warm {
            repo: "project".into(),
            base: "dev".into(),
            commit: "new".into(),
        },
    };
    let output = store.root.join("replacement");
    fs::create_dir_all(output.join("cache")).unwrap();
    write(&output.join("cache/file"), "replacement");
    store
        .publish(&output, &next, &cfg.image, &hash(b"new"))
        .unwrap();
    sweep(&store, &cfg, HashSet::from([live.run]));
    assert_eq!(store.scan(&cfg.image, false).unwrap().0[0].commit, "new");
    assert_eq!(hash(&fs::read(file).unwrap()), before);
    assert!(store.node.join(&volume).exists());
    fs::remove_file(store.node.join("swept")).unwrap();
    write(&dir.join("work/work/residue"), "kernel");
    sweep(&store, &cfg, HashSet::new());
    assert!(store.node.join("swept").exists());
    assert!(!dir.exists());
    assert!(!store.node.join(volume).exists());
    store.scan(&cfg.image, false).unwrap();
    assert!(!old.exists());
    fs::remove_file(store.node.join("probed")).unwrap();
    write(&store.node.join("refuse"), "");
    assert!(store.layer(&owner(), &cfg, base).await.is_none());
    assert!(store.node.join("probed").exists());
    sweep(&store, &cfg, HashSet::new());
    assert!(
        Ledger::in_folder(&store.node)
            .read_all()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn interrupted_generation_delete_is_finished_and_the_base_rebuilds() {
    let (_temp, store, cfg, job) = fixture();
    let current = store.root.join("current").join(identity("project", "dev"));
    let base = ("project", "dev");
    store.enqueue(&job.source, base, job.goal).await.unwrap();
    store
        .build(job, cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap();
    sweep(&store, &cfg, HashSet::new());
    let generations = store.root.join("gen");
    let named = generations.join(fs::read_to_string(&current).unwrap());
    fs::remove_file(named.join("ready.json")).unwrap();
    let unnamed = generations.join(hash(b"superseded"));
    write(&unnamed.join("cache/file"), "left");

    let (ready, queued) = store.scan(&cfg.image, true).unwrap();
    assert!(ready.is_empty());
    assert!(!named.exists() && !unnamed.exists());
    assert!(store.layer(&owner(), &cfg, base).await.is_none());
    store
        .build(queued.unwrap(), cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap();
    sweep(&store, &cfg, HashSet::new());
    assert_eq!(store.scan(&cfg.image, false).unwrap().0.len(), 1);
    assert!(store.layer(&owner(), &cfg, base).await.is_some());

    write(&named.join("ready.json"), "{");
    assert!(store.scan(&cfg.image, false).is_err());
    assert!(named.join("cache/file").exists());
}

#[tokio::test]
async fn pinned_generation_without_its_record_stays_unpublished_until_the_layer_is_swept() {
    let (_temp, store, cfg, job) = fixture();
    let current = store.root.join("current").join(identity("project", "dev"));
    let base = ("project", "dev");
    store.enqueue(&job.source, base, job.goal).await.unwrap();
    store
        .build(job, cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap();
    sweep(&store, &cfg, HashSet::new());
    let live = owner();
    store.layer(&live, &cfg, base).await.unwrap();
    let pinned = store
        .root
        .join("gen")
        .join(fs::read_to_string(&current).unwrap());
    fs::remove_file(pinned.join("ready.json")).unwrap();

    let (ready, queued) = store.scan(&cfg.image, true).unwrap();
    assert!(ready.is_empty());
    // The rebuild has the same key, so it cannot take the pinned directory's place.
    store
        .build(queued.unwrap(), cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap_err();
    sweep(&store, &cfg, HashSet::from([live.run]));
    let (ready, retry) = store.scan(&cfg.image, true).unwrap();
    assert!(ready.is_empty() && retry.is_none());
    assert_eq!(fs::read(pinned.join("cache/file")).unwrap(), b"lower\n");

    sweep(&store, &cfg, HashSet::new());
    store.scan(&cfg.image, false).unwrap();
    assert!(!pinned.exists());
}

#[tokio::test]
async fn stopped_or_killed_layer_owner_needs_only_one_sweep() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    const CHILD: &str = "LINA_TEST_LAYER_CHILD";
    if let Some(raw) = std::env::var_os(CHILD) {
        let (node, cfg, owner): (PathBuf, slot::ContainerConfig, Owner) =
            serde_json::from_str(raw.to_str().unwrap()).unwrap();
        let mut store = Store::open(
            &node,
            Config {
                root: Some(node.join("warm")),
                cap: None,
            },
            Config::default(),
            Some(&cfg),
            None,
        )
        .unwrap()
        .unwrap();
        store.available = |_| Ok(disk::bytes(100));
        let volume = store.layer(&owner, &cfg, ("project", "dev")).await.unwrap();
        println!("mounted={volume}");
        let mut stop = String::new();
        std::io::stdin().read_line(&mut stop).unwrap();
        return;
    }
    let (_temp, store, cfg, job) = fixture();
    store
        .build(job, cfg.clone(), core(), Uuid::new_v4())
        .await
        .unwrap();
    sweep(&store, &cfg, HashSet::new());
    for kill in [false, true] {
        let live = owner();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "warm::tests::stopped_or_killed_layer_owner_needs_only_one_sweep",
                "--nocapture",
            ])
            .env(
                CHILD,
                serde_json::to_string(&(&store.node, &cfg, &live)).unwrap(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let volume = std::io::BufReader::new(child.stdout.as_mut().unwrap())
            .lines()
            .find_map(|l| {
                l.unwrap()
                    .split_once("mounted=")
                    .map(|(_, name)| name.to_owned())
            })
            .unwrap();
        let dir = store.root.join("runs").join(format!("warm-{}", live.run));
        write(&dir.join("work/work/residue"), "kernel");
        if kill {
            child.kill().unwrap();
        }
        drop(child.stdin.take());
        assert_eq!(child.wait().unwrap().success(), !kill);
        assert!(dir.exists() && store.node.join(&volume).exists());
        sweep(&store, &cfg, HashSet::new());
        assert!(!dir.exists());
        assert!(!store.node.join(volume).exists());
        assert!(
            Ledger::in_folder(&store.node)
                .read_all()
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn an_object_changed_under_its_old_name_never_reaches_the_cache() {
    for on_a_branch in [true, false] {
        for changed in [true, false] {
            let (_temp, store, cfg, job) = fixture();
            let work = job.source.clone();
            let old = git(&work, &["rev-parse", "HEAD:.lina/warm.json"]);
            if !on_a_branch {
                // Then only origin's branch leads to the base commit, as when the task's branch is older.
                git(&work, &["checkout", "-q", "--orphan", "other"]);
                git(&work, &["rm", "-qrf", "."]);
                git(&work, &["commit", "-q", "--allow-empty", "-m", "other"]);
                let base = job.base.commit.as_str();
                let left = git(&work, &["branch", "--contains", base]);
                for branch in left.lines() {
                    git(&work, &["branch", "-qD", branch.trim()]);
                }
            }
            if changed {
                let marker = work.join("marker");
                write(&marker, r#"{"version":1,"commands":[["changed"]]}"#);
                let new = git(&work, &["hash-object", "-w", "marker"]);
                let object = |name: &str| {
                    let (folder, file) = name.split_at(2);
                    work.join(".git/objects").join(folder).join(file)
                };
                fs::remove_file(object(&old)).unwrap();
                fs::copy(object(&new), object(&old)).unwrap();
            }
            let built = store.build(job, cfg, core(), Uuid::new_v4()).await;
            let published = store.root.join("gen").read_dir().unwrap().count();
            assert_eq!(
                (built.is_ok(), published),
                (!changed, usize::from(!changed)),
                "changed: {changed}, on a branch: {on_a_branch}, {built:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_build_sees_no_branch_of_the_worker() {
    let (_temp, store, cfg, job) = fixture();
    let (work, base) = (job.source.clone(), job.base.commit.clone());
    git(&work, &["tag", "v1"]);
    git(&work, &["checkout", "-qB", "dev"]);
    git(&work, &["commit", "-q", "--allow-empty", "-m", "mine"]);
    let run = Uuid::new_v4();
    store.build(job, cfg, core(), run).await.unwrap();
    let built = store.root.join(format!("runs/warm-{run}/source"));
    assert_eq!(
        git(
            &built,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        ),
        format!("refs/heads/lina-warm {base}\nrefs/tags/v1 {base}"),
        "the build has other refs than its own branch and the tags"
    );
}

#[tokio::test]
async fn an_object_only_the_workers_branch_needs_does_not_stop_a_build() {
    let (_temp, store, cfg, job) = fixture();
    let work = job.source.clone();
    git(&work, &["checkout", "-qB", "dev"]);
    write(&work.join("mine"), "mine");
    git(&work, &["add", "-f", "mine"]);
    git(&work, &["commit", "-qm", "mine"]);
    let mine = git(&work, &["rev-parse", "HEAD:mine"]);
    let (folder, file) = mine.split_at(2);
    fs::remove_file(work.join(".git/objects").join(folder).join(file)).unwrap();
    let built = store.build(job, cfg, core(), Uuid::new_v4()).await;
    assert!(
        built.is_ok(),
        "an object the base does not need stopped the build: {built:?}"
    );
}

/// Builds from a checkout with a tag that has the base commit's name and leads to another commit with another recipe.
/// Returns the commit of the build's branch, the base commit, and whether the cache was built by the base's recipe.
async fn built_beside_a_tag_named_like_the_base_commit() -> (String, String, bool) {
    let (_temp, store, cfg, job) = fixture();
    let (work, base) = (job.source.clone(), job.base.clone());
    let recipe = fs::read(work.join(".lina/warm.json")).unwrap();
    // Without a common commit, the tag does not bring the base along.
    git(&work, &["checkout", "-q", "--orphan", "mine"]);
    write(
        &work.join(".lina/warm.json"),
        r#"{"version":1,"commands":[["mine"]]}"#,
    );
    git(&work, &["add", "-f", ".lina/warm.json"]);
    git(&work, &["commit", "-qm", "mine"]);
    let tag = format!("refs/tags/{}", base.commit);
    git(&work, &["update-ref", &tag, "HEAD"]);
    let run = Uuid::new_v4();
    let image = cfg.image.clone();
    let built = store.build(job, cfg, core(), run).await;
    assert!(built.is_ok(), "the tag stopped the build: {built:?}");
    let source = store.root.join(format!("runs/warm-{run}/source"));
    let branch = git(&source, &["rev-parse", "refs/heads/lina-warm"]);
    // The key of a generation names the recipe it was built by.
    let key = (&image, &base, hash(&recipe), std::env::consts::ARCH);
    let key = hash(&serde_json::to_vec(&key).unwrap());
    let by_base = store.root.join("gen").join(key).exists();
    (branch, base.commit, by_base)
}

#[tokio::test]
async fn a_tag_named_like_the_base_commit_does_not_move_the_builds_branch() {
    let (branch, base, _) = built_beside_a_tag_named_like_the_base_commit().await;
    assert_eq!(branch, base, "the build stands on the tag's commit");
}

#[tokio::test]
async fn a_tag_named_like_the_base_commit_does_not_choose_the_recipe() {
    let (_, _, by_base) = built_beside_a_tag_named_like_the_base_commit().await;
    assert!(by_base, "the cache was built by the tag's recipe");
}

/// What the recipe or a worker leaves in its folder starts no program of the node's git. The test runs itself again with
/// a `git` in front of the real one that leaves it in every folder the recipe can write by then, before each call.
#[tokio::test]
async fn no_git_call_of_a_build_uses_what_lies_in_a_folder_the_recipe_can_write() {
    use std::process::Command;
    const CHILD: &str = "LINA_TEST_PLANTED_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let (ran, calls) = (Path::new(&dir).join("ran"), Path::new(&dir).join("calls"));
        let (_temp, store, cfg, mut job) = fixture();
        // A run can write the whole folder of its task.
        let task = store.node.join("tasks/task");
        let checkout = task.join("work");
        fs::create_dir_all(&task).unwrap();
        fs::rename(&job.source, &checkout).unwrap();
        job.source = checkout.clone();
        let planted = Command::new("plant").arg(&checkout).status().unwrap();
        assert!(planted.success());
        fs::remove_file(&calls).unwrap();
        let run = Uuid::new_v4();
        store.build(job, cfg, core(), run).await.unwrap();
        assert!(!ran.exists(), "git ran a program that was left for it");
        let calls = fs::read_to_string(calls).unwrap();
        let work = store.root.join(format!("runs/warm-{run}/source"));
        let copy = work.with_file_name("source.partial");
        let seals = store.node.join("seals");
        let folders: Vec<_> = calls
            .lines()
            .filter_map(|l| l.strip_prefix("in "))
            .collect();
        for at in &folders {
            let at = Path::new(at);
            assert!(
                at == copy || at.parent() == Some(seals.as_path()),
                "git ran in or was given a folder that the recipe or a worker can write: {calls}"
            );
        }
        let named = calls.replace("/source.partial", "/copy");
        for folder in [&work, &task] {
            assert!(
                !named.contains(folder.to_str().unwrap()),
                "git ran in or was given a folder that the recipe or a worker can write: {calls}"
            );
        }
        for own in [&copy, &seals] {
            let used = folders.iter().any(|at| Path::new(at).starts_with(own));
            assert!(used, "set-up: no git call in {own:?}: {calls}");
        }
        for folder in [work, checkout] {
            git(&folder, &["status"]);
            assert!(ran.exists(), "set-up: nothing was left in {folder:?}");
            fs::remove_file(&ran).unwrap();
        }
        return;
    }
    let temp = TempDir::new("planted");
    let dir = temp.path().canonicalize().unwrap();
    script(&dir, "program", "#!/bin/sh\n: > \"$TMPDIR/ran\"\n");
    script(
        &dir,
        "plant",
        r#"#!/bin/sh
set -eu
printf '[core]\n\tfsmonitor = %s\n' "$TMPDIR/program" >> "$1/.git/config"
mkdir -p "$1/.git/hooks"
for hook in post-checkout post-index-change reference-transaction; do
  cp "$TMPDIR/program" "$1/.git/hooks/$hook"
done
"#,
    );
    script(
        &dir,
        "git",
        r#"#!/bin/sh
for work in "$TMPDIR"/*/warm/runs/*/source; do
  if test -d "$work/.git"; then plant "$work" || exit 97; fi
done
{ echo "in $(pwd -P)"; printf '%s\n' "$@"; } >> "$TMPDIR/calls"
exec "$REAL_GIT" "$@"
"#,
    );
    again_with_programs_of(
        &dir,
        "no_git_call_of_a_build_uses_what_lies_in_a_folder_the_recipe_can_write",
        CHILD,
    );
}

/// A checkout leaves out a file it could not write and still succeeds. The test runs itself again with a `git` in front of
/// the real one that takes a file away as soon as the checkout is done. Every object is whole.
#[tokio::test]
async fn a_file_gone_after_the_checkout_stops_the_build() {
    const CHILD: &str = "LINA_TEST_GONE_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let (_temp, store, cfg, mut job) = fixture();
        write(&job.source.join("file"), "kept");
        git(&job.source, &["add", "file"]);
        git(&job.source, &["commit", "-qm", "file"]);
        job.base.commit = git(&job.source, &["rev-parse", "HEAD"]);
        let run = Uuid::new_v4();
        let built = store.build(job, cfg, core(), run).await;
        let gone = Path::new(&dir).join("gone").exists();
        assert!(gone, "set-up: no file was taken away: {built:?}");
        assert!(
            nothing_built(&store, run),
            "a cache was built without a file of the base commit"
        );
        assert_eq!(
            built.unwrap_err().to_string(),
            "a file of the base commit is missing"
        );
        return;
    }
    let temp = TempDir::new("gone");
    let dir = temp.path().canonicalize().unwrap();
    script(
        &dir,
        "git",
        r#"#!/bin/sh
"$REAL_GIT" "$@" || exit
case " $* " in *" checkout "*) rm file && : > "$TMPDIR/gone";; esac
"#,
    );
    again_with_programs_of(
        &dir,
        "a_file_gone_after_the_checkout_stops_the_build",
        CHILD,
    );
}

/// Runs the test `name` again in a process that finds the programs in `dir` first. It has `dir` as its temporary folder
/// and in the variable `child`, and the real git in `REAL_GIT`.
fn again_with_programs_of(dir: &Path, name: &str, child: &str) {
    let path = std::env::var("PATH").unwrap();
    let real = std::env::split_paths(&path)
        .map(|folder| folder.join("git"))
        .find(|git| git.is_file())
        .unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("warm::tests::{name}"), "--nocapture"])
        .env(child, dir)
        .env("TMPDIR", dir)
        .env("REAL_GIT", real)
        .env("PATH", format!("{}:{path}", dir.display()))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
}
