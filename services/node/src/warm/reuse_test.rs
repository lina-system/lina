//! Real Cargo builds of a small workspace in a generation and in task checkouts laid over it.
use super::*;
use crate::{
    Core,
    folder::{Checkout, Folder},
    owner::Owner,
    protocol::Given,
    test_support::{TempDir, git, git_init, script, write},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
    process::Command,
    time::{Duration, SystemTime},
};

const PAST: i64 = 1_000_000_000_000_000_000;
const SECOND: i64 = 1_000_000_000;

const FILES: &[(&str, &str)] = &[
    (".gitignore", "/target\nmade.txt\n"),
    (
        ".lina/warm.json",
        r#"{"version":1,"commands":[["cargo","build"]]}"#,
    ),
    (
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"alone\", \"app\", \"commit\", \"input\", \"source\", \"whole\"]\n",
    ),
    ("alone/src/lib.rs", ""),
    (
        "app/src/main.rs",
        r#"fn main() { println!("{} {} {} {}", source::VALUE, input::VALUE, whole::VALUE, commit::VALUE); }"#,
    ),
    ("source/src/lib.rs", "pub const VALUE: &str = \"one\";\n"),
    // Names a file and a folder, and generates a source from them.
    (
        "input/build.rs",
        r#"fn main() {
    println!("cargo:rerun-if-changed=value.txt");
    println!("cargo:rerun-if-changed=parts");
    let value = std::fs::read_to_string("value.txt").unwrap();
    let parts = std::fs::read_dir("parts").unwrap().count();
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("made.rs"), format!("pub const VALUE: &str = \"{}{parts}\";", value.trim())).unwrap();
}"#,
    ),
    ("input/value.txt", "v"),
    ("input/parts/a.txt", ""),
    (
        "input/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/made.rs\"));\n",
    ),
    // Names no inputs, so Cargo watches the whole package.
    (
        "whole/build.rs",
        r#"fn main() { println!("cargo:rustc-env=PARTS={}", std::fs::read_dir("parts").unwrap().count()); }"#,
    ),
    ("whole/parts/a.txt", ""),
    ("whole/parts/b.txt", ""),
    (
        "whole/src/lib.rs",
        "pub const VALUE: &str = env!(\"PARTS\");\n",
    ),
    // Names its commit, watching what core/build.rs watches.
    (
        "commit/build.rs",
        r#"use std::{path::Path, process::Command};
fn git(args: &[&str]) -> String {
    let out = Command::new("git").args(args).output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
fn main() {
    let branch = git(&["symbolic-ref", "-q", "HEAD"]);
    for name in ["HEAD", "packed-refs", "refs/tags", &branch] {
        let path = git(&["rev-parse", "--path-format=absolute", "--git-path", name]);
        let found = Path::new(&path).ancestors().find(|p| p.exists()).unwrap();
        println!("cargo:rerun-if-changed={}", found.display());
    }
    println!("cargo:rustc-env=COMMIT={}", git(&["rev-parse", "HEAD"]));
}"#,
    ),
    (
        "commit/src/lib.rs",
        "pub const VALUE: &str = env!(\"COMMIT\");\n",
    ),
];

struct Node {
    temp: TempDir,
    store: Store,
    cfg: slot::ContainerConfig,
    origin: PathBuf,
}

struct Slot {
    node: PathBuf,
    folder: Folder,
    checkout: Checkout,
    cache: PathBuf,
}

/// What Cargo recompiled, by crate, and what the built program printed.
struct Built {
    crates: BTreeSet<String>,
    printed: String,
}

impl Node {
    fn new() -> Self {
        let temp = TempDir::new("reuse");
        let node = temp.path().canonicalize().unwrap();
        // Slots mount their checkout and cache at fixed paths. Moving both there and back keeps every file time.
        let cargo = Path::new(env!("CARGO"));
        script(
            &node,
            "slot",
            &format!(
                r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
mv "$1" lina-work
mv "$2" lina-cache
export CARGO_HOME="$PWD/lina-cache/cargo" CARGO_TARGET_DIR="$PWD/lina-cache/target" RUSTC="${{3:-{rustc}}}"
code=0
(cd lina-work && '{cargo}' build --offline --locked --message-format=json) > built.json 2> built.err || code=$?
lina-cache/target/debug/app > printed || code=$?
mv lina-work "$1"
mv lina-cache "$2"
exit $code
"#,
                cargo = cargo.display(),
                rustc = cargo.with_file_name("rustc").display(),
            ),
        );
        // Reports another compiler version, as a toolchain change would.
        script(
            &node,
            "rustc-next",
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n-vV) '{rustc}' -vV | sed 's/^commit-hash: .*/commit-hash: next/';;\n*) exec '{rustc}' \"$@\";;\nesac\n",
                rustc = cargo.with_file_name("rustc").display(),
            ),
        );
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
    for a do case "$a" in
      lina.run=*) run=${a#*=};;
      o=lowerdir=*) lower=${a#o=lowerdir=}; lower=${lower%%,*}; upper=${a#*upperdir=}; upper=${upper%%,*};;
    esac; done
    echo "$run" > "$a"
    cp -a "$lower/." "$upper/";;
  "volume inspect "*) for a do :; done; cat "$a";;
  "create "*)
    for a do case "$a" in
      type=bind,source=*,target=/lina-work) work=${a#*source=}; echo "${work%,*}" > work;;
      type=bind,source=*,target=/lina-cache) cache=${a#*source=}; echo "${cache%,*}" > cache;;
    esac; done;;
  "start "*) ./slot "$(cat work)" "$(cat cache)";;
esac
"#,
        );
        let cfg = slot::ContainerConfig {
            image: "sha256:image".into(),
            runtime: Some(node.join("docker")),
            memory_mib: 4096,
            cpus: 2.,
        };
        let config = Config {
            root: Some(node.join("warm")),
            cap: Some(1000),
        };
        let mut store = Store::open(&node, config, Config::default(), Some(&cfg), None)
            .unwrap()
            .unwrap();
        store.available = |_| Ok(disk::bytes(1000));
        let origin = node.join("origin");
        git_init(&origin);
        git(&origin, &["checkout", "-qb", "main"]);
        for (path, text) in FILES {
            write(&origin.join(path), text);
        }
        for name in ["alone", "app", "commit", "input", "source", "whole"] {
            let needs = if name == "app" {
                "commit.path = \"../commit\"\ninput.path = \"../input\"\nsource.path = \"../source\"\nwhole.path = \"../whole\"\n"
            } else {
                ""
            };
            write(
                &origin.join(name).join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[dependencies]\n{needs}"
                ),
            );
        }
        let lock = Command::new(cargo)
            .current_dir(&origin)
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap();
        assert!(lock.status.success(), "{lock:?}");
        git(&origin, &["add", "-f", "."]);
        git(&origin, &["commit", "-qm", "one"]);
        git(&origin, &["tag", "v1"]);
        Self {
            temp,
            store,
            cfg,
            origin,
        }
    }

    fn base(&self) -> (&str, &str) {
        (self.origin.to_str().unwrap(), "main")
    }

    /// Builds the generation of origin's tip, cloned from a task's checkout as the node does.
    async fn generation(&self) {
        let (folder, _checkout) = self.checkout().await;
        let (repo, base) = self.base();
        let job = Job {
            source: folder.work.clone(),
            goal: Uuid::new_v4(),
            base: Warm {
                repo: repo.into(),
                base: base.into(),
                commit: git(&self.origin, &["rev-parse", "HEAD"]),
            },
        };
        let core = Core::new("https://example.invalid", "core-token".into()).unwrap();
        let built = self
            .store
            .build(job, self.cfg.clone(), Arc::new(core), Uuid::new_v4())
            .await;
        let said = fs::read_to_string(self.temp.path().join("built.err"));
        built.unwrap_or_else(|err| panic!("{err}: {said:?}"));
    }

    async fn checkout(&self) -> (Folder, Checkout) {
        let task = Uuid::new_v4();
        let given: Given = serde_json::from_value(json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": self.origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(self.temp.path(), task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        (folder, checkout)
    }

    /// Lays the generation under the checkout, and returns the layer's folder.
    async fn date(&self, folder: &Folder, checkout: &Checkout, continued: bool) -> Option<PathBuf> {
        let owner = Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), i64::MAX).unwrap();
        let checkout = (continued, checkout);
        self.store
            .attach(&owner, &self.cfg, self.base(), checkout, folder)
            .await?;
        Some(
            self.store
                .root
                .join(format!("runs/warm-{}/upper", owner.run)),
        )
    }

    async fn attach(&self, (folder, checkout): (Folder, Checkout), continued: bool) -> Slot {
        Slot {
            node: self.temp.path().canonicalize().unwrap(),
            cache: self.date(&folder, &checkout, continued).await.unwrap(),
            folder,
            checkout,
        }
    }

    /// The task's next run, in the folder of its last one.
    async fn next_run(&self, slot: Slot) -> Slot {
        self.attach((slot.folder, slot.checkout), true).await
    }

    /// When the current generation was complete.
    fn published(&self) -> i64 {
        let (repo, base) = self.base();
        let current = self.store.root.join("current").join(identity(repo, base));
        let key = fs::read_to_string(current).unwrap();
        time(&self.store.root.join("gen").join(key).join("ready.json"))
    }

    async fn slot(&self) -> Slot {
        self.attach(self.checkout().await, false).await
    }
}

impl Slot {
    fn write(&self, path: &str, text: &str) {
        write(&self.folder.work.join(path), text);
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.folder.work, args)
    }

    fn build_with(&self, rustc: Option<&str>) -> Built {
        let out = Command::new(self.node.join("slot"))
            .arg(fs::canonicalize(&self.folder.work).unwrap())
            .arg(&self.cache)
            .args(rustc.map(|name| self.node.join(name)))
            .output()
            .unwrap();
        let said = fs::read_to_string(self.node.join("built.err")).unwrap();
        assert!(out.status.success(), "{out:?}\n{said}");
        let crates = fs::read_to_string(self.node.join("built.json"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|m| m["reason"] == "compiler-artifact" && m["fresh"] == false)
            .map(|m| {
                let manifest = Path::new(m["manifest_path"].as_str().unwrap());
                let folder = manifest.parent().unwrap().file_name().unwrap();
                folder.to_str().unwrap().to_owned()
            })
            .collect();
        let printed = fs::read_to_string(self.node.join("printed")).unwrap();
        Built {
            crates,
            printed: printed.trim().to_owned(),
        }
    }

    fn build(&self) -> Built {
        self.build_with(None)
    }

    /// Builds and checks that the program holds `values` and the checkout's own commit.
    fn prints(&self, values: &str) {
        let head = self.git(&["rev-parse", "HEAD"]);
        assert_eq!(self.build().printed, format!("{values} {head}"));
    }
}

fn time(path: &Path) -> i64 {
    let stat = path.symlink_metadata().unwrap();
    stat.mtime() * SECOND + stat.mtime_nsec()
}

fn set_time(path: &Path, nanos: i64) {
    let time = SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos.try_into().unwrap());
    fs::File::open(path).unwrap().set_modified(time).unwrap();
}

/// Checks that the files of each group have one time, later than that of the group before.
fn assert_order(work: &Path, groups: &[&[&str]]) {
    let mut last = i64::MIN;
    for group in groups {
        let next = time(&work.join(group[0]));
        assert!(next > last, "{group:?} is not newer than the group before");
        for name in *group {
            assert_eq!(time(&work.join(name)), next, "{name}");
        }
        last = next;
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

#[tokio::test]
async fn slots_on_the_generations_commit_recompile_only_what_changed() {
    let node = Node::new();
    node.generation().await;
    for _ in 0..2 {
        let slot = node.slot().await;
        slot.git(&["diff-index", "--quiet", "HEAD"]);
        assert_eq!(slot.build().crates, set(&[]));
        slot.prints("one v1 2");
    }
    let edited = node.slot().await;
    edited.write("source/src/lib.rs", "pub const VALUE: &str = \"two\";\n");
    assert_eq!(edited.build().crates, set(&["app", "source"]));
    edited.prints("two v1 2");

    let all = set(&["alone", "app", "commit", "input", "source", "whole"]);
    let toolchain = node.slot().await;
    assert_eq!(toolchain.build_with(Some("rustc-next")).crates, all);
}

/// The generation has no branches of origin. A fresh checkout always has them, so they must not count as a change: a
/// build script that watches `packed-refs` would run again in every task.
#[tokio::test]
async fn a_branch_of_origin_does_not_count_as_a_change() {
    let node = Node::new();
    node.generation().await;
    git(&node.origin, &["branch", "other"]);
    let slot = node.slot().await;
    slot.git(&["rev-parse", "--verify", "refs/remotes/origin/other"]);
    assert_eq!(slot.build().crates, set(&[]));
}

#[tokio::test]
async fn a_checkout_that_waited_for_the_locks_is_dated_like_any_other() {
    let mut node = Node::new();
    node.store.wait = Duration::from_secs(60);
    node.generation().await;
    let (folder, checkout) = node.checkout().await;
    write(
        &folder.work.join("source/src/lib.rs"),
        "pub const VALUE: &str = \"two\";\n",
    );
    let held = disk::Lock::Downloads.hold(&node.store.node, "test holder");
    // Each try takes the gate, records that and then meets the held lock. A second record is a retry.
    let tries = async {
        let record = node.store.node.join("gate.holder");
        for _ in 0..2 {
            fs::remove_file(&record).unwrap();
            while !record.exists() {
                tokio::task::yield_now().await;
            }
        }
        drop(held.unwrap());
    };
    let both = async { tokio::join!(node.attach((folder, checkout), false), tries).0 };
    let slot = tokio::time::timeout(Duration::from_secs(50), both).await;
    let slot = slot.expect("the run never retried");
    assert_eq!(slot.build().crates, set(&["app", "source"]));
    slot.prints("two v1 2");
}

#[tokio::test]
async fn a_generation_rebuilt_over_an_interrupted_delete_is_reused() {
    let node = Node::new();
    node.generation().await;
    let generations = node.store.root.join("gen");
    let left = generations.read_dir().unwrap().next().unwrap().unwrap();
    fs::remove_file(left.path().join("ready.json")).unwrap();
    write(&left.path().join("sources.json"), "{\"entries\":{}}");
    node.generation().await;
    assert_eq!(node.slot().await.build().crates, set(&[]));
}

/// A cold run builds an edited source into a target folder that Cargo did not make, and restores the source. The next
/// run is warm, or cannot be dated if `locked`. Returns what a cold run prints after it.
async fn cold_after_a_restored_source(locked: bool) -> String {
    let node = Node::new();
    node.generation().await;
    let (folder, checkout) = node.checkout().await;
    let cold = || {
        let out = Command::new(env!("CARGO"))
            .current_dir(&folder.work)
            .env_remove("CARGO_TARGET_DIR")
            .args(["run", "--offline", "--locked", "-q"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    fs::create_dir(folder.work.join("target")).unwrap();
    write(
        &folder.work.join("source/src/lib.rs"),
        "pub const VALUE: &str = \"mine\";\n",
    );
    assert!(cold().starts_with("mine v1 2 "));
    git(&folder.work, &["checkout", "-q", "--", "."]);
    let closed = folder.work.join("target/tmp/closed");
    fs::create_dir_all(&closed).unwrap();
    if locked {
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let dated = node.date(&folder, &checkout, true).await;
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(dated.is_none(), locked);
    cold()
}

#[tokio::test]
async fn a_cold_build_in_the_checkout_never_outlives_its_sources() {
    let printed = cold_after_a_restored_source(false).await;
    assert!(printed.starts_with("one v1 2 "), "{printed}");
}

#[tokio::test]
async fn a_checkout_that_cannot_be_dated_builds_right_without_the_layer() {
    let printed = cold_after_a_restored_source(true).await;
    assert!(printed.starts_with("one v1 2 "), "{printed}");
}

/// The node dates only the work folder it opened, never what stands at that name instead.
#[tokio::test]
async fn dating_changes_nothing_where_a_link_in_place_of_the_work_folder_leads() {
    let node = Node::new();
    node.generation().await;
    let (folder, checkout) = node.checkout().await;
    // It holds what the generation was built from, so each of its files would get the past time.
    let other = node.temp.path().join("other");
    fs::rename(&folder.work, &other).unwrap();
    symlink(&other, &folder.work).unwrap();
    let file = other.join("source/src/lib.rs");
    let before = time(&file);
    let dated = node.date(&folder, &checkout, false).await;
    assert_eq!(
        time(&file),
        before,
        "the node dated a file where the link leads"
    );
    assert!(
        dated.is_none(),
        "the run got a layer for a checkout that was not dated"
    );
}

/// Dates a continued folder whose files got these times in an earlier run, in seconds from the generation.
async fn dated(files: &[(&str, &str, i64)]) -> (Node, Folder, Checkout) {
    let node = Node::new();
    write(&node.origin.join("b.in"), "one");
    git(&node.origin, &["add", "b.in"]);
    git(&node.origin, &["commit", "-qm", "input"]);
    node.generation().await;
    let (folder, checkout) = node.checkout().await;
    for (name, text, at) in files {
        write(&folder.work.join(name), text);
        set_time(&folder.work.join(name), node.published() + at * SECOND);
    }
    node.date(&folder, &checkout, true).await.unwrap();
    (node, folder, checkout)
}

#[tokio::test]
async fn a_source_edited_after_its_output_stays_newer() {
    for shift in [-1000, 1000] {
        let files = [("a.out", "one", shift), ("a.in", "two", shift + 1)];
        let (_node, folder, _) = dated(&files).await;
        assert_order(&folder.work, &[&["a.out"], &["a.in"]]);
    }
}

#[tokio::test]
async fn a_source_restored_after_its_output_stays_newer() {
    for shift in [-1000, 1000] {
        let files = [("a.out", "two", shift), ("b.in", "one", shift + 1)];
        let (_node, folder, _) = dated(&files).await;
        assert_order(&folder.work, &[&["a.out"], &["b.in"]]);
    }
}

#[tokio::test]
async fn a_source_from_a_newer_generation_gets_a_time_of_its_own() {
    let node = Node::new();
    write(&node.origin.join("m.py"), "V = \"1.0.1\"");
    git(&node.origin, &["add", "m.py"]);
    git(&node.origin, &["commit", "-qm", "module"]);
    node.generation().await;
    let slot = node.slot().await;
    let module = slot.folder.work.join("m.py");
    assert_eq!(time(&module), PAST);
    write(&node.origin.join("m.py"), "V = \"1.0.2\"");
    git(&node.origin, &["commit", "-qam", "module"]);
    slot.git(&["pull", "-q", "origin", "main"]);
    node.generation().await;
    // An interpreter's cache knows its source by time and size.
    set_time(&module, node.published() - 1000 * SECOND);
    node.next_run(slot).await;
    assert!(time(&module) > node.published());
}

#[tokio::test]
async fn files_keep_their_order_over_several_runs() {
    let files = [
        ("z", "", -30),
        ("y", "", -20),
        ("x1", "", -10),
        ("x2", "", -10),
        ("w", "", 10),
    ];
    let (node, folder, checkout) = dated(&files).await;
    let work = &folder.work;
    let order: &[&[&str]] = &[&["z"], &["y"], &["x1", "x2"], &["w"]];
    assert_order(work, order);
    assert!(time(&work.join("z")) > node.published());
    assert_eq!(time(&work.join("w")), node.published() + 10 * SECOND);

    // Unpacked with its old time, it is older than what the last dating put just after the generation.
    for name in ["new1", "new2"] {
        write(&work.join(name), "");
    }
    set_time(&work.join("new1"), node.published() - 2000 * SECOND);
    set_time(&work.join("new2"), node.published() - 1000 * SECOND);
    let order: &[&[&str]] = &[&["new1"], &["new2"], &["z"], &["y"], &["x1", "x2"], &["w"]];
    node.date(&folder, &checkout, true).await.unwrap();
    assert_order(work, order);

    // A file from before the past time stays older than a source that has it.
    set_time(&work.join("b.in"), PAST);
    set_time(&work.join("new1"), PAST - 1000 * SECOND);
    node.date(&folder, &checkout, true).await.unwrap();
    assert_order(work, &[&["new1"], &["b.in"], &["new2"]]);
}

#[tokio::test]
async fn files_written_close_together_after_the_generation_do_not_move() {
    let (node, folder, checkout) = dated(&[("p", "", 20), ("q", "", 20)]).await;
    let (p, q) = (folder.work.join("p"), folder.work.join("q"));
    let written = node.published() + 20 * SECOND;
    set_time(&q, written + 500);
    node.date(&folder, &checkout, true).await.unwrap();
    assert_eq!(time(&p), written, "p");
    assert_eq!(time(&q), written + 500, "q");
}

#[tokio::test]
async fn a_changed_or_added_link_is_never_taken_for_its_unchanged_target() {
    let node = Node::new();
    let source = node.origin.join("source");
    write(&source.join("v1.txt"), "one");
    write(&source.join("v2.txt"), "two");
    write(
        &source.join("src/lib.rs"),
        "pub const VALUE: &str = include_str!(\"../value.txt\");\n",
    );
    symlink("v1.txt", source.join("value.txt")).unwrap();
    git(&node.origin, &["add", "source"]);
    git(&node.origin, &["commit", "-qm", "link"]);
    node.generation().await;
    let slot = node.slot().await;
    assert_eq!(slot.build().crates, set(&[]));

    symlink("a.txt", node.origin.join("whole/parts/c.txt")).unwrap();
    git(&node.origin, &["add", "whole"]);
    git(&node.origin, &["commit", "-qm", "added"]);
    node.slot().await.prints("one v1 3");

    fs::remove_file(source.join("value.txt")).unwrap();
    symlink("v2.txt", source.join("value.txt")).unwrap();
    git(&node.origin, &["commit", "-qam", "changed"]);
    node.slot().await.prints("two v1 3");
}

#[tokio::test]
async fn a_task_builds_its_own_state_in_every_run() {
    let node = Node::new();
    node.generation().await;
    let slot = node.next_run(node.slot().await).await;
    assert_eq!(slot.build().crates, set(&[]));

    // The next generation is ahead of the task.
    write(&node.origin.join("input/value.txt"), "w");
    git(&node.origin, &["commit", "-qam", "two"]);
    node.generation().await;
    let slot = node.next_run(slot).await;
    slot.prints("one v1 2");

    fs::remove_file(slot.folder.work.join("whole/parts/b.txt")).unwrap();
    let slot = node.next_run(slot).await;
    slot.prints("one v1 1");

    slot.git(&["pull", "-q", "origin", "main"]);
    let slot = node.next_run(slot).await;
    slot.prints("one w1 1");
}

#[tokio::test]
async fn a_new_tag_or_a_clock_set_back_does_not_hide_a_change() {
    let node = Node::new();
    node.generation().await;
    let (folder, checkout) = node.checkout().await;
    git(&folder.work, &["tag", "v2"]);
    let slot = node.attach((folder, checkout), false).await;
    assert_eq!(slot.build().crates, set(&["app", "commit"]));

    let (repo, base) = node.base();
    let key = fs::read_to_string(node.store.root.join("current").join(identity(repo, base)));
    let ready = node
        .store
        .root
        .join("gen")
        .join(key.unwrap())
        .join("ready.json");
    set_time(&ready, node.published() + 3600 * SECOND);
    let (folder, checkout) = node.checkout().await;
    let source = folder.work.join("source/src/lib.rs");
    write(&source, "pub const VALUE: &str = \"two\";\n");
    node.date(&folder, &checkout, false).await.unwrap();
    assert!(time(&source) > node.published());
}

#[tokio::test]
async fn a_changed_input_is_never_taken_for_the_generations() {
    let node = Node::new();
    // This folder and its worker's changes are older than the generation it will run on.
    let older = node.checkout().await;
    let work = older.0.work.clone();
    write(
        &work.join("source/src/lib.rs"),
        "pub const VALUE: &str = \"mine\";\n",
    );
    write(&work.join("input/parts/made.txt"), "");
    write(&node.origin.join("input/value.txt"), "w");
    git(&node.origin, &["commit", "-qam", "two"]);
    node.generation().await;
    node.attach(older, true).await.prints("mine v2 2");

    // These are newer than the generation, which the task's commit is ahead of.
    write(
        &node.origin.join("source/src/lib.rs"),
        "pub const VALUE: &str = \"two\";\n",
    );
    git(&node.origin, &["rm", "-q", "whole/parts/b.txt"]);
    git(&node.origin, &["commit", "-qam", "three"]);
    let slot = node.slot().await;
    slot.prints("two w1 1");

    slot.write("source/src/lib.rs", "pub const VALUE: &str = \"edit\";\n");
    slot.prints("edit w1 1");
    slot.git(&["checkout", "-q", "--", "source/src/lib.rs"]);
    slot.prints("two w1 1");
    slot.git(&["checkout", "-q", "HEAD~1", "--", "source/src/lib.rs"]);
    slot.prints("one w1 1");
    slot.write("input/value.txt", "x");
    slot.prints("one x1 1");
    slot.write("input/parts/made.txt", "");
    slot.prints("one x2 1");
}

#[tokio::test]
async fn a_commit_or_restored_file_rebuilds_on_the_generations_commit() {
    let node = Node::new();
    node.generation().await;
    let slot = node.slot().await;
    // Neither writes a source, so only the refs show it.
    slot.git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    slot.prints("one v1 2");
    slot.write("source/src/lib.rs", "pub const VALUE: &str = \"edit\";\n");
    slot.prints("edit v1 2");
    slot.git(&["checkout", "-q", "--", "."]);
    slot.prints("one v1 2");
}
