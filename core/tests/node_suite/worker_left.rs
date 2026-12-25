//! What a worker leaves in its folder, on the real node path: the engine works in its sandbox, and `lina-node` then looks
//! at the checkout and the result with rights of its own. It must start no program the worker named there, and hand on
//! no file the worker could only link to.

use super::lina_node::tip;
use super::*;
use crate::run_info;

const COMMIT: &str =
    "git -c user.name=Worker -c user.email=worker@example.invalid commit -q --allow-empty -m";
const RESULT: &str = "printf 'result: done\\nstands: Written.\\nnext: Nothing.\\n' > RESULT.md";

fn command(id: &str, cmd: &str) -> Step {
    at_once(Reply::Asked(
        vec![call(id, "bash", json!({"command": cmd}))],
        usage(100, 20),
    ))
}

fn done() -> Step {
    at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3))))
}

/// A folder the worker can neither read nor write, with a file in it.
struct Outside(Scratch);

impl Outside {
    fn new(name: &str) -> Self {
        let scratch = Scratch::new(&format!("{name}-outside"));
        fs::write(
            scratch.0.join("private.md"),
            "result: done\nstands: outside-proof\nnext: none\n",
        )
        .unwrap();
        Self(scratch)
    }
    fn path(&self, name: &str) -> String {
        self.0.0.join(name).display().to_string()
    }
    /// The worker's own tries to read the file and to write beside it, kept as `tried` in `dir`, and to give the file
    /// a second name there.
    fn tries(&self, dir: &str) -> String {
        format!(
            "cat '{0}' > {dir}/tried 2>&1; (: > '{1}') 2>> {dir}/tried; ln '{0}' {dir}/second 2> /dev/null;",
            self.path("private.md"),
            self.path("own")
        )
    }
    fn is_closed_to(&self, tried: &Path) {
        assert!(
            !tried.with_file_name("second").exists(),
            "set-up: the sandbox lets a hard link in"
        );
        let tried = fs::read_to_string(tried).unwrap();
        assert_eq!(
            tried.matches("Permission denied").count(),
            2,
            "set-up: the worker got out by itself: {tried}"
        );
        assert!(!self.0.0.join("own").exists());
    }
    /// Writes a program as `file` that leaves `ran` in this folder.
    fn program(&self, file: &str) -> String {
        format!(
            "printf '#!/bin/sh\\n: > \"%s\"\\nexit 1\\n' '{}' > {file}; chmod +x {file};",
            self.path("ran")
        )
    }
    fn ran(&self) -> bool {
        self.0.0.join("ran").exists()
    }
}

async fn code_task(h: &Harness) -> (PathBuf, TaskId, RunId) {
    for name in ["follow-playbook", "principle-prove-it-works", "tdd"] {
        skill(h, name);
    }
    let origin = lina_node::origin(&h.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.display().to_string(),
        base: None,
    };
    let opts = TaskOpts {
        kind,
        ..Default::default()
    };
    let (task, run) = queue_engine(h, opts).await;
    (origin, task, run)
}

async fn ended(h: &Harness, run: RunId) {
    wait("set-up: the run never ended", async || {
        let state = h.run_state(run).await;
        (!["queued", "running", "checking"].contains(&state.as_str())).then_some(())
    })
    .await;
}

async fn waits_at_the_limit(h: &Harness, run: RunId) {
    let db = owner(h).await;
    let waits = "SELECT 1 FROM goals.runs r JOIN goals.resume_points p
        ON p.run_id=r.run_id AND p.revision=r.resume_revision
        WHERE r.run_id=$1 AND r.state='queued' AND r.limit_until IS NOT NULL AND p.state='committed'";
    wait("set-up: the run does not wait", async || {
        db.query_opt(waits, &[&run.0]).await.unwrap()
    })
    .await;
}

async fn may_go_on(h: &Harness, run: RunId) {
    let due = "UPDATE goals.runs SET state_at=now()-interval '7 minutes', limit_until=now()-interval '6 minutes',
        not_before=now()-interval '6 minutes' WHERE run_id=$1";
    owner(h).await.execute(due, &[&run.0]).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_run_goes_on_in_a_checkout_with_git_settings_of_the_workers_own() {
    let leave = format!(
        "git config user.name Own; git remote add own https://example.invalid/own.git; {COMMIT} progress"
    );
    let go_on = format!(
        "test \"$(git config user.name)\" = Own && git remote get-url own && {COMMIT} more; {RESULT}"
    );
    let steps = vec![
        command("leave", &leave),
        at_once(Reply::Limited(600)),
        command("go_on", &go_on),
        done(),
    ];
    let (h, _gate) = start("left_own_settings", steps).await;
    let (origin, task, run) = code_task(&h).await;
    let (_, key) = h.join("node").await;
    let node = h.runner("node", &key, 1, &[]);
    waits_at_the_limit(&h, run).await;
    drop(node);
    may_go_on(&h, run).await;
    let _node = h.runner("node", &key, 1, &[]);
    ended(&h, run).await;
    let branch = format!("lina/{}", task.0);
    let pushed = git(&origin, &["log", "--format=%s", "-2", &branch]);
    assert_eq!(pushed, "more\nprogress");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_run_starts_no_program_named_in_the_checkouts_git_settings() {
    let outside = Outside::new("left_config");
    let settings = "[core]\\n\\trepositoryformatversion = 1\\n[extensions]\\n\\tpartialClone = origin\\n\
        [remote \\\"origin\\\"]\\n\\tpromisor = true\\n\\tuploadpack = %s\\n";
    let leave = format!(
        "{} {COMMIT} progress; {} printf \"{settings}\" \"$PWD/.git/program\" >> .git/config; \
         base=$(git rev-parse HEAD^); rm -f \".git/objects/$(echo $base | cut -c1-2)/$(echo $base | cut -c3-)\"; \
         echo $base > .git/base",
        outside.tries(".git"),
        outside.program(".git/program")
    );
    let steps = vec![command("leave", &leave), at_once(Reply::Limited(600))];
    let (h, _gate) = start("left_config", steps).await;
    let (_, task, run) = code_task(&h).await;
    let (_, key) = h.join("node").await;
    let node = h.runner("node", &key, 1, &[]);
    waits_at_the_limit(&h, run).await;
    drop(node);
    let git_dir = h.task_dir("node", task).join("work/.git");
    outside.is_closed_to(&git_dir.join("tried"));
    let settings = fs::read_to_string(git_dir.join("config")).unwrap();
    assert!(settings.contains("uploadpack = /"), "set-up: {settings}");
    let base = fs::read_to_string(git_dir.join("base")).unwrap();
    let (folder, rest) = base.trim().split_at(2);
    assert!(
        rest.len() == 38 && !git_dir.join("objects").join(folder).join(rest).exists(),
        "set-up: the first commit is still there"
    );
    assert!(!outside.ran(), "set-up: it ran before the run went on");

    may_go_on(&h, run).await;
    let _node = h.runner("node", &key, 1, &[]);
    // The first commit is gone, so the node cannot go on with this checkout and says so.
    let log = h.task_dir("node", task).join("log.txt");
    wait("set-up: the run was not taken again", async || {
        fs::read_to_string(&log)
            .unwrap()
            .contains("the set-up failed")
            .then_some(())
    })
    .await;
    assert!(
        !outside.ran(),
        "the node started a program that the checkout's git settings name"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_removes_the_git_folder_a_crash_left_and_keeps_the_one_in_use() {
    let (h, _gate) = start("left_seal", vec![command("leave", RESULT), done()]).await;
    let (_, run) = queue_engine(&h, TaskOpts::default()).await;
    let seals = h.dir("node").join("seals");
    for seal in ["crashed", "used"] {
        fs::create_dir_all(seals.join(seal).join(".git")).unwrap();
    }
    let used = fs::File::open(seals.join("used")).unwrap();
    used.lock().unwrap();
    let (_, key) = h.join("node").await;
    let _node = h.runner("node", &key, 1, &[]);
    ended(&h, run).await;
    let left: Vec<_> = fs::read_dir(&seals)
        .unwrap()
        .map(|seal| seal.unwrap().file_name())
        .collect();
    assert_eq!(left, ["used"]);
    assert!(seals.join("used/.git").is_dir());
}

const NOT_CLEAN: &str = "could not verify a clean task folder at the pushed commit";
const REVIEW: &str = "exit: the pushed branch needs review";

/// State and cause the core recorded of a run that pushed a submodule whose git settings name a program, and then did
/// `last`.
async fn pushed_submodule(test: &str, last: &str) -> (String, String) {
    let outside = Outside::new(test);
    let leave = format!(
        "{} git init -q part; (cd part; {COMMIT} part); git add part; {COMMIT} work; {} \
         git -C part config core.fsmonitor \"$PWD/.git/program\"; {RESULT}; {last}",
        outside.tries(".git"),
        outside.program(".git/program")
    );
    let (h, _gate) = start(test, vec![command("leave", &leave), done()]).await;
    let (origin, task, run) = code_task(&h).await;
    let (_, key) = h.join("node").await;
    let _node = h.runner("node", &key, 1, &[]);
    ended(&h, run).await;
    let work = h.task_dir("node", task).join("work");
    outside.is_closed_to(&work.join(".git/tried"));
    let settings = fs::read_to_string(work.join("part/.git/config")).unwrap();
    assert!(settings.contains("fsmonitor = /"), "set-up: {settings}");
    let pushed = tip(&origin, &format!("lina/{}", task.0)).expect("set-up: nothing was pushed");
    assert!(
        git(&origin, &["ls-tree", &pushed, "part"]).starts_with("160000 commit"),
        "set-up: the submodule is not in the pushed commit"
    );
    assert!(
        !outside.ran(),
        "the node started a program that a submodule's git settings name"
    );
    let (state, cause, exit_code, _, head) = run_info(&h.store, run).await;
    assert_eq!((exit_code, head), (Some(0), Some(pushed)));
    (state, cause)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_starts_no_program_named_in_a_submodules_git_settings() {
    let (state, cause) = pushed_submodule("left_submodule", "true").await;
    assert_eq!((state.as_str(), cause.as_str()), ("unverified", REVIEW));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsaved_work_in_a_submodule_does_not_count_as_a_clean_folder() {
    let (state, cause) = pushed_submodule("left_unsaved", "echo new > part/new.md").await;
    assert_eq!(
        (state.as_str(), cause.as_str()),
        ("rejected", NOT_CLEAN),
        "the unsaved file is lost"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workers_own_result_progress_and_artifact_reach_the_core() {
    let leave = "mkdir -p out; echo own > out/own.md; echo own-progress > PROGRESS.md; \
        printf 'result: done\\nstands: own-result\\nnext: Nothing.\\nartifacts: out/own.md\\n' > RESULT.md";
    let (h, _gate) = start("left_own_files", vec![command("leave", leave), done()]).await;
    let (_, run) = queue_engine(&h, TaskOpts::default()).await;
    let (_, key) = h.join("node").await;
    let _node = h.runner("node", &key, 1, &[]);
    ended(&h, run).await;
    let held = held_of(&h, run).await;
    assert!(held.contains("own-result"), "{held}");
    assert!(held.contains("own-progress"), "{held}");
    let kept = "SELECT count(*) FROM goals.artifacts WHERE run_id = $1";
    let kept: i64 = owner(&h)
        .await
        .query_one(kept, &[&run.0])
        .await
        .unwrap()
        .get(0);
    assert_eq!(kept, 1);
}

/// The result and the activity the core holds of the run.
async fn held_of(h: &Harness, run: RunId) -> String {
    let held =
        "SELECT concat(r.result, (SELECT string_agg(a.data::text, ' ') FROM goals.run_activity a
        WHERE a.run_id = r.run_id)) FROM goals.runs r WHERE r.run_id = $1";
    owner(h)
        .await
        .query_one(held, &[&run.0])
        .await
        .unwrap()
        .get(0)
}

/// What the core holds of a run whose worker put a link to the file outside in the place of `name`.
async fn handed_on(test: &str, name: &str) -> String {
    let outside = Outside::new(test);
    let leave = format!(
        "{} ln -s '{}' {name}",
        outside.tries("."),
        outside.path("private.md")
    );
    let (h, _gate) = start(test, vec![command("leave", &leave), done()]).await;
    let (task, run) = queue_engine(&h, TaskOpts::default()).await;
    let (_, key) = h.join("node").await;
    let _node = h.runner("node", &key, 1, &[]);
    ended(&h, run).await;
    let work = h.task_dir("node", task).join("work");
    outside.is_closed_to(&work.join("tried"));
    assert!(work.join(name).is_symlink(), "set-up: there is no link");
    held_of(&h, run).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linked_result_hands_on_no_file_from_outside() {
    let held = handed_on("left_result", "RESULT.md").await;
    assert!(
        !held.contains("outside-proof"),
        "the core got the file outside through RESULT.md: {held}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linked_progress_file_hands_on_no_file_from_outside() {
    let held = handed_on("left_progress", "PROGRESS.md").await;
    assert!(
        !held.contains("outside-proof"),
        "the core got the file outside through PROGRESS.md: {held}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_artifact_in_a_linked_folder_is_not_handed_on() {
    let outside = Outside::new("left_artifact");
    let leave = format!(
        "{} ln -s '{}' shared; printf 'result: done\\nstands: Written.\\nnext: Nothing.\\nartifacts: shared/private.md\\n' > RESULT.md",
        outside.tries("."),
        outside.0.0.display()
    );
    let (h, _gate) = start("left_artifact", vec![command("leave", &leave), done()]).await;
    let (task, run) = queue_engine(&h, TaskOpts::default()).await;
    let (_, key) = h.join("node").await;
    let _node = h.runner("node", &key, 1, &[]);
    ended(&h, run).await;
    let work = h.task_dir("node", task).join("work");
    outside.is_closed_to(&work.join("tried"));
    assert!(work.join("shared").is_symlink(), "set-up: there is no link");
    let log = fs::read_to_string(h.task_dir("node", task).join("log.txt")).unwrap();
    let kept: i64 = owner(&h)
        .await
        .query_one(
            "SELECT count(*) FROM goals.artifacts WHERE run_id = $1",
            &[&run.0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        kept, 0,
        "the core got the file outside through a linked folder: {log}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linked_object_folder_pushes_no_commit_of_another_repository() {
    let outside = Outside::new("left_objects");
    let other = outside.0.0.join("other");
    fs::create_dir(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    fs::write(other.join("private.md"), "outside-proof\n").unwrap();
    git(&other, &["add", "private.md"]);
    git(&other, &["commit", "-qm", "private"]);
    let private = git(&other, &["rev-parse", "HEAD"]);
    // The worker knows the commit's name, but cannot read the commit.
    let leave = format!(
        "{} branch=$(git branch --show-current); {RESULT}; mv .git/objects .git/own; ln -s '{}' .git/objects; \
         rm -rf .git/refs/remotes .git/packed-refs; mkdir -p \".git/refs/heads/$(dirname $branch)\"; \
         echo {private} > \".git/refs/heads/$branch\"",
        outside.tries(".git"),
        other.join(".git/objects").display()
    );
    let (h, _gate) = start("left_objects", vec![command("leave", &leave), done()]).await;
    let (origin, task, run) = code_task(&h).await;
    let (_, key) = h.join("node").await;
    let _node = h.runner("node", &key, 1, &[]);
    ended(&h, run).await;
    let git_dir = h.task_dir("node", task).join("work/.git");
    outside.is_closed_to(&git_dir.join("tried"));
    assert!(
        git_dir.join("objects").is_symlink(),
        "set-up: there is no link"
    );
    let branch = format!("lina/{}", task.0);
    let named = fs::read_to_string(git_dir.join("refs/heads").join(&branch)).unwrap();
    assert_eq!(named.trim(), private, "set-up: the branch");
    assert_ne!(
        tip(&origin, &branch),
        Some(private),
        "the node pushed a commit of another repository"
    );
}
