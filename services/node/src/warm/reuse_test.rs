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
use std::{collections::BTreeSet, process::Command};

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
        let (_folder, checkout) = self.checkout().await;
        let (repo, base) = self.base();
        let job = Job {
            source: checkout.work.clone(),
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
        let checkout = folder.checkout(&given).await.unwrap().1.unwrap();
        (folder, checkout)
    }

    async fn attach(&self, (folder, checkout): (Folder, Checkout)) -> Slot {
        let owner = Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), i64::MAX).unwrap();
        self.store
            .attach(&owner, &self.cfg, self.base(), &checkout, &folder.log)
            .await
            .unwrap();
        Slot {
            node: self.temp.path().canonicalize().unwrap(),
            cache: self
                .store
                .root
                .join(format!("runs/warm-{}/upper", owner.run)),
            folder,
            checkout,
        }
    }

    async fn slot(&self) -> Slot {
        self.attach(self.checkout().await).await
    }
}

impl Slot {
    fn write(&self, path: &str, text: &str) {
        write(&self.checkout.work.join(path), text);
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

#[tokio::test]
async fn a_cold_build_in_the_checkout_never_outlives_its_sources() {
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
    write(
        &folder.work.join("source/src/lib.rs"),
        "pub const VALUE: &str = \"mine\";\n",
    );
    assert!(cold().starts_with("mine v1 2 "));
    git(&folder.work, &["checkout", "-q", "--", "."]);
    let owner = Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), i64::MAX).unwrap();
    node.store
        .attach(&owner, &node.cfg, node.base(), &checkout, &folder.log)
        .await
        .unwrap();
    assert!(cold().starts_with("one v1 2 "));
}

#[tokio::test]
async fn a_changed_input_is_never_taken_for_the_generations() {
    let node = Node::new();
    // This folder and its worker's changes are older than the generation it will run on.
    let older = node.checkout().await;
    let work = older.1.work.clone();
    write(
        &work.join("source/src/lib.rs"),
        "pub const VALUE: &str = \"mine\";\n",
    );
    write(&work.join("input/parts/made.txt"), "");
    write(&node.origin.join("input/value.txt"), "w");
    git(&node.origin, &["commit", "-qam", "two"]);
    node.generation().await;
    node.attach(older).await.prints("mine v2 2");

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
